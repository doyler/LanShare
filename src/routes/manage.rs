//! mkdir / rename / delete.

use std::io;

use axum::Json;
use axum::extract::{RawQuery, State};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ApiJson, AppError, AppResult};
use crate::paths;
use crate::state::AppState;
use crate::util::{parse_query, query_get, rename_noreplace};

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
    let root = st.root.clone();
    let (target, created) = tokio::task::spawn_blocking(move || -> AppResult<_> {
        let (target, mut created) = paths::resolve_new_create_parents(&root, &req.path)?;
        match std::fs::create_dir(&target.abs) {
            Ok(()) => created.push(target.rel.clone()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let md = std::fs::symlink_metadata(&target.abs)?;
                if !(req.exist_ok && md.is_dir() && !md.file_type().is_symlink()) {
                    return Err(AppError::conflict(format!(
                        "'{}' already exists",
                        target.name()
                    )));
                }
            }
            Err(e) => return Err(e.into()),
        }
        Ok((target, created))
    })
    .await??;
    for c in &created {
        st.publish(parent_of(c));
    }
    Ok(Json(json!({ "path": target.rel })))
}

fn parent_of(rel: &str) -> &str {
    rel.rfind('/').map(|i| &rel[..i]).unwrap_or("")
}

#[derive(Deserialize)]
pub struct RenameRequest {
    pub from: String,
    pub to: String,
}

pub async fn rename(
    State(st): State<AppState>,
    ApiJson(req): ApiJson<RenameRequest>,
) -> AppResult<Json<Value>> {
    let root = st.root.clone();
    let (from, to) = tokio::task::spawn_blocking(move || -> AppResult<_> {
        let from = paths::resolve_existing(&root, &req.from)?;
        if from.is_root() {
            return Err(AppError::forbidden(
                "The shared folder itself cannot be renamed",
            ));
        }
        let to = paths::resolve_new(&root, &req.to)?;
        if to.rel == from.rel {
            return Ok((from, to));
        }
        let from_md = std::fs::symlink_metadata(&from.abs)?;
        // `to.abs` has a canonical parent, so this is component-wise and sees
        // through a differently-cased spelling on case-insensitive filesystems.
        if from_md.is_dir() && to.abs.parent().is_some_and(|p| p.starts_with(&from.abs)) {
            return Err(AppError::bad_request(
                "A folder cannot be moved into itself",
            ));
        }
        match std::fs::symlink_metadata(&to.abs) {
            Ok(_) => {
                // Allow case-only renames on case-insensitive filesystems,
                // where the "existing" target is the source itself. A
                // no-replace move would refuse those.
                let same = std::fs::canonicalize(&to.abs).is_ok_and(|c| c == from.abs);
                if !same {
                    return Err(AppError::conflict(format!(
                        "'{}' already exists",
                        to.name()
                    )));
                }
                std::fs::rename(&from.abs, &to.abs)?;
                return Ok((from, to));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        // Never replace a target that appeared after the check above.
        match rename_noreplace(&from.abs, &to.abs) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(AppError::conflict(format!(
                "'{}' already exists",
                to.name()
            ))),
            r => {
                r?;
                Ok((from, to))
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
    let root = st.root.clone();
    let (target, is_dir) = tokio::task::spawn_blocking(move || -> AppResult<_> {
        let target = paths::resolve_existing(&root, &rel)?;
        if target.is_root() {
            return Err(AppError::forbidden(
                "The shared folder itself cannot be deleted",
            ));
        }
        let md = std::fs::symlink_metadata(&target.abs)?;
        let is_dir = md.is_dir();
        if is_dir {
            // remove_dir_all does not follow symlinks.
            std::fs::remove_dir_all(&target.abs)?;
        } else {
            std::fs::remove_file(&target.abs)?;
        }
        Ok((target, is_dir))
    })
    .await??;
    st.publish(target.parent_rel());
    if is_dir {
        // Clients viewing the folder, or one inside it, must leave.
        st.publish_removed(&target.rel);
    }
    Ok(Json(json!({ "deleted": target.rel })))
}
