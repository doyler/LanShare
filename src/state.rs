use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use tokio::sync::{Semaphore, broadcast, watch};

pub type AppState = Arc<Inner>;

/// What the event streams are told about the shared tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FsEvent {
    /// The contents of this directory changed. Matches that directory only.
    Changed(String),
    /// This path was deleted or renamed away. Matches it and everything below.
    Removed(String),
}

impl FsEvent {
    /// Does a viewer of directory `path` need to hear about this event?
    pub fn concerns(&self, path: &str) -> bool {
        match self {
            FsEvent::Changed(dir) => path == dir,
            FsEvent::Removed(dir) => {
                path == dir
                    || path
                        .strip_prefix(dir.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            }
        }
    }
}

pub struct Inner {
    /// Canonicalized share root.
    pub root: PathBuf,
    /// A handle on the share root, opened at startup. Reads go through it
    /// (see [`crate::confined`]) so that no path is walked a second time.
    pub share: cap_std::fs::Dir,
    pub read_only: bool,
    /// See [`crate::ServerConfig::passphrase`].
    pub passphrase: Option<String>,
    pub max_upload: Option<u64>,
    /// Days deleted items are kept in the trash; 0 deletes permanently.
    pub trash_days: u32,
    /// Lowercased host names (without port) accepted in the `Host` header.
    pub allowed_hosts: HashSet<String>,
    /// Folder names the web UI skips on a folder drop or pick. Served in
    /// `/api/info`; uploads through the API are never filtered.
    pub ignore_names: Vec<String>,
    /// Directory changes and removals, as relative paths (`""` = root).
    pub events: broadcast::Sender<FsEvent>,
    /// Keeps the filesystem watcher (native or polling) alive.
    pub watcher: Mutex<Option<Box<dyn std::any::Any + Send>>>,
    pub started: SystemTime,
    /// Flips to `true` once when the server starts shutting down.
    pub shutdown: watch::Sender<bool>,
    /// Permits for concurrent tree walks (`/api/zip`, `/api/count`); see
    /// [`crate::walk`].
    pub walks: Arc<Semaphore>,
}

impl Inner {
    /// Tell uploads and event streams to stop; the process is about to exit.
    pub fn begin_shutdown(&self) {
        self.shutdown.send_replace(true);
    }

    pub fn shutdown_rx(&self) -> watch::Receiver<bool> {
        self.shutdown.subscribe()
    }

    /// Announce that the contents of directory `dir_rel` changed.
    pub fn publish(&self, dir_rel: &str) {
        // No receivers is fine.
        let _ = self.events.send(FsEvent::Changed(dir_rel.to_string()));
    }

    /// Announce that `rel` is gone (deleted, or renamed to another name), so
    /// viewers of it or of any folder below it can leave.
    pub fn publish_removed(&self, rel: &str) {
        let _ = self.events.send(FsEvent::Removed(rel.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::FsEvent::{Changed, Removed};

    fn changed(d: &str) -> super::FsEvent {
        Changed(d.into())
    }
    fn removed(d: &str) -> super::FsEvent {
        Removed(d.into())
    }

    #[test]
    fn changed_matches_only_that_directory() {
        assert!(changed("a").concerns("a"));
        assert!(changed("").concerns(""));
        assert!(!changed("a").concerns("a/b"));
        assert!(!changed("a/b").concerns("a"));
    }

    #[test]
    fn removed_matches_the_path_and_everything_below() {
        assert!(removed("a").concerns("a"));
        assert!(removed("a").concerns("a/b"));
        assert!(removed("a").concerns("a/b/c"));
        assert!(!removed("a/b").concerns("a"));
    }

    #[test]
    fn removed_matches_whole_segments_only() {
        assert!(!removed("a").concerns("ab"));
        assert!(!removed("a").concerns("ab/c"));
        assert!(!removed("a").concerns(""));
    }
}
