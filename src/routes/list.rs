//! Read-only metadata endpoints: list, info, count, exists.

use std::io;
use std::path::Path;

use axum::Json;
use axum::extract::{RawQuery, State};
use serde::{Deserialize, Serialize};

use crate::error::{ApiJson, AppError, AppResult};
use crate::paths::{self, PathError, validate_component};
use crate::state::AppState;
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

/// List one directory. Done entirely inside one blocking task: a 10k-entry
/// folder costs one thread hop instead of 20k.
fn list_dir(root: &Path, rel: &str) -> AppResult<ListResponse> {
    let sp = paths::resolve_existing(root, rel)?;
    let md = std::fs::metadata(&sp.abs)?;
    if !md.is_dir() {
        return Err(AppError::bad_request("Not a folder"));
    }
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&sp.abs)? {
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
            modified: system_time_ms(md.modified()),
        });
    }
    Ok(ListResponse {
        path: sp.rel,
        entries,
    })
}

pub async fn list(
    State(st): State<AppState>,
    RawQuery(q): RawQuery,
) -> AppResult<Json<ListResponse>> {
    let pairs = parse_query(q.as_deref());
    let rel = query_get(&pairs, "path").unwrap_or("").to_string();
    let root = st.root.clone();
    let res = tokio::task::spawn_blocking(move || list_dir(&root, &rel)).await??;
    Ok(Json(res))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InfoResponse {
    pub read_only: bool,
    pub free_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub version: &'static str,
    pub max_upload: Option<u64>,
    pub ignore_names: Vec<String>,
}

pub async fn info(State(st): State<AppState>) -> AppResult<Json<InfoResponse>> {
    let root = st.root.clone();
    let (free, total) = tokio::task::spawn_blocking(move || {
        (
            fs4::available_space(&root).ok(),
            fs4::total_space(&root).ok(),
        )
    })
    .await?;
    Ok(Json(InfoResponse {
        read_only: st.read_only,
        free_bytes: free,
        total_bytes: total,
        version: env!("CARGO_PKG_VERSION"),
        max_upload: st.max_upload,
        ignore_names: st.ignore_names.clone(),
    }))
}

#[derive(Serialize, Default)]
pub struct CountResponse {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
}

/// Recursively count the contents of a folder (symlinks, special files and
/// hidden names are skipped, matching the listing and zips). Blocking; fails
/// with `Interrupted` once `cancel` is set.
pub fn count_tree(dir: &Path, cancel: &Cancel) -> io::Result<CountResponse> {
    let mut c = CountResponse::default();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        cancel.check()?;
        for entry in std::fs::read_dir(&d)? {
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
                c.dirs += 1;
                stack.push(entry.path());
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
    let root = st.root.clone();
    let res = walk::run(&st, move |cancel| -> AppResult<CountResponse> {
        let sp = paths::resolve_existing(&root, &rel)?;
        let md = std::fs::metadata(&sp.abs)?;
        if md.is_dir() {
            Ok(count_tree(&sp.abs, cancel)?)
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
    let root = st.root.clone();
    let kinds = tokio::task::spawn_blocking(move || {
        req.paths
            .iter()
            .map(|p| match paths::resolve_existing(&root, p) {
                Ok(sp) => match std::fs::metadata(&sp.abs) {
                    Ok(md) if md.is_dir() => Some("dir"),
                    Ok(_) => Some("file"),
                    Err(_) => None,
                },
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
