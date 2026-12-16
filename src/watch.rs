//! Filesystem watcher: turns changes made outside LanShare (or by other
//! processes) into directory-change events. Changes made through the API are
//! also published directly by the handlers, so live refresh keeps working for
//! those even if the watcher can't be started.
//!
//! The native watcher (inotify, FSEvents, ...) is preferred. If it can't be
//! set up (typically inotify's `fs.inotify.max_user_watches` on a big tree),
//! a `PollWatcher` takes over so external changes still appear.
//!
//! The trash (`.lanshare-trash/`) holds what was deleted and can be huge, and
//! `notify` can't exclude a path from a recursive watch. So the share root is
//! watched non-recursively, plus each top-level folder except the trash
//! recursively. A top-level folder that appears (created or renamed in) is
//! added by a follower thread: `watch` can't be called from the event handler
//! itself, which would wait on the thread it is running on.

use std::collections::HashSet;
use std::path::{Component, Path};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use notify::event::ModifyKind;
use notify::{Config, EventKind, PollWatcher, RecursiveMode, Watcher};

use crate::paths::{PARTIAL_SUFFIX, TRASH_DIR};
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

/// Is `rel` the trash folder or something inside it? The trash is internal
/// state: moving items in and purging them must not wake any viewer.
fn in_trash(rel: &str) -> bool {
    rel.split('/')
        .next()
        .is_some_and(|first| first.eq_ignore_ascii_case(TRASH_DIR))
}

/// How often the fallback poller rescans the tree. Short enough that a change
/// shows up within about 5 s even after the scan itself.
const POLL_INTERVAL: Duration = Duration::from_secs(3);

/// Event handler shared by the native and the polling watcher.
type Handler = Box<dyn FnMut(notify::Result<notify::Event>) + Send>;

/// The handler for `state`, and the receiver of the names of top-level
/// entries that were created, removed or renamed (see [`follow`]).
fn handler(state: AppState) -> (Handler, Receiver<String>) {
    let root = state.root.clone();
    let (tx, rx) = channel::<String>();
    let handler = move |res: notify::Result<notify::Event>| {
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
                if in_trash(&rel) {
                    continue;
                }
                let top_level = !rel.is_empty() && !rel.contains('/');
                let membership = matches!(
                    event.kind,
                    EventKind::Create(_)
                        | EventKind::Remove(_)
                        | EventKind::Modify(ModifyKind::Name(_))
                );
                if top_level && membership {
                    let _ = tx.send(rel.clone());
                }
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
    };
    (Box::new(handler), rx)
}

/// A top-level entry that is a real folder: not a link, which the app never
/// follows.
fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

fn is_trash(name: &str) -> bool {
    name.eq_ignore_ascii_case(TRASH_DIR)
}

/// Register the share: the root itself without descending, then each
/// top-level folder except the trash with everything below it. The root comes
/// first so that a folder created while the rest is registered still raises an
/// event. Returns the names of the folders watched.
fn watch_share<W: Watcher>(w: &mut W, root: &Path) -> notify::Result<HashSet<String>> {
    w.watch(root, RecursiveMode::NonRecursive)?;
    let mut watched = HashSet::new();
    for entry in std::fs::read_dir(root)
        .map_err(notify::Error::io)?
        .flatten()
    {
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if is_dir && !is_trash(&name) {
            w.watch(&entry.path(), RecursiveMode::Recursive)?;
            watched.insert(name);
        }
    }
    Ok(watched)
}

/// Bring the watch on the top-level entry `name` in line with the disk, which
/// makes the order of the events that led here irrelevant. A folder is watched
/// again every time, because the backend drops the watch of one that was
/// renamed away, and a name that was renamed away and back is the same name.
fn sync_top_level<W: Watcher>(
    w: &mut W,
    root: &Path,
    name: &str,
    watched: &mut HashSet<String>,
) -> notify::Result<()> {
    if is_trash(name) {
        return Ok(());
    }
    let path = root.join(name);
    if is_real_dir(&path) {
        match w.watch(&path, RecursiveMode::Recursive) {
            // Gone again before we got to it: its removal is the next message.
            Err(e) if matches!(e.kind, notify::ErrorKind::PathNotFound) => {}
            Err(e) => return Err(e),
            Ok(()) => {
                watched.insert(name.to_owned());
            }
        }
    } else if watched.remove(name) {
        // Some backends dropped it already; either way it is not watched now.
        let _ = w.unwatch(&path);
    }
    Ok(())
}

