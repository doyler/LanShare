//! Read-only metadata endpoints: list, info, count, exists.

use axum::Json;
use axum::extract::{RawQuery, State};
use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};

use cap_std::fs::Dir;

use crate::confined;
use crate::error::{ApiJson, AppError, AppResult};
use crate::paths::{PathError, validate_component};
use crate::state::AppState;
use crate::trash;
use crate::util::{parse_query, query_get, system_time_ms};
use crate::walk::{self, Cancel};

#[derive(Serialize)]
pub struct Entry {
    pub name: String,
    pub kind: &'static str,
    pub size: u64,
    /// Milliseconds since the Unix epoch.
    pub modified: i64,
}

#[derive(Serialize)]
pub struct ListResponse {
    pub path: String,
    pub entries: Vec<Entry>,
}

/// Names the resolver can never address (a `\` on Unix, control characters,
/// LanShare temp files). They're hidden everywhere so that every listed entry
/// can be opened, downloaded, renamed, deleted and zipped.
fn is_hidden_name(name: &str) -> bool {
    validate_component(name, false).is_err()
}

/// Open the folder a lookup found, through the handle of its parent.
fn open_found_dir(found: &confined::Found, parent: &Dir) -> Result<Dir, PathError> {
    if found.is_root() {
        parent.try_clone().map_err(PathError::Io)
    } else {
        confined::open_child_dir(parent, found.name())
    }
}

/// List one directory. Done entirely inside one blocking task: a 10k-entry
/// folder costs one thread hop instead of 20k.
fn list_dir(share: &Dir, rel: &str) -> AppResult<ListResponse> {
    let (found, parent) = confined::resolve_with_parent(share, rel)?;
    if !found.md.is_dir() {
        return Err(AppError::bad_request("Not a folder"));
    }
    let dir = open_found_dir(&found, &parent)?;
    let mut entries = Vec::new();
    for entry in dir.entries()? {
        let Ok(entry) = entry else { continue };
        let Ok(name) = entry.file_name().into_string() else {
            tracing::debug!("skipping non-UTF-8 file name");
            continue;
        };
        if is_hidden_name(&name) {
            continue;
        }
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() {
            continue; // symlinks are never listed or served
        }
        let Ok(md) = entry.metadata() else { continue };
        if !md.is_dir() && !md.is_file() {
            continue; // FIFOs, sockets and devices are never listed or served
        }
        let is_dir = md.is_dir();
        entries.push(Entry {
            name,
            kind: if is_dir { "dir" } else { "file" },
            size: if is_dir { 0 } else { md.len() },
            modified: system_time_ms(confined::modified(&md)),
        });
    }
    Ok(ListResponse {
        path: found.rel,
        entries,
    })
}

