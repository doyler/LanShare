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

    use std::io;
    use std::sync::{Arc, Mutex};

    #[test]
    fn hint_names_the_sysctl() {
        let e = notify::Error::new(notify::ErrorKind::MaxFilesWatch);
        assert!(limit_hint(&e).contains("fs.inotify.max_user_watches"));
        let e = notify::Error::io(io::Error::from_raw_os_error(24));
        assert!(limit_hint(&e).contains("fs.inotify.max_user_instances"));
    }

    /// Errors that aren't a known limit get the generic sysctl hint on Linux
    /// (where it may be an inotify limit) and no hint anywhere else.
    #[test]
    fn hint_for_other_errors_depends_on_the_os() {
        let other = [
            notify::Error::generic("boom"),
            notify::Error::path_not_found(),
            // An I/O error that isn't EMFILE (2 is ENOENT / ERROR_FILE_NOT_FOUND).
            notify::Error::io(io::Error::from_raw_os_error(2)),
        ];
        for e in &other {
            let hint = limit_hint(e);
            if cfg!(target_os = "linux") {
                assert!(hint.contains("fs.inotify.max_user_watches"), "{e}: {hint}");
                assert!(hint.contains("max_user_instances"), "{e}: {hint}");
                assert!(hint.contains("sysctl"), "{e}: {hint}");
            } else {
                assert_eq!(hint, "", "{e}");
            }
        }
    }

    #[test]
    fn rel_of_is_none_outside_the_root() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("share");
        assert_eq!(rel_of(&root, &tmp.path().join("elsewhere/a.txt")), None);
        // A sibling that merely shares the root's name as a prefix.
        assert_eq!(rel_of(&root, &tmp.path().join("share2/a.txt")), None);
        // Above the root.
        assert_eq!(rel_of(&root, tmp.path()), None);
    }

    #[test]
    fn rel_of_is_none_for_parent_components() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("share");
        let dotdot = root.join("..").join("a.txt");
        assert_eq!(rel_of(&root, &dotdot), None);
        let nested = root.join("sub").join("..").join("a.txt");
        assert_eq!(rel_of(&root, &nested), None);
    }

    #[cfg(unix)]
    #[test]
    fn rel_of_is_none_for_a_name_that_is_not_utf8() {
        use std::os::unix::ffi::OsStrExt;
        let root = Path::new("/share");
        let bad = root.join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt"));
        assert_eq!(rel_of(root, &bad), None);
    }

    #[test]
    fn rel_of_joins_nested_names_with_slashes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("share");
        assert_eq!(rel_of(&root, &root), Some(String::new()));
        assert_eq!(rel_of(&root, &root.join("a.txt")), Some("a.txt".into()));
        let nested = root.join("a").join("b").join("c.txt");
        assert_eq!(rel_of(&root, &nested), Some("a/b/c.txt".into()));
    }

    /// Collects what `tracing` would print, so a test can read the warning.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("lock").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Run `f` with a subscriber that records every event, and return the log.
    fn logged(f: impl FnOnce()) -> String {
        let out = Captured::default();
        let sink = out.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || sink.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::with_default(subscriber, f);
        let bytes = out.0.lock().expect("lock").clone();
        String::from_utf8(bytes).expect("utf-8 log")
    }

    #[test]
    fn warn_fallback_says_why_and_what_the_operator_can_do() {
        let e = notify::Error::new(notify::ErrorKind::MaxFilesWatch);
        let log = logged(|| warn_fallback("could not watch the shared folder", &e));
        assert!(log.contains("WARN"), "{log}");
        assert!(log.contains("could not watch the shared folder"), "{log}");
        assert!(log.contains(&e.to_string()), "{log}");
        assert!(
            log.contains("falling back to polling every 3 s"),
            "interval missing: {log}"
        );
        assert!(log.contains("fs.inotify.max_user_watches"), "{log}");
    }

    #[test]
    fn warn_fallback_for_an_unknown_error_has_no_stray_hint() {
        let e = notify::Error::generic("boom");
        let log = logged(|| warn_fallback("file watcher unavailable", &e));
        assert!(log.contains("file watcher unavailable (boom)"), "{log}");
        assert!(log.contains("falling back to polling"), "{log}");
        assert_eq!(
            log.contains("sysctl"),
            cfg!(target_os = "linux"),
            "hint should appear only on Linux: {log}"
        );
    }
}
