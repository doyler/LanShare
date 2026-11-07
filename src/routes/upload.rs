//! Streaming upload: `PUT /api/upload?path=<dir/rel/file>&conflict=…[&mtime=ms]`.
//!
//! The raw request body is streamed straight into a hidden partial file in the
//! destination folder through a 1 MiB buffer, then atomically renamed into
//! place. On any failure — including the client disconnecting, which drops this
//! future — [`PartialGuard`] removes the partial file.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Body;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use futures_util::StreamExt;
use serde::Serialize;
use tokio::io::{AsyncWriteExt, BufWriter};

use crate::error::{AppError, AppResult};
use crate::paths::{self, SafePath};
use crate::state::AppState;
use crate::util::{parse_query, partial_name, query_get, unique_name};

const WRITE_BUFFER: usize = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Conflict {
    Ask,
    Overwrite,
    Skip,
    Rename,
}

impl Conflict {
    fn parse(s: Option<&str>) -> AppResult<Self> {
        Ok(match s.unwrap_or("ask") {
            "ask" => Self::Ask,
            "overwrite" => Self::Overwrite,
            "skip" => Self::Skip,
            "rename" => Self::Rename,
            other => {
                return Err(AppError::bad_request(format!(
                    "Invalid conflict mode '{other}' (use ask, overwrite, skip or rename)"
                )));
            }
        })
    }
}

#[derive(Serialize)]
pub struct UploadResponse {
    /// Final file name (may differ from the requested one with `conflict=rename`).
    pub name: String,
    /// Final relative path.
    pub path: String,
    pub size: u64,
    pub skipped: bool,
}

/// Deletes the partial file unless disarmed. Runs on every early return and
/// when the handler future is dropped (client went away).
struct PartialGuard {
    path: Option<PathBuf>,
}

impl PartialGuard {
    fn disarm(&mut self) {
        self.path = None;
    }
}

