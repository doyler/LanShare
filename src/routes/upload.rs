//! Streaming upload: `PUT /api/upload?path=<dir/rel/file>&conflict=…[&mtime=ms]`.
//!
//! With `conflict=overwrite`, `ifModified=<ms>` and/or `ifSize=<bytes>` make
//! the overwrite conditional: the file must still have that modification time
//! and size (the values `/api/list` reports), or the upload fails with 412 and
//! nothing is replaced. The check runs before the body is read and again,
//! right before the final rename. Every `conflict=overwrite` (conditional or
//! not) runs its check and rename under [`OVERWRITE_LOCK`].
//!
//! The raw request body is streamed straight into a hidden partial file in the
//! destination folder through a 1 MiB buffer, then moved into place without
//! replacing anything (except with `conflict=overwrite`). On any failure —
//! including the client disconnecting, which drops this future —
//! [`PartialGuard`] removes the partial file. It also removes the parent
//! folders this request created (and announced), deepest first and only while
//! they are empty, so a rejected upload leaves the share as it found it.
//!
//! Nothing here keeps a path between a check and the change it guards. Each
//! step (check, create the partial, move it into place, remove it) opens the
//! destination folder from the share root handle without following links
//! (see [`crate::confined`]) and works on one name through that handle. No
//! handle is held while the body streams: on Windows an open folder handle
//! would stop the folder being renamed or deleted meanwhile.

use std::io;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Body;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use cap_std::fs::{Dir, Metadata};
use futures_util::StreamExt;
use serde::Serialize;
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::sync::watch;

