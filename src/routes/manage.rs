//! mkdir / rename / delete.
//!
//! Every write opens the parent folder of its target from the share root
//! handle (see [`crate::confined`]) and acts on the last name through that
//! handle. No path string is kept between the check and the change.

use std::io;

use axum::Json;
use axum::extract::{RawQuery, State};
use cap_std::fs::Dir;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::confined::{self, lstat_in, open_dir};
use crate::error::{ApiJson, AppError, AppResult};
use crate::paths::{SafePath, parent_rel, split_rel, windows_rules};
use crate::state::AppState;
use crate::trash;
use crate::util::{now_secs, parse_query, query_get, rename_noreplace};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MkdirRequest {
    pub path: String,
    #[serde(default)]
    pub exist_ok: bool,
}

pub async fn mkdir(
    State(st): State<AppState>,
    ApiJson(req): ApiJson<MkdirRequest>,
) -> AppResult<Json<Value>> {
    let st2 = st.clone();
    let (target, created) = tokio::task::spawn_blocking(move || -> AppResult<_> {
        let new = confined::resolve_new(&st2.share, &req.path, true)?;
        let (target, parent, mut created) = (new.path, new.parent, new.created);
        let made = make_dir(&parent, target.name(), req.exist_ok);
        // Close the folder before removing any: Windows refuses otherwise.
        drop(parent);
        match made {
            Ok(true) => created.push(target.rel.clone()),
            Ok(false) => {}
            Err(e) => {
                // Nothing was announced: leave the share as it was found.
                confined::remove_created(&st2.share, &created);
                return Err(e);
            }
        }
        Ok((target, created))
    })
    .await??;
    for c in &created {
        st.publish(parent_rel(c));
    }
    Ok(Json(json!({ "path": target.rel })))
}

/// Create the folder `name` in `parent`. `true` if this call made it, `false`
/// if it was already there and `exist_ok` accepts that.
fn make_dir(parent: &Dir, name: &str, exist_ok: bool) -> AppResult<bool> {
    match parent.create_dir(name) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let md = parent.symlink_metadata(name)?;
            if exist_ok && md.is_dir() && !md.file_type().is_symlink() {
                Ok(false)
            } else {
                Err(AppError::conflict(format!("'{name}' already exists")))
            }
        }
        Err(e) => Err(e.into()),
    }
}

#[derive(Deserialize)]
pub struct RenameRequest {
    pub from: String,
    pub to: String,
}

