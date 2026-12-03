//! Streaming upload: `PUT /api/upload?path=<dir/rel/file>&conflict=…[&mtime=ms]`.
//!
//! With `conflict=overwrite`, `ifModified=<ms>` and/or `ifSize=<bytes>` make
//! the overwrite conditional: the file must still have that modification time
//! and size (the values `/api/list` reports), or the upload fails with 412 and
//! nothing is replaced. The check runs before the body is read and again,
//! under [`OVERWRITE_LOCK`], right before the final rename.
//!
//! The raw request body is streamed straight into a hidden partial file in the
//! destination folder through a 1 MiB buffer, then moved into place without
//! replacing anything (except with `conflict=overwrite`). On any failure —
//! including the client disconnecting, which drops this future —
//! [`PartialGuard`] removes the partial file.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Body;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use futures_util::StreamExt;
use serde::Serialize;
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::sync::watch;

use crate::error::{AppError, AppResult};
use crate::paths::{self, SafePath};
use crate::state::AppState;
use crate::util::{
    parse_query, partial_name, query_get, rename_noreplace, system_time_ms, unique_name,
};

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

/// `ifModified` / `ifSize`: what the file being overwritten must still look like.
#[derive(Clone, Copy, Debug, Default)]
struct Precondition {
    modified: Option<i64>,
    size: Option<u64>,
}

impl Precondition {
    fn parse(pairs: &[(String, String)], conflict: Conflict) -> AppResult<Option<Self>> {
        fn num<T: std::str::FromStr>(
            pairs: &[(String, String)],
            key: &str,
        ) -> AppResult<Option<T>> {
            query_get(pairs, key)
                .map(|v| {
                    v.parse()
                        .map_err(|_| AppError::bad_request(format!("Invalid '{key}'")))
                })
                .transpose()
        }
        let p = Self {
            modified: num(pairs, "ifModified")?,
            size: num(pairs, "ifSize")?,
        };
        if p.modified.is_none() && p.size.is_none() {
            return Ok(None);
        }
        if conflict != Conflict::Overwrite {
            return Err(AppError::bad_request(
                "'ifModified' and 'ifSize' need conflict=overwrite",
            ));
        }
        Ok(Some(p))
    }

    /// Does the file that is there now (if any) still match?
    fn holds(&self, current: &Existing) -> bool {
        let Existing::File { size, modified } = *current else {
            return false;
        };
        self.modified.is_none_or(|m| m == modified) && self.size.is_none_or(|s| s == size)
    }
}

/// Serializes the check-and-rename of conditional overwrites, so two saves
/// made from the same version can't both pass the check.
static OVERWRITE_LOCK: Mutex<()> = Mutex::new(());

fn changed_error() -> AppError {
    AppError::new(
        StatusCode::PRECONDITION_FAILED,
        "The file changed since it was opened",
    )
}

#[derive(Serialize)]
pub struct UploadResponse {
    /// Final file name (may differ from the requested one with `conflict=rename`).
    pub name: String,
    /// Final relative path.
    pub path: String,
    pub size: u64,
    /// Modification time (ms) of the stored file, or of the kept one when skipped.
    pub modified: i64,
    pub skipped: bool,
}

/// Deletes the partial file unless disarmed. Runs on every early return and
/// when the handler future is dropped (client went away).
struct PartialGuard {
    path: Option<PathBuf>,
    /// While the server shuts down the runtime may stop running blocking
    /// tasks, so the file must then be removed right here.
    shutdown: watch::Receiver<bool>,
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

/// Close the file and delete the partial now, so it is gone before an error
/// response is sent (the guard would only do it in the background).
async fn discard_partial(
    writer: BufWriter<tokio::fs::File>,
    partial: &Path,
    guard: &mut PartialGuard,
) {
    drop(writer); // close first: Windows can't delete an open file
    let _ = tokio::task::spawn_blocking({
        let partial = partial.to_path_buf();
        move || remove_with_retry(&partial)
    })
    .await;
    guard.disarm();
}

impl Drop for PartialGuard {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            tracing::debug!("removing partial upload");
            // `spawn_blocking` on a runtime that is shutting down reports
            // success but never runs the task, so delete synchronously then.
            match tokio::runtime::Handle::try_current() {
                Ok(h) if !*self.shutdown.borrow() => {
                    h.spawn_blocking(move || remove_with_retry(&p));
                }
                _ => remove_with_retry(&p),
            }
        }
    }
}