use crate::confined::{self, open_dir, trusted};
use crate::error::{AppError, AppResult};
use crate::paths::{PathError, SafePath, parent_rel};
use crate::state::AppState;
use crate::trash;
use crate::util::{
    now_secs, parse_query, partial_name, query_get, rename_noreplace, system_time_ms, unique_name,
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

/// Serializes the check-and-rename of every `conflict=overwrite`, so two saves
/// made from the same version can't both pass the check and a conditional
/// save can't be passed by an unconditional overwrite landing in between.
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

/// Where a partial file lives: a name in a folder of the share. Not a path, so
/// it can be looked up again from the share root whenever it is needed.
#[derive(Clone)]
struct PartialRef {
    state: AppState,
    /// Relative path of the folder (`""` for the share root).
    parent_rel: String,
    name: String,
}

/// Deletes the partial file, then the parent folders this request created,
/// unless disarmed. Runs on every early return and when the handler future is
/// dropped (client went away).
struct PartialGuard {
    state: AppState,
    partial: Option<PartialRef>,
    /// Relative paths of the folders this request created, shallowest first.
    created: Vec<String>,
    /// While the server shuts down the runtime may stop running blocking
    /// tasks, so the file must then be removed right here.
    shutdown: watch::Receiver<bool>,
}

impl PartialGuard {
    /// Nothing is left to delete: the partial was moved into place or removed.
    fn partial_gone(&mut self) {
        self.partial = None;
    }

    /// The upload was stored: keep the folders too.
    fn disarm(&mut self) {
        self.partial = None;
        self.created.clear();
    }
}

/// Remove the folders a request created (blocking), deepest first, as
/// [`confined::remove_created`] does. Viewers are told about the parent
/// of each folder that went, with `Changed`: `publish_removed` would also
/// send viewers who are inside the folder away.
fn remove_created(state: &AppState, created: &[String]) {
    for parent in confined::remove_created(&state.share, created) {
        state.publish(&parent);
    }
}

/// Delete what a failed request left (blocking): the partial first, as it sits
/// in the innermost folder, then the folders.
fn clean_up(state: &AppState, partial: Option<&PartialRef>, created: &[String]) {
    if let Some(p) = partial {
        remove_with_retry(p);
    }
    remove_created(state, created);
}

/// [`clean_up`] for what the guard holds, finished before this returns, so it
/// is done before an error response is sent. The guard stays armed until then
/// in case this future is dropped meanwhile.
async fn discard(guard: &mut PartialGuard) {
    let state = guard.state.clone();
    let partial = guard.partial.clone();
    let created = guard.created.clone();
    let _ = tokio::task::spawn_blocking(move || clean_up(&state, partial.as_ref(), &created)).await;
    guard.disarm();
}

/// Remove the partial (blocking). The folder is opened again from the share
/// root each time, so a folder swapped for a link in the meantime is never
/// followed; if it can't be reached any more there is nothing to remove here.
fn remove_with_retry(partial: &PartialRef) {
    // Windows can't delete a file while a handle is still open (the async
    // writer may still be closing it), so retry briefly.
    for attempt in 0..20 {
        let removed = open_dir(&partial.state.share, &trusted(&partial.parent_rel))
            .map_err(|e| match e {
                PathError::Io(e) => e,
                other => {
                    tracing::debug!("partial upload is out of reach: {other}");
                    io::Error::from(io::ErrorKind::NotFound)
                }
            })
            .and_then(|dir| dir.remove_file(&partial.name));
        match removed {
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
    partial: &PartialRef,
    guard: &mut PartialGuard,
) {
    drop(writer); // close first: Windows can't delete an open file
    let _ = tokio::task::spawn_blocking({
        let partial = partial.clone();
        move || remove_with_retry(&partial)
    })
    .await;
    guard.partial_gone();
}

impl Drop for PartialGuard {
    fn drop(&mut self) {
        let partial = self.partial.take();
        let created = std::mem::take(&mut self.created);
        if partial.is_none() && created.is_empty() {
            return;
        }
        tracing::debug!("removing partial upload");
        let state = self.state.clone();
        // `spawn_blocking` on a runtime that is shutting down reports
        // success but never runs the task, so delete synchronously then.
        match tokio::runtime::Handle::try_current() {
            Ok(h) if !*self.shutdown.borrow() => {
                h.spawn_blocking(move || clean_up(&state, partial.as_ref(), &created));
            }
            _ => clean_up(&state, partial.as_ref(), &created),
        }
    }
}

enum Existing {
    None,
    File { size: u64, modified: i64 },
    Dir,
}

fn existing_from(md: &Metadata) -> Existing {
    if md.is_dir() || md.file_type().is_symlink() {
        Existing::Dir
    } else {
        Existing::File {
            size: md.len(),
            modified: system_time_ms(confined::modified(md)),
        }
    }
}

/// What `name` is in `dir` right now.
fn existing(dir: &Dir, name: &str) -> io::Result<Existing> {
    match dir.symlink_metadata(name) {
        Ok(md) => Ok(existing_from(&md)),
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

/// `conflict=overwrite`: put the finished partial in place of what is there.
///
/// The lock is held from the check until the new file is in place, and the old
/// file goes to the trash inside it. Every overwrite takes it, conditional or
/// not: an unconditional one that skipped it could replace the file between a
/// conditional save's check and its rename, and two saves made from the same
/// version could both pass the check.
///
/// With the trash on, the old version is kept ([`trash::replace_keeping`]):
/// the name is never missing, except on a filesystem without hard links, where
/// there is a short window between moving the old file away and the new one
/// arriving. If the old version can't be kept, nothing is replaced (409).
fn overwrite(
    partial: &PartialRef,
    dir: &Dir,
    dest: SafePath,
    precondition: Option<Precondition>,
) -> AppResult<Finalized> {
    let state = &partial.state;
    let _lock = OVERWRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for _ in 0..RENAME_ATTEMPTS {
        let current = existing(dir, dest.name())?;
        if matches!(current, Existing::Dir) {
            return Err(cannot_replace_error());
        }
        if let Some(p) = precondition
            && !p.holds(&current)
        {
            return Err(changed_error());
        }
        let moved = match current {
            // Nothing to keep. A no-replace move, so a file another request
            // stores at this name meanwhile is kept, not clobbered.
            Existing::None => rename_noreplace(dir, &partial.name, dir, dest.name()),
            Existing::File { .. } if state.trash_days > 0 => trash::replace_keeping(
                &state.share,
                dir,
                dest.name(),
                &dest.rel,
                &partial.name,
                now_secs(),
            ),
            _ => dir.rename(&partial.name, dir, dest.name()),
        };
        match moved {
            Ok(()) => return Ok(Finalized::Stored(dest)),
            // Taken or removed in between: look again.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound && partial_exists(dir, partial) => {}
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
                return Err(AppError::conflict(
                    "The previous version can't be moved to the trash (it is on another drive), so it was not replaced",
                ));
            }
            Err(e) if matches!(current, Existing::File { .. }) && state.trash_days > 0 => {
                tracing::warn!("could not keep the previous version of {}: {e}", dest.rel);
                return Err(AppError::conflict(
                    "The previous version can't be moved to the trash, so it was not replaced",
                ));
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(changed_error())
}

fn partial_exists(dir: &Dir, partial: &PartialRef) -> bool {
    dir.symlink_metadata(&partial.name).is_ok()
}

/// Move the finished partial file into place (blocking). Only
/// `conflict=overwrite` may replace an existing file. Every other mode uses a
/// no-replace move, so a name taken by a concurrent upload is never clobbered.
///
/// The destination folder is opened from the share root here, not carried over
/// from the start of the upload. If the folder was renamed or swapped for a link
/// since, the partial is not in what that path names any more: the move fails
/// instead of writing into whatever is there now.
fn finalize(
    partial: &PartialRef,
    mut dest: SafePath,
    conflict: Conflict,
    precondition: Option<Precondition>,
) -> AppResult<Finalized> {
    let share = &partial.state.share;
    let dir = open_dir(share, &trusted(dest.parent_rel()))?;
    if conflict == Conflict::Overwrite {
        return overwrite(partial, &dir, dest, precondition);
    }
    let requested = dest.name().to_string();
    let parent_rel = dest.parent_rel().to_string();
    for _ in 0..RENAME_ATTEMPTS {
        match rename_noreplace(&dir, &partial.name, &dir, dest.name()) {
            Ok(()) => return Ok(Finalized::Stored(dest)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let taken = existing(&dir, dest.name())?;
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
                let new_name = unique_name(&dir, &requested)?;
                dest.rel = confined::join(&parent_rel, &new_name);
            }
        }
    }
    Err(exists_error(&requested))
}

/// What the query and headers of an upload ask for.
struct Request {
    conflict: Conflict,
    precondition: Option<Precondition>,
    mtime_ms: Option<i64>,
    content_length: Option<u64>,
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
    let check = st.clone();
    let (target, created, state) = tokio::task::spawn_blocking(move || -> AppResult<_> {
        let new = confined::resolve_new(&check.share, &rel, true)?;
        let state = new.existing.as_ref().map_or(Existing::None, existing_from);
        Ok((new.path, new.created, state))
    })
    .await??;
    for c in &created {
        st.publish(parent_rel(c));
    }
    // From here on, anything but a stored file takes the folders it just
    // created away again.
    let mut guard = PartialGuard {
        state: st.clone(),
        partial: None,
        created,
        shutdown: st.shutdown_rx(),
    };
    let request = Request {
        conflict,
        precondition,
        mtime_ms,
        content_length,
    };
    let result = receive(&st, request, target, state, body, &mut guard).await;
    match &result {
        Ok(Json(r)) if !r.skipped => guard.disarm(),
        // On shutdown the guard's drop removes everything synchronously: the
        // runtime may not run a blocking task any more.
        _ if *guard.shutdown.borrow() => {}
        _ => discard(&mut guard).await,
    }
    result
}

/// The rest of [`upload`]: check the target, stream the body into a partial
/// file and move it into place. `guard` holds what to delete if it fails.
async fn receive(
    st: &AppState,
    request: Request,
    target: SafePath,
    state: Existing,
    body: Body,
    guard: &mut PartialGuard,
) -> AppResult<Json<UploadResponse>> {
    let Request {
        conflict,
        precondition,
        mtime_ms,
        content_length,
    } = request;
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

    if let Some(len) = content_length {
        // Advisory only (nothing is read or written through this path), so it
        // is the one place a path string is still used.
        let p = trusted(target.parent_rel())
            .iter()
            .fold(st.root.clone(), |acc, c| acc.join(c));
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
    let partial = PartialRef {
        state: st.clone(),
        parent_rel: target.parent_rel().to_string(),
        name: partial_name(&name),
    };
    let file = tokio::task::spawn_blocking({
        let partial = partial.clone();
        move || -> AppResult<_> {
            let dir = open_dir(&partial.state.share, &trusted(&partial.parent_rel))?;
            Ok(confined::create_new_file(&dir, &partial.name)?)
        }
    })
    .await??;
    let file = tokio::fs::File::from_std(file);
    guard.partial = Some(partial.clone());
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
            discard_partial(writer, &partial, guard).await;
            return Err(AppError::bad_request("Upload interrupted"));
        };
        total += chunk.len() as u64;
        if let Some(max) = st.max_upload
            && total > max
        {
            discard_partial(writer, &partial, guard).await;
            return Err(AppError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("File is larger than the server's upload limit ({max} bytes)"),
            ));
        }
        if let Err(e) = writer.write_all(&chunk).await {
            discard_partial(writer, &partial, guard).await;
            return Err(e.into());
        }
    }
    if let Some(len) = content_length
        && total != len
    {
        discard_partial(writer, &partial, guard).await;
        return Err(AppError::bad_request("Upload incomplete"));
    }
    if let Err(e) = writer.flush().await {
        discard_partial(writer, &partial, guard).await;
        return Err(e.into());
    }
    let std_file = writer.into_inner().into_std().await;

    let finalize_target = target.clone();
    let finalized = tokio::task::spawn_blocking(move || -> AppResult<(Finalized, i64)> {
        if let Some(ms) = mtime_ms
            && ms >= 0
        {
            // `checked_add`: a huge `ms` overflows `SystemTime` on Windows
            // (64-bit ticks from 1601), and `+` would panic. A time that
            // can't be represented is out of range like a far-future one.
            if let Some(t) = UNIX_EPOCH.checked_add(Duration::from_millis(ms as u64))
                && t <= SystemTime::now() + Duration::from_secs(86_400)
                && let Err(e) = std_file.set_modified(t)
            {
                tracing::debug!("could not set mtime: {e}");
            }
        }
        // The version the client's next conditional save must quote. Taken
        // from this handle, not by name afterwards: the rename keeps the
        // mtime, so it is what gets stored, and no other writer's file can
        // be read by mistake.
        let modified = system_time_ms(std_file.metadata().and_then(|m| m.modified()));
        drop(std_file); // close before renaming (required on Windows)
        let result = finalize(&partial, finalize_target, conflict, precondition);
        if !matches!(result, Ok(Finalized::Stored(_))) {
            // Not stored (skipped or refused): delete the partial file now,
            // so it is gone before the client sees the response. The guard
            // only removes it in the background.
            remove_with_retry(&partial);
        }
        result.map(|f| (f, modified))
    })
    .await;
    // The blocking task has either moved the partial file into place or
    // removed it, so the guard has nothing left to do. (If the task itself
    // died, `?` returns early with the guard still armed.)
    let finalized = finalized?;
    guard.partial_gone();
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
        let (_, state) = crate::build_app(crate::ServerConfig {
            root: dir.path().to_path_buf(),
            read_only: false,
            passphrase: None,
            max_upload: None,
            trash_days: 30,
            allow_hosts: Vec::new(),
            ignore_names: Vec::new(),
            watch: false,
        })
        .expect("build app");
        let guard = PartialGuard {
            state: state.clone(),
            created: Vec::new(),
            partial: Some(PartialRef {
                state,
                parent_rel: String::new(),
                name: ".x.lanshare-partial".to_string(),
            }),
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