/// Is the folder `from` the folder `to_parent_rel` names, or an ancestor of it?
/// Component-wise on the spelling the client used, except that on a
/// case-insensitive filesystem a differently-cased spelling is the same folder:
/// a component that matches only by case counts as the same entry when the
/// folder holds no entry of exactly that spelling.
fn is_inside(share: &Dir, from: &[&str], to_parent_rel: &str) -> AppResult<bool> {
    let to = confined::trusted(to_parent_rel);
    if to.len() < from.len() {
        return Ok(false);
    }
    for (i, (t, f)) in to.iter().zip(from).enumerate() {
        if t == f {
            continue;
        }
        if t.to_lowercase() != f.to_lowercase() || lists_name(&open_dir(share, &to[..i])?, t)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Does `dir` list an entry spelled exactly `name`?
fn lists_name(dir: &Dir, name: &str) -> io::Result<bool> {
    for entry in dir.entries()? {
        if entry?.file_name() == name {
            return Ok(true);
        }
    }
    Ok(false)
}

fn into_itself() -> AppError {
    AppError::bad_request("A folder cannot be moved into itself")
}

pub async fn rename(
    State(st): State<AppState>,
    ApiJson(req): ApiJson<RenameRequest>,
) -> AppResult<Json<Value>> {
    let st2 = st.clone();
    let (from, to) = tokio::task::spawn_blocking(move || -> AppResult<_> {
        let share = &st2.share;
        let from_parts = split_rel(&req.from, windows_rules())?;
        let Some((from_leaf, from_parents)) = from_parts.split_last() else {
            return Err(AppError::forbidden(
                "The shared folder itself cannot be renamed",
            ));
        };
        let from_parent = open_dir(share, from_parents)?;
        let from_md = lstat_in(&from_parent, from_leaf)?;
        let from = SafePath {
            rel: from_parts.join("/"),
        };
        let to = confined::resolve_new(share, &req.to, false)?;
        if to.path.rel == from.rel {
            return Ok((from, to.path));
        }
        if from_md.is_dir() && is_inside(share, &from_parts, to.path.parent_rel())? {
            return Err(into_itself());
        }
        let to_leaf = to.path.name();
        if to.existing.is_some() {
            // Allow case-only renames on case-insensitive filesystems,
            // where the "existing" target is the source itself: the same
            // folder (however the client spelled it), and a name that differs
            // by case only and that the folder does not list. A no-replace
            // move would refuse those.
            let same = from_parents.len() == confined::trusted(to.path.parent_rel()).len()
                && is_inside(share, from_parents, to.path.parent_rel())?
                && from_leaf.to_lowercase() == to_leaf.to_lowercase()
                && !lists_name(&to.parent, to_leaf)?;
            if !same {
                return Err(AppError::conflict(format!(
                    "'{}' already exists",
                    to.path.name()
                )));
            }
            from_parent.rename(from_leaf, &to.parent, to_leaf)?;
            return Ok((from, to.path));
        }
        // Never replace a target that appeared after the check above.
        match rename_noreplace(&from_parent, from_leaf, &to.parent, to_leaf) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(AppError::conflict(format!(
                "'{}' already exists",
                to.path.name()
            ))),
            // A spelling of the folder's own name the check above could not
            // tell apart (the kernel can: EINVAL).
            Err(e) if from_md.is_dir() && e.kind() == io::ErrorKind::InvalidInput => {
                Err(into_itself())
            }
            r => {
                r?;
                Ok((from, to.path))
            }
        }
    })
    .await??;
    st.publish(from.parent_rel());
    st.publish(to.parent_rel());
    // Clients viewing the renamed folder, or one inside it, must leave.
    st.publish_removed(&from.rel);
    Ok(Json(json!({ "path": to.rel })))
}

pub async fn delete_item(
    State(st): State<AppState>,
    RawQuery(q): RawQuery,
) -> AppResult<Json<Value>> {
    let pairs = parse_query(q.as_deref());
    let rel = query_get(&pairs, "path")
        .ok_or_else(|| AppError::bad_request("Missing 'path'"))?
        .to_string();
    // `permanent=1` skips the trash (the way out when it can't take an item).
    let permanent = query_get(&pairs, "permanent") == Some("1");
    let st2 = st.clone();
    let (target, is_dir, trash_id) = tokio::task::spawn_blocking(move || -> AppResult<_> {
        let share = &st2.share;
        let parts = split_rel(&rel, windows_rules())?;
        // The root has no parent to remove it from. Every component below is
        // opened without following links, so no swap can make a path that
        // passed this check name the root (or anything outside it) later.
        let Some((leaf, parents)) = parts.split_last() else {
            return Err(AppError::forbidden(
                "The shared folder itself cannot be deleted",
            ));
        };
        let parent = open_dir(share, parents)?;
        let is_dir = lstat_in(&parent, leaf)?.is_dir();
        let rel = parts.join("/");
        let mut trash_id = None;
        if st2.trash_days > 0 && !permanent {
            // A move through the two handles: nothing is ever replaced, and a
            // link swapped in since the lstat is moved as a link, not followed.
            match trash::move_in(share, &parent, leaf, &rel, is_dir, now_secs()) {
                Ok(id) => trash_id = Some(id),
                Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                    return Err(AppError::conflict(
                        "This can't be moved to the trash (it is on another drive). Delete it permanently instead.",
                    ));
                }
                Err(e) => return Err(e.into()),
            }
        } else if is_dir {
            // Does not follow symlinks: a link swapped in since the lstat
            // makes this fail instead of emptying what it points to.
            parent.remove_dir_all(leaf)?;
        } else {
            parent.remove_file(leaf)?;
        }
        Ok((SafePath { rel }, is_dir, trash_id))
    })
    .await??;
    st.publish(target.parent_rel());
    if is_dir {
        // Clients viewing the folder, or one inside it, must leave.
        st.publish_removed(&target.rel);
    }
    Ok(Json(json!({ "deleted": target.rel, "trash": trash_id })))
}