enum Existing {
    None,
    File { size: u64, modified: i64 },
    Dir,
}

fn existing(path: &Path) -> io::Result<Existing> {
    match std::fs::symlink_metadata(path) {
        Ok(md) if md.is_dir() || md.file_type().is_symlink() => Ok(Existing::Dir),
        Ok(md) => Ok(Existing::File {
            size: md.len(),
            modified: system_time_ms(md.modified()),
        }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Existing::None),
        Err(e) => Err(e),
    }
}

fn shutting_down_error() -> AppError {
    AppError::new(StatusCode::SERVICE_UNAVAILABLE, "Server is shutting down")
}

fn exists_error(name: &str) -> AppError {
    AppError::conflict(format!("'{name}' already exists"))
}

fn folder_exists_error(name: &str) -> AppError {
    AppError::conflict(format!("A folder named '{name}' already exists"))
}

fn cannot_replace_error() -> AppError {
    AppError::conflict("Cannot replace a folder with a file")
}

enum Finalized {
    Stored(SafePath),
    /// `conflict=skip` and the name was taken meanwhile (size and mtime of
    /// that file).
    Skipped(u64, i64),
}

/// How many taken names `conflict=rename` tries before giving up.
const RENAME_ATTEMPTS: u32 = 1000;

/// Move the finished partial file into place (blocking). Only
/// `conflict=overwrite` may replace an existing file. Every other mode uses a
/// no-replace move, so a name taken by a concurrent upload is never clobbered.
fn finalize(
    partial: &Path,
    mut dest: SafePath,
    conflict: Conflict,
    precondition: Option<Precondition>,
) -> AppResult<Finalized> {
    if conflict == Conflict::Overwrite {
        // Hold the lock from the check until the new file is in place.
        let _lock = precondition.map(|_| OVERWRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner()));
        let current = existing(&dest.abs)?;
        if matches!(current, Existing::Dir) {
            return Err(cannot_replace_error());
        }
        if let Some(p) = precondition
            && !p.holds(&current)
        {
            return Err(changed_error());
        }
        std::fs::rename(partial, &dest.abs)?;
        return Ok(Finalized::Stored(dest));
    }
    let requested = dest.name().to_string();
    let dir = dest
        .abs
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| AppError::internal("Invalid target"))?;
    let parent_rel = dest.parent_rel().to_string();
    for _ in 0..RENAME_ATTEMPTS {
        match rename_noreplace(partial, &dest.abs) {
            Ok(()) => return Ok(Finalized::Stored(dest)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let taken = existing(&dest.abs)?;
        match (taken, conflict) {
            // Removed again in between: retry the same name.
            (Existing::None, _) => {}
            (Existing::Dir, Conflict::Ask | Conflict::Skip) => {
                return Err(folder_exists_error(&requested));
            }
            (Existing::File { .. }, Conflict::Ask) => return Err(exists_error(&requested)),
            (Existing::File { size, modified }, Conflict::Skip) => {
                return Ok(Finalized::Skipped(size, modified));
            }
            // `Overwrite` returned above; only `Rename` gets here. A folder (or a
            // file) holds the name: save under the next free `name (n)`.
            (_, Conflict::Rename | Conflict::Overwrite) => {
                let (abs, new_name) = unique_name(&dir, &requested)?;
                dest.rel = if parent_rel.is_empty() {
                    new_name
                } else {
                    format!("{parent_rel}/{new_name}")
                };
                dest.abs = abs;
            }
        }
    }
    Err(exists_error(&requested))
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
    let precondition = Precondition::parse(&pairs, conflict)?;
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
    // Fails fast before any body byte is read; `finalize` checks again.
    if let Some(p) = precondition
        && !matches!(state, Existing::Dir)
        && !p.holds(&state)
    {
        return Err(changed_error());
    }
    match state {
        // A folder can't be replaced, but "keep both" works: `finalize` picks
        // the next free `name (n)`.
        Existing::Dir => match conflict {
            Conflict::Rename => {}
            Conflict::Overwrite => return Err(cannot_replace_error()),
            Conflict::Ask | Conflict::Skip => return Err(folder_exists_error(&name)),
        },
        Existing::File { size, modified } => match conflict {
            Conflict::Ask => return Err(exists_error(&name)),
            Conflict::Skip => {
                return Ok(Json(UploadResponse {
                    name,
                    path: target.rel.clone(),
                    size,
                    modified,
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

    let mut shutdown = st.shutdown_rx();
    if *shutdown.borrow() {
        return Err(shutting_down_error());
    }
    let partial = parent.join(partial_name(&name));
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)
        .await?;
    let mut guard = PartialGuard {
        path: Some(partial.clone()),
        shutdown: shutdown.clone(),
    };
    let mut writer = BufWriter::with_capacity(WRITE_BUFFER, file);
    let mut stream = body.into_data_stream();
    let mut total: u64 = 0;
    loop {
        let next = tokio::select! {
            n = stream.next() => n,
            // Not `discard_partial`: dropping the guard on this return deletes
            // the partial synchronously before the handler (and so the
            // process) finishes, which `spawn_blocking` can't promise while
            // the runtime stops.
            _ = shutdown.wait_for(|down| *down) => return Err(shutting_down_error()),
        };
        let Some(chunk) = next else { break };
        let Ok(chunk) = chunk else {
            discard_partial(writer, &partial, &mut guard).await;
            return Err(AppError::bad_request("Upload interrupted"));
        };
        total += chunk.len() as u64;
        if let Some(max) = st.max_upload
            && total > max
        {
            discard_partial(writer, &partial, &mut guard).await;
            return Err(AppError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("File is larger than the server's upload limit ({max} bytes)"),
            ));
        }
        if let Err(e) = writer.write_all(&chunk).await {
            discard_partial(writer, &partial, &mut guard).await;
            return Err(e.into());
        }
    }
    if let Some(len) = content_length
        && total != len
    {
        discard_partial(writer, &partial, &mut guard).await;
        return Err(AppError::bad_request("Upload incomplete"));
    }
    if let Err(e) = writer.flush().await {
        discard_partial(writer, &partial, &mut guard).await;
        return Err(e.into());
    }
    let std_file = writer.into_inner().into_std().await;

    let finalize_target = target.clone();
    let finalized = tokio::task::spawn_blocking(move || -> AppResult<(Finalized, i64)> {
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
        let result = finalize(&partial, finalize_target, conflict, precondition);
        match &result {
            // Read back what was stored, for the client's next conditional save.
            Ok(Finalized::Stored(p)) => {
                let modified = system_time_ms(std::fs::metadata(&p.abs).and_then(|m| m.modified()));
                return result.map(|f| (f, modified));
            }
            // Not stored (skipped or refused): delete the partial file now,
            // so it is gone before the client sees the response. The guard
            // only removes it in the background.
            _ => remove_with_retry(&partial),
        }
        result.map(|f| (f, 0))
    })
    .await;
    // The blocking task has either moved the partial file into place or
    // removed it, so the guard has nothing left to do. (If the task itself
    // died, `?` returns early with the guard still armed.)
    let finalized = finalized?;
    guard.disarm();
    let (final_path, modified) = match finalized? {
        (Finalized::Stored(p), modified) => (p, modified),
        // Another client stored the same name while we were receiving.
        (Finalized::Skipped(size, modified), _) => {
            return Ok(Json(UploadResponse {
                name,
                path: target.rel,
                size,
                modified,
                skipped: true,
            }));
        }
    };
    st.publish(final_path.parent_rel());
    tracing::debug!("uploaded {} ({} bytes)", final_path.rel, total);
    Ok(Json(UploadResponse {
        name: final_path.name().to_string(),
        path: final_path.rel.clone(),
        size: total,
        modified,
        skipped: false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A handler dropped while the runtime tears down (the forced-exit path)
    /// must still delete its partial file: `spawn_blocking` never runs there.
    #[test]
    fn guard_removes_partial_when_runtime_is_dropped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let partial = dir.path().join(".x.lanshare-partial");
        std::fs::write(&partial, b"data").expect("write");
        let (tx, rx) = watch::channel(false);
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        let guard = PartialGuard {
            path: Some(partial.clone()),
            shutdown: rx,
        };
        rt.spawn(async move {
            let _guard = guard;
            std::future::pending::<()>().await;
        });
        tx.send_replace(true);
        drop(rt);
        assert!(!partial.exists(), "partial file survived runtime shutdown");
    }
}
