//! Filesystem watcher: turns changes made outside LanShare (or by other
//! processes) into directory-change events. Changes made through the API are
//! also published directly by the handlers, so live refresh keeps working for
//! those even if the watcher can't be started.
//!
//! The native watcher (inotify, FSEvents, ...) is preferred. If it can't be
//! set up (typically inotify's `fs.inotify.max_user_watches` on a big tree),
//! a `PollWatcher` takes over so external changes still appear.

use std::path::{Component, Path};
use std::time::Duration;

use notify::{Config, EventKind, PollWatcher, RecursiveMode, Watcher};

use crate::paths::PARTIAL_SUFFIX;
use crate::state::AppState;

fn rel_of(root: &Path, p: &Path) -> Option<String> {
    let rel = p.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(s) => parts.push(s.to_str()?.to_string()),
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

fn parent_rel(rel: &str) -> &str {
    rel.rfind('/').map(|i| &rel[..i]).unwrap_or("")
}

/// How often the fallback poller rescans the tree. Short enough that a change
/// shows up within about 5 s even after the scan itself.
const POLL_INTERVAL: Duration = Duration::from_secs(3);

/// Event handler shared by the native and the polling watcher.
fn handler(state: AppState) -> impl FnMut(notify::Result<notify::Event>) + Send + 'static {
    let root = state.root.clone();
    move |res| {
        let Ok(event) = res else { return };
        if matches!(event.kind, EventKind::Access(_)) {
            return;
        }
        for p in &event.paths {
            if p.file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with(PARTIAL_SUFFIX))
            {
                continue;
            }
            if let Some(rel) = rel_of(&root, p) {
                if !rel.is_empty() {
                    state.publish(parent_rel(&rel));
                }
                // Some backends (FSEvents) report the directory itself.
                state.publish(&rel);
                // Viewers of a deleted folder (or one inside it) must leave.
                if !rel.is_empty() && matches!(event.kind, EventKind::Remove(_)) {
                    state.publish_removed(&rel);
                }
            }
        }
    }
}

/// What the operator can do about a failed native watch, if we can tell.
fn limit_hint(e: &notify::Error) -> &'static str {
    const WATCHES: &str = " On Linux, raise the limit: `sudo sysctl fs.inotify.max_user_watches=524288` (make it permanent in /etc/sysctl.d/).";
    const INSTANCES: &str = " On Linux, raise the limit: `sudo sysctl fs.inotify.max_user_instances=512` (make it permanent in /etc/sysctl.d/).";
    const EMFILE: i32 = 24;
    match &e.kind {
        notify::ErrorKind::MaxFilesWatch => WATCHES,
        notify::ErrorKind::Io(io) if io.raw_os_error() == Some(EMFILE) => INSTANCES,
        _ if cfg!(target_os = "linux") => {
            " If this is an inotify limit, raise `fs.inotify.max_user_watches` (and `max_user_instances`) with sysctl."
        }
        _ => "",
    }
}

fn warn_fallback(what: &str, e: &notify::Error) {
    tracing::warn!(
        "{what} ({e}); falling back to polling every {} s, so changes made outside LanShare can take that long to appear.{}",
        POLL_INTERVAL.as_secs(),
        limit_hint(e)
    );
}

/// Poll the share root every `interval`. Blocking: the first scan of a big
/// tree takes a while.
fn run_polling(state: &AppState, interval: Duration) {
    let config = Config::default().with_poll_interval(interval);
    let mut watcher = match PollWatcher::new(handler(state.clone()), config) {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!(
                "could not start the polling watcher ({e}); live refresh will only show changes made through LanShare"
            );
            return;
        }
    };
    if let Err(e) = watcher.watch(&state.root, RecursiveMode::Recursive) {
        tracing::warn!(
            "could not poll the shared folder ({e}); live refresh will only show changes made through LanShare"
        );
        return;
    }
    if let Ok(mut slot) = state.watcher.lock() {
        *slot = Some(Box::new(watcher));
    }
}

/// Watch the share root by polling instead of with the native watcher. This
/// is what `start` falls back to; it is public so it can be tested on any OS.
pub fn start_polling(state: AppState, interval: Duration) {
    std::thread::spawn(move || run_polling(&state, interval));
}

/// Start watching the share root in a background thread (initial recursive
/// registration can take a while on large trees).
pub fn start(state: AppState) {
    std::thread::spawn(move || {
        let mut watcher = match notify::recommended_watcher(handler(state.clone())) {
            Ok(w) => w,
            Err(e) => {
                warn_fallback("file watcher unavailable", &e);
                return run_polling(&state, POLL_INTERVAL);
            }
        };
        if let Err(e) = watcher.watch(&state.root, RecursiveMode::Recursive) {
            // Release whatever was registered before polling the same tree.
            drop(watcher);
            warn_fallback("could not watch the shared folder", &e);
            return run_polling(&state, POLL_INTERVAL);
        }
        if let Ok(mut slot) = state.watcher.lock() {
            *slot = Some(Box::new(watcher));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hint_names_the_sysctl() {
        let e = notify::Error::new(notify::ErrorKind::MaxFilesWatch);
        assert!(limit_hint(&e).contains("fs.inotify.max_user_watches"));
        let e = notify::Error::io(std::io::Error::from_raw_os_error(24));
        assert!(limit_hint(&e).contains("fs.inotify.max_user_instances"));
    }
}
