use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use tokio::sync::{broadcast, watch};

pub type AppState = Arc<Inner>;

pub struct Inner {
    /// Canonicalized share root.
    pub root: PathBuf,
    pub read_only: bool,
    pub max_upload: Option<u64>,
    /// Lowercased host names (without port) accepted in the `Host` header.
    pub allowed_hosts: HashSet<String>,
    /// Relative paths (`""` = root) of directories whose contents changed.
    pub events: broadcast::Sender<String>,
    /// Keeps the filesystem watcher (native or polling) alive.
    pub watcher: Mutex<Option<Box<dyn std::any::Any + Send>>>,
    pub started: SystemTime,
    /// Flips to `true` once when the server starts shutting down.
    pub shutdown: watch::Sender<bool>,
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
        let _ = self.events.send(dir_rel.to_string());
    }
}