pub async fn list(
    State(st): State<AppState>,
    RawQuery(q): RawQuery,
) -> AppResult<Json<ListResponse>> {
    let pairs = parse_query(q.as_deref());
    let rel = query_get(&pairs, "path").unwrap_or("").to_string();
    let res = tokio::task::spawn_blocking(move || list_dir(&st.share, &rel)).await??;
    Ok(Json(res))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InfoResponse {
    pub read_only: bool,
    /// A passphrase is set: changes need it.
    pub passphrase: bool,
    /// This request carried the right passphrase (always true without one).
    pub unlocked: bool,
    pub free_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub version: &'static str,
    pub max_upload: Option<u64>,
    /// Days deleted items are kept; 0 means deletes are permanent.
    pub trash_days: u32,
    /// Items in the trash. Under `--trash-days 0` it is what an earlier run
    /// left behind, which the UI still shows. 0 when read-only, which refuses
    /// the trash.
    pub trash_count: usize,
    pub ignore_names: Vec<String>,
}

pub async fn info(State(st): State<AppState>, headers: HeaderMap) -> AppResult<Json<InfoResponse>> {
    let root = st.root.clone();
    let st2 = st.clone();
    let (free, total, trash_count) = tokio::task::spawn_blocking(move || {
        (
            fs4::available_space(&root).ok(),
            fs4::total_space(&root).ok(),
            if st2.read_only {
                0
            } else {
                trash::count(&st2.share)
            },
        )
    })
    .await?;
    Ok(Json(InfoResponse {
        read_only: st.read_only,
        passphrase: st.passphrase.is_some(),
        unlocked: crate::security::unlocked(&headers, &st),
        free_bytes: free,
        total_bytes: total,
        version: env!("CARGO_PKG_VERSION"),
        max_upload: st.max_upload,
        trash_days: st.trash_days,
        trash_count,
        ignore_names: st.ignore_names.clone(),
    }))
}

#[derive(Serialize, Default)]
pub struct CountResponse {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
}

/// Recursively count the contents of the folder `start`, found at `rel`
/// (symlinks, special files and hidden names are skipped, matching the listing
/// and zips). Each folder below it is opened from the share handle without
/// following a link, one at a time. Blocking; fails with `Interrupted` once
/// `cancel` is set. A folder more than [`walk::MAX_DEPTH`] levels below `start`
/// fails the whole count with a 400 rather than giving wrong totals.
fn count_tree(share: &Dir, start: Dir, rel: &str, cancel: &Cancel) -> AppResult<CountResponse> {
    let mut c = CountResponse::default();
    let mut stack = vec![(rel.to_string(), Some(start), 0usize)];
    while let Some((d, opened, depth)) = stack.pop() {
        cancel.check()?;
        let dir = match opened {
            Some(dir) => dir,
            None => confined::open_dir(share, &confined::trusted(&d))?,
        };
        for entry in dir.entries()? {
            let Ok(entry) = entry else { continue };
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let Ok(name) = entry.file_name().into_string() else {
                continue; // non-UTF-8 names are never listed
            };
            if is_hidden_name(&name) {
                continue;
            }
            if ft.is_dir() {
                if depth >= walk::MAX_DEPTH {
                    return Err(walk::TooDeep.into());
                }
                c.dirs += 1;
                stack.push((confined::join(&d, &name), None, depth + 1));
            } else if ft.is_file() {
                c.files += 1;
                c.bytes += entry.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    Ok(c)
}

pub async fn count(
    State(st): State<AppState>,
    RawQuery(q): RawQuery,
) -> AppResult<Json<CountResponse>> {
    let pairs = parse_query(q.as_deref());
    let rel = query_get(&pairs, "path").unwrap_or("").to_string();
    let share = st.clone();
    let res = walk::run(&st, move |cancel| -> AppResult<CountResponse> {
        let (found, parent) = confined::resolve_with_parent(&share.share, &rel)?;
        let md = &found.md;
        if md.is_dir() {
            let dir = open_found_dir(&found, &parent)?;
            count_tree(&share.share, dir, &found.rel, cancel)
        } else if md.is_file() {
            Ok(CountResponse {
                files: 1,
                dirs: 0,
                bytes: md.len(),
            })
        } else {
            Err(AppError::bad_request("Not a regular file"))
        }
    })
    .await?;
    Ok(Json(res))
}

#[derive(Deserialize)]
pub struct ExistsRequest {
    pub paths: Vec<String>,
}

#[derive(Serialize)]
pub struct ExistsResponse {
    pub exists: Vec<bool>,
    /// Same order as `exists`: `"file"`, `"dir"` (symlinks count as folders,
    /// like in uploads) or `null` when the name is free.
    pub kinds: Vec<Option<&'static str>>,
}

const MAX_EXISTS: usize = 20_000;

/// Batch existence check used by the client to detect upload conflicts before
/// sending any data.
pub async fn exists(
    State(st): State<AppState>,
    ApiJson(req): ApiJson<ExistsRequest>,
) -> AppResult<Json<ExistsResponse>> {
    if req.paths.len() > MAX_EXISTS {
        return Err(AppError::bad_request(format!(
            "Too many paths (max {MAX_EXISTS})"
        )));
    }
    let kinds = tokio::task::spawn_blocking(move || {
        req.paths
            .iter()
            .map(|p| match confined::resolve(&st.share, p) {
                Ok(found) if found.md.is_dir() => Some("dir"),
                Ok(_) => Some("file"),
                // A symlink occupies the name too.
                Err(PathError::Symlink) => Some("dir"),
                Err(_) => None,
            })
            .collect::<Vec<_>>()
    })
    .await?;
    Ok(Json(ExistsResponse {
        exists: kinds.iter().map(Option::is_some).collect(),
        kinds,
    }))
}
