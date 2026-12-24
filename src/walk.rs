//! Limits for the blocking tree walks behind `/api/zip` and `/api/count`.
//!
//! A walk costs one `read_dir` per directory and runs on the blocking pool,
//! which every endpoint shares and which can't cancel a running task. So a
//! walk checks a [`Cancel`] flag between directories, and at most
//! [`MAX_CONCURRENT_WALKS`] run at once.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::Semaphore;

use crate::error::AppResult;
use crate::state::AppState;

/// How many tree walks may run at the same time. Others wait their turn
/// without holding a thread.
pub const MAX_CONCURRENT_WALKS: usize = 4;

/// How many levels of folders a walk descends below the folder it starts at.
///
/// Each folder is reopened from the share root, one `openat` per level, so a
/// walk costs time and memory in proportion to the square of the depth. A
/// deeper tree is refused with a 400 ([`TooDeep`]) instead of being cut short,
/// because the totals or the archive would be wrong. Writes can't bound this
/// (a rename moves a whole subtree under a deep parent), so the walk does.
pub const MAX_DEPTH: usize = 1024;

/// A walk found a folder more than [`MAX_DEPTH`] levels below its start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooDeep;

impl std::fmt::Display for TooDeep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Folder is nested more than {MAX_DEPTH} levels deep")
    }
}

impl std::error::Error for TooDeep {}

impl From<TooDeep> for io::Error {
    /// For walks that return `io::Result`; `AppError` turns it back into a 400.
    fn from(e: TooDeep) -> Self {
        io::Error::other(e)
    }
}

impl From<TooDeep> for crate::error::AppError {
    fn from(e: TooDeep) -> Self {
        Self::bad_request(e.to_string())
    }
}

/// Shared flag telling a blocking walk its client is gone.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// `Err(Interrupted)` once cancelled, so a walk can bail out with `?`.
    pub fn check(&self) -> io::Result<()> {
        if self.is_cancelled() {
            Err(io::Error::new(io::ErrorKind::Interrupted, "walk cancelled"))
        } else {
            Ok(())
        }
    }
}

/// Cancels its [`Cancel`] when dropped.
struct CancelOnDrop(Cancel);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Run a blocking tree walk with the concurrency limit and cancel-on-drop.
///
/// If the request future is dropped (the client went away) the flag is set and
/// the walk stops at its next directory. The walk's permit is released when
/// the walk really ends, not when the future drops, so abandoned walks still
/// count against the limit until they've stopped.
pub async fn run<T, F>(st: &AppState, f: F) -> AppResult<T>
where
    T: Send + 'static,
    F: FnOnce(&Cancel) -> AppResult<T> + Send + 'static,
{
    run_with(st.walks.clone(), f).await
}

async fn run_with<T, F>(walks: Arc<Semaphore>, f: F) -> AppResult<T>
where
    T: Send + 'static,
    F: FnOnce(&Cancel) -> AppResult<T> + Send + 'static,
{
    // Cancel-safe: a dropped request leaves the queue without taking a permit.
    let permit = walks
        .acquire_owned()
        .await
        .expect("the walk semaphore is never closed");
    let cancel = Cancel::new();
    let _guard = CancelOnDrop(cancel.clone());
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        f(&cancel)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_fails_only_after_cancel() {
        let c = Cancel::new();
        assert!(c.check().is_ok());
        let clone = c.clone();
        clone.cancel();
        assert_eq!(
            c.check().expect_err("cancelled").kind(),
            io::ErrorKind::Interrupted
        );
    }

    #[test]
    fn dropping_the_guard_cancels() {
        let c = Cancel::new();
        let guard = CancelOnDrop(c.clone());
        assert!(!c.is_cancelled());
        drop(guard);
        assert!(c.is_cancelled());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_the_request_cancels_a_running_walk() {
        use std::sync::mpsc;
        use std::time::Duration;

        let walks = Arc::new(Semaphore::new(1));
        let (started_tx, started_rx) = mpsc::channel();
        let (stopped_tx, stopped_rx) = mpsc::channel();
        let req = tokio::spawn(run_with(walks.clone(), move |cancel| {
            started_tx.send(()).expect("started");
            // A walk with no end of its own: only the flag stops it.
            while !cancel.is_cancelled() {
                std::thread::sleep(Duration::from_millis(5));
            }
            stopped_tx.send(()).expect("stopped");
            Ok(())
        }));
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("walk started");
        assert_eq!(walks.available_permits(), 0, "the walk holds its permit");

        req.abort(); // the client went away: the handler future is dropped
        stopped_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the walk saw the cancel flag");
        let _permit = tokio::time::timeout(Duration::from_secs(5), walks.acquire())
            .await
            .expect("the permit comes back once the walk ends")
            .expect("open");
    }

    #[tokio::test]
    async fn walks_beyond_the_limit_wait_and_leave_cleanly() {
        use std::time::Duration;

        let walks = Arc::new(Semaphore::new(1));
        let held = walks.clone().acquire_owned().await.expect("permit");
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        let queued = tokio::spawn(run_with(walks.clone(), move |_| {
            flag.store(true, Ordering::SeqCst);
            Ok(())
        }));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!ran.load(Ordering::SeqCst), "must wait for a permit");
        queued.abort();
        let _ = queued.await;
        drop(held);
        assert_eq!(walks.available_permits(), 1);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !ran.load(Ordering::SeqCst),
            "an abandoned request never walks"
        );
    }
}