fn remove_with_retry(path: &Path) {
    // Windows can't delete a file while a handle is still open (the async
    // writer may still be closing it), so retry briefly.
    for attempt in 0..20 {
        match std::fs::remove_file(path) {
            Ok(()) => return,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return,
            Err(e) => {
                if attempt == 19 {
                    tracing::warn!("could not remove partial upload: {e}");
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

impl Drop for PartialGuard {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            tracing::debug!("removing partial upload");
            match tokio::runtime::Handle::try_current() {
                Ok(h) => {
                    h.spawn_blocking(move || remove_with_retry(&p));
                }
                Err(_) => remove_with_retry(&p),
            }
        }
    }
}

enum Existing {
    None,
    File(u64),
    Dir,
}

fn existing(path: &Path) -> io::Result<Existing> {
    match std::fs::symlink_metadata(path) {
        Ok(md) if md.is_dir() || md.file_type().is_symlink() => Ok(Existing::Dir),
        Ok(md) => Ok(Existing::File(md.len())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Existing::None),
        Err(e) => Err(e),
    }
}

fn exists_error(name: &str) -> AppError {
    AppError::conflict(format!("'{name}' already exists"))
}

fn folder_exists_error(name: &str) -> AppError {
    AppError::conflict(format!("A folder named '{name}' already exists"))
}

pub async fn upload(
    State(st): State<AppState>,
    RawQuery(q): RawQuery,
    headers: HeaderMap,
    body: Body,
) -> AppResult<Json<UploadResponse>> {
    let pairs = parse_query(q.as_deref());
    let rel = query_get(&pairs, "path")
        .filter(|p| !p.is_empty())
        .ok_or_else(|| AppError::bad_request("Missing 'path'"))?
        .to_string();
    let conflict = Conflict::parse(query_get(&pairs, "conflict"))?;
    let mtime_ms: Option<i64> = query_get(&pairs, "mtime").and_then(|v| v.parse().ok());
    let content_length: Option<u64> = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());

    if let (Some(max), Some(len)) = (st.max_upload, content_length)
        && len > max
    {
        return Err(AppError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("File is larger than the server's upload limit ({max} bytes)"),
        ));
    }

    // Validate every component, create missing parent folders, check the
    // target and free space — all before reading a single body byte.
    let root = st.root.clone();
    let (target, created, state) = tokio::task::spawn_blocking(move || -> AppResult<_> {
        let (target, created) = paths::resolve_new_create_parents(&root, &rel)?;
        let state = existing(&target.abs)?;
        Ok((target, created, state))
    })
    .await??;
    for c in &created {
        st.publish(c.rfind('/').map(|i| &c[..i]).unwrap_or(""));
    }
    let name = target.name().to_string();
    match state {
        Existing::Dir => return Err(folder_exists_error(&name)),
        Existing::File(size) => match conflict {
            Conflict::Ask => return Err(exists_error(&name)),
            Conflict::Skip => {
                return Ok(Json(UploadResponse {
                    name,
                    path: target.rel.clone(),
                    size,
                    skipped: true,
                }));
            }
            Conflict::Overwrite | Conflict::Rename => {}
        },
        Existing::None => {}
    }

    let parent = target
        .abs
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| AppError::internal("Invalid target"))?;
    if let Some(len) = content_length {
        let p = parent.clone();
        let free = tokio::task::spawn_blocking(move || fs4::available_space(&p)).await?;
        if let Ok(free) = free
            && len > free
        {
            return Err(AppError::new(
                StatusCode::INSUFFICIENT_STORAGE,
                "Not enough free disk space on the server",
            ));
        }
    }

    let partial = parent.join(partial_name(&name));
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)
        .await?;
    let mut guard = PartialGuard {
        path: Some(partial.clone()),
    };
    let mut writer = BufWriter::with_capacity(WRITE_BUFFER, file);
    let mut stream = body.into_data_stream();
    let mut total: u64 = 0;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| AppError::bad_request("Upload interrupted"))?;
        total += chunk.len() as u64;
        if let Some(max) = st.max_upload
            && total > max
        {
            return Err(AppError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("File is larger than the server's upload limit ({max} bytes)"),
            ));
        }
        writer.write_all(&chunk).await?;
    }
    if let Some(len) = content_length
        && total != len
    {
        return Err(AppError::bad_request("Upload incomplete"));
    }
    writer.flush().await?;
    let std_file = writer.into_inner().into_std().await;

    let finalize_target = target.clone();
    let final_path = tokio::task::spawn_blocking(move || -> AppResult<SafePath> {
        if let Some(ms) = mtime_ms
            && ms >= 0
        {
            let t = UNIX_EPOCH + Duration::from_millis(ms as u64);
            if t <= SystemTime::now() + Duration::from_secs(86_400)
                && let Err(e) = std_file.set_modified(t)
            {
                tracing::debug!("could not set mtime: {e}");
            }
        }
        drop(std_file); // close before renaming (required on Windows)
        let mut dest = finalize_target;
        match existing(&dest.abs)? {
            Existing::Dir => return Err(folder_exists_error(dest.name())),
            Existing::File(_) => match conflict {
                Conflict::Overwrite => {}
                Conflict::Rename => {
                    let dir = dest.abs.parent().map(Path::to_path_buf).unwrap_or_default();
                    let (abs, new_name) = unique_name(&dir, dest.name())?;
                    let parent_rel = dest.parent_rel();
                    dest.rel = if parent_rel.is_empty() {
                        new_name
                    } else {
                        format!("{parent_rel}/{new_name}")
                    };
                    dest.abs = abs;
                }
                // Appeared while we were receiving (another client).
                Conflict::Ask | Conflict::Skip => return Err(exists_error(dest.name())),
            },
            Existing::None => {}
        }
        std::fs::rename(&partial, &dest.abs)?;
        Ok(dest)
    })
    .await??;
    guard.disarm();
    st.publish(final_path.parent_rel());
    tracing::debug!("uploaded {} ({} bytes)", final_path.rel, total);
    Ok(Json(UploadResponse {
        name: final_path.name().to_string(),
        path: final_path.rel.clone(),
        size: total,
        skipped: false,
    }))
}
