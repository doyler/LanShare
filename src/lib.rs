//! LanShare: a fast, simple LAN file-sharing server.

pub mod config;
pub mod confined;
pub mod error;
pub mod fdlimit;
pub mod linger;
pub mod logging;
pub mod paths;
pub mod routes;
pub mod security;
pub mod state;
pub mod trash;
pub mod util;
pub mod walk;
pub mod watch;
pub mod zip_stream;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use axum::Router;
use tokio::sync::broadcast;

pub use state::AppState;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Share root (must exist; it is canonicalized here).
    pub root: PathBuf,
    pub read_only: bool,
    /// When set, every mutating request must carry it in `X-LanShare-Passphrase`.
    pub passphrase: Option<String>,
    pub max_upload: Option<u64>,
    /// Days deleted items are kept in the trash; 0 deletes permanently.
    pub trash_days: u32,
    pub allow_hosts: Vec<String>,
    /// Folder names the web UI skips on a folder drop or pick, already resolved
    /// (see `config::resolve_ignore`). Served in `/api/info`; never enforced.
    pub ignore_names: Vec<String>,
    /// Start the filesystem watcher for live refresh.
    pub watch: bool,
}

/// The machine's host name, lowercased.
pub fn hostname() -> String {
    gethostname::gethostname()
        .to_string_lossy()
        .trim()
        .to_ascii_lowercase()
}

/// Build the application router and its shared state.
pub fn build_app(cfg: ServerConfig) -> std::io::Result<(Router, AppState)> {
    let root = paths::canonical_root(&cfg.root)?;
    let share = cap_std::fs::Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
    let (events, _) = broadcast::channel(1024);
    let state: AppState = Arc::new(state::Inner {
        root,
        share,
        read_only: cfg.read_only,
        passphrase: cfg.passphrase,
        max_upload: cfg.max_upload,
        trash_days: cfg.trash_days,
        allowed_hosts: security::build_allowed_hosts(&hostname(), &cfg.allow_hosts),
        ignore_names: cfg.ignore_names,
        events,
        watcher: Mutex::new(None),
        started: SystemTime::now(),
        shutdown: tokio::sync::watch::channel(false).0,
        walks: Arc::new(tokio::sync::Semaphore::new(walk::MAX_CONCURRENT_WALKS)),
    });
    if cfg.watch {
        watch::start(state.clone());
    }
    Ok((routes::router(state.clone()), state))
}