/// Keep the watches of the top-level folders current as they come and go,
/// until the watcher is dropped. It holds the watcher weakly: the handler that
/// feeds `rx` lives inside the watcher, and a strong reference here would keep
/// both alive forever.
fn follow<W: Watcher + Send + 'static>(
    watcher: Weak<Mutex<W>>,
    rx: Receiver<String>,
    state: AppState,
    mut watched: HashSet<String>,
) {
    for name in rx {
        let Some(watcher) = watcher.upgrade() else {
            break;
        };
        let Ok(mut w) = watcher.lock() else { break };
        match sync_top_level(&mut *w, &state.root, &name, &mut watched) {
            // Whatever happened inside the folder before it was watched.
            Ok(()) => state.publish(&name),
            Err(e) => tracing::warn!(
                "could not watch the new folder {name:?} ({e}); changes made inside it outside LanShare may not show up.{}",
                limit_hint(&e)
            ),
        }
    }
}

/// Register the share with `watcher`, keep it alive in `state` and start the
/// thread that follows the top-level folders. On an error the watcher is
/// dropped (and its registrations released) before this returns.
fn install<W: Watcher + Send + 'static>(
    state: &AppState,
    mut watcher: W,
    rx: Receiver<String>,
) -> notify::Result<()> {
    let watched = watch_share(&mut watcher, &state.root)?;
    let watcher = Arc::new(Mutex::new(watcher));
    let weak = Arc::downgrade(&watcher);
    let followed = state.clone();
    std::thread::spawn(move || follow(weak, rx, followed, watched));
    if let Ok(mut slot) = state.watcher.lock() {
        *slot = Some(Box::new(watcher));
    }
    Ok(())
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

fn warn_fallback(what: &str, e: &notify::Error, interval: Duration) {
    tracing::warn!(
        "{what} ({e}); falling back to polling every {} s, so changes made outside LanShare can take that long to appear.{}",
        interval.as_secs(),
        limit_hint(e)
    );
}

/// Poll the share root every `interval`. Blocking: the first scan of a big
/// tree takes a while.
fn run_polling(state: &AppState, interval: Duration) {
    let config = Config::default().with_poll_interval(interval);
    let (handler, rx) = handler(state.clone());
    let watcher = match PollWatcher::new(handler, config) {
        Ok(w) => w,
        Err(e) => {
            tracing::warn!(
                "could not start the polling watcher ({e}); live refresh will only show changes made through LanShare"
            );
            return;
        }
    };
    if let Err(e) = install(state, watcher, rx) {
        tracing::warn!(
            "could not poll the shared folder ({e}); live refresh will only show changes made through LanShare"
        );
    }
}

/// Watch the share root by polling instead of with the native watcher. This
/// is what `start` falls back to; it is public so it can be tested on any OS.
pub fn start_polling(state: AppState, interval: Duration) {
    std::thread::spawn(move || run_polling(&state, interval));
}

/// Try the native watcher built by `make_native`, and poll every `interval`
/// instead if it can't be built or can't watch the share root. Blocking, like
/// `run_polling`. A parameter so that tests can inject both failures.
fn start_with<W: Watcher + Send + 'static>(
    state: &AppState,
    interval: Duration,
    make_native: impl FnOnce(Handler) -> notify::Result<W>,
) {
    let (handler, rx) = handler(state.clone());
    let watcher = match make_native(handler) {
        Ok(w) => w,
        Err(e) => {
            warn_fallback("file watcher unavailable", &e, interval);
            return run_polling(state, interval);
        }
    };
    // On an error `install` has already released whatever it registered.
    if let Err(e) = install(state, watcher, rx) {
        warn_fallback("could not watch the shared folder", &e, interval);
        run_polling(state, interval);
    }
}

/// Start watching the share in a background thread (the initial recursive
/// registration can take a while on large trees).
pub fn start(state: AppState) {
    std::thread::spawn(move || {
        start_with(&state, POLL_INTERVAL, notify::recommended_watcher);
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
        let log = logged(|| warn_fallback("could not watch the shared folder", &e, POLL_INTERVAL));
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
        let log = logged(|| warn_fallback("file watcher unavailable", &e, POLL_INTERVAL));
        assert!(log.contains("file watcher unavailable (boom)"), "{log}");
        assert!(log.contains("falling back to polling"), "{log}");
        assert_eq!(
            log.contains("sysctl"),
            cfg!(target_os = "linux"),
            "hint should appear only on Linux: {log}"
        );
    }

    /// A native watcher that registers nothing: `watch` fails with `error`
    /// (or succeeds if there is none), and dropping it notes whether polling
    /// had already taken over by then.
    struct FakeWatcher {
        state: AppState,
        error: Option<notify::ErrorKind>,
        /// `Some(true)` once dropped before any watcher was installed.
        dropped_first: Arc<Mutex<Option<bool>>>,
    }

    impl Watcher for FakeWatcher {
        fn new<F: notify::EventHandler>(_: F, _: Config) -> notify::Result<Self> {
            Err(notify::Error::generic(
                "the tests build FakeWatcher directly",
            ))
        }
        fn watch(&mut self, _: &Path, _: RecursiveMode) -> notify::Result<()> {
            match self.error.take() {
                Some(kind) => Err(notify::Error::new(kind)),
                None => Ok(()),
            }
        }
        fn unwatch(&mut self, _: &Path) -> notify::Result<()> {
            Ok(())
        }
        fn kind() -> notify::WatcherKind {
            notify::WatcherKind::NullWatcher
        }
    }

    impl Drop for FakeWatcher {
        fn drop(&mut self) {
            let none_yet = self.state.watcher.lock().expect("lock").is_none();
            *self.dropped_first.lock().expect("lock") = Some(none_yet);
        }
    }

    /// Records every `watch` and `unwatch` it is asked for.
    #[derive(Default)]
    struct RecordingWatcher {
        calls: Vec<(String, Option<RecursiveMode>)>,
    }

    impl Watcher for RecordingWatcher {
        fn new<F: notify::EventHandler>(_: F, _: Config) -> notify::Result<Self> {
            Ok(Self::default())
        }
        fn watch(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
            self.calls.push((name_of(path), Some(mode)));
            Ok(())
        }
        fn unwatch(&mut self, path: &Path) -> notify::Result<()> {
            self.calls.push((name_of(path), None));
            Ok(())
        }
        fn kind() -> notify::WatcherKind {
            notify::WatcherKind::NullWatcher
        }
    }

    /// The last component, or "<root>" for the share root `root()` below.
    fn name_of(path: &Path) -> String {
        match path.file_name().and_then(|n| n.to_str()) {
            Some("share") => "<root>".into(),
            Some(n) => n.into(),
            None => String::new(),
        }
    }

    fn share_with(dirs: &[&str]) -> (tempfile::TempDir, std::path::PathBuf) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("share");
        std::fs::create_dir(&root).expect("mkdir");
        for d in dirs {
            std::fs::create_dir_all(root.join(d)).expect("mkdir");
        }
        (tmp, root)
    }

    #[test]
    fn watch_share_skips_the_trash_files_and_links() {
        let (_tmp, root) = share_with(&["a", "b/deep", ".LanShare-Trash/id"]);
        std::fs::write(root.join("f.txt"), b"x").expect("write");
        #[cfg(unix)]
        std::os::unix::fs::symlink(_tmp.path(), root.join("link")).expect("symlink");
        let mut w = RecordingWatcher::default();

        let watched = watch_share(&mut w, &root).expect("watch_share");

        assert_eq!(
            w.calls[0],
            ("<root>".into(), Some(RecursiveMode::NonRecursive))
        );
        let mut rest = w.calls[1..].to_vec();
        rest.sort();
        assert_eq!(
            rest,
            [
                ("a".to_string(), Some(RecursiveMode::Recursive)),
                ("b".to_string(), Some(RecursiveMode::Recursive)),
            ]
        );
        assert_eq!(watched, HashSet::from(["a".to_string(), "b".to_string()]));
    }

    #[test]
    fn sync_top_level_follows_folders_as_they_come_and_go() {
        let (_tmp, root) = share_with(&[".lanshare-trash"]);
        let mut w = RecordingWatcher::default();
        let mut watched = HashSet::new();

        // A new folder is watched with everything below it.
        std::fs::create_dir(root.join("new")).expect("mkdir");
        sync_top_level(&mut w, &root, "new", &mut watched).expect("sync");
        assert_eq!(
            w.calls,
            [("new".to_string(), Some(RecursiveMode::Recursive))]
        );
        assert!(watched.contains("new"));

        // A file is not a folder, and was never watched: nothing to undo.
        std::fs::write(root.join("f"), b"x").expect("write");
        sync_top_level(&mut w, &root, "f", &mut watched).expect("sync");
        assert_eq!(w.calls.len(), 1);

        // The trash is left alone in any case, even though it is there.
        sync_top_level(&mut w, &root, ".lanshare-trash", &mut watched).expect("sync");
        sync_top_level(&mut w, &root, ".LANSHARE-TRASH", &mut watched).expect("sync");
        assert_eq!(w.calls.len(), 1);

        // Removed: the watch goes, once.
        std::fs::remove_dir(root.join("new")).expect("rmdir");
        sync_top_level(&mut w, &root, "new", &mut watched).expect("sync");
        sync_top_level(&mut w, &root, "new", &mut watched).expect("sync");
        assert_eq!(w.calls.len(), 2);
        assert_eq!(w.calls[1], ("new".to_string(), None));
        assert!(watched.is_empty());
    }

    const TEST_INTERVAL: Duration = Duration::from_millis(200);

    fn test_state() -> (tempfile::TempDir, AppState) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (_, state) = crate::build_app(crate::ServerConfig {
            root: tmp.path().to_path_buf(),
            read_only: false,
            max_upload: None,
            trash_days: 30,
            allow_hosts: Vec::new(),
            ignore_names: Vec::new(),
            watch: false,
        })
        .expect("build_app");
        (tmp, state)
    }

    /// Change the share root from outside LanShare and wait for the event.
    fn assert_external_change_is_published(state: &AppState) {
        let mut rx = state.events.subscribe();
        // Let the poller take its first snapshot before the change.
        std::thread::sleep(Duration::from_millis(600));
        std::fs::write(state.root.join("a.txt"), b"x").expect("write");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match rx.try_recv() {
                Ok(crate::state::FsEvent::Changed(dir)) if dir.is_empty() => return,
                Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
                Err(_) => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "no directory event from the polling fallback"
                    );
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }

    #[test]
    fn falls_back_to_polling_when_the_native_watcher_cannot_start() {
        let (_tmp, state) = test_state();
        let log = logged(|| {
            start_with(&state, TEST_INTERVAL, |_| -> notify::Result<FakeWatcher> {
                Err(notify::Error::io(io::Error::from_raw_os_error(24)))
            });
        });
        assert!(log.contains("WARN"), "{log}");
        assert!(log.contains("file watcher unavailable"), "{log}");
        assert!(log.contains("falling back to polling"), "{log}");
        assert!(log.contains("fs.inotify.max_user_instances"), "{log}");
        assert_external_change_is_published(&state);
    }

    #[test]
    fn falls_back_to_polling_when_the_native_watch_fails() {
        let (_tmp, state) = test_state();
        let dropped_first = Arc::new(Mutex::new(None));
        let fake = FakeWatcher {
            state: state.clone(),
            error: Some(notify::ErrorKind::MaxFilesWatch),
            dropped_first: dropped_first.clone(),
        };
        let log = logged(|| start_with(&state, TEST_INTERVAL, |_| Ok(fake)));
        assert!(log.contains("WARN"), "{log}");
        assert!(log.contains("could not watch the shared folder"), "{log}");
        assert!(log.contains("falling back to polling"), "{log}");
        assert!(log.contains("fs.inotify.max_user_watches"), "{log}");
        assert_eq!(
            *dropped_first.lock().expect("lock"),
            Some(true),
            "the native watcher must be dropped before polling starts"
        );
        assert_external_change_is_published(&state);
    }

    #[test]
    fn a_native_watcher_that_works_is_kept_and_nothing_is_polled() {
        let (_tmp, state) = test_state();
        let dropped_first = Arc::new(Mutex::new(None));
        let fake = FakeWatcher {
            state: state.clone(),
            error: None,
            dropped_first: dropped_first.clone(),
        };
        let log = logged(|| start_with(&state, TEST_INTERVAL, |_| Ok(fake)));
        assert!(!log.contains("WARN"), "{log}");
        assert!(state.watcher.lock().expect("lock").is_some());
        assert_eq!(*dropped_first.lock().expect("lock"), None);
    }
}
