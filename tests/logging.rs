//! The log filter: LanShare's own records pass, third-party chatter doesn't.
//! Regression test for #28 (`notify` logs a benign inotify EINVAL at INFO).

use std::io::Write;
use std::sync::{Arc, Mutex, Once};

use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Capture {
        self.clone()
    }
}

/// Route `log` records into `tracing`, as `lanshare::logging::init` does for the real binary.
fn bridge_log() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        tracing_log::LogTracer::init().unwrap();
    });
}

/// Emit one record per case with the filter for `verbose` installed, and return what was printed.
fn run(verbose: bool) -> String {
    bridge_log();
    let out = Capture::default();
    let subscriber = tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(out.clone()),
        )
        .with(lanshare::logging::filter(verbose));
    tracing::subscriber::with_default(subscriber, || {
        // What `notify` does through the `log` crate when a watched folder is removed.
        log::info!(target: "notify::inotify", "third-party info");
        log::debug!(target: "notify::inotify", "third-party debug");
        log::warn!(target: "notify::inotify", "third-party warn");
        tracing::info!(target: "lanshare::main", "own info");
        tracing::debug!(target: "lanshare::routes::upload", "own debug");
        tracing::warn!(target: "lanshare::watch", "own warn");
    });
    let bytes = out.0.lock().unwrap().clone();
    String::from_utf8(bytes).unwrap()
}

#[test]
fn default_keeps_own_info_and_drops_third_party_info() {
    let text = run(false);
    assert!(text.contains("own info"), "{text}");
    assert!(text.contains("own warn"), "{text}");
    assert!(text.contains("third-party warn"), "{text}");
    assert!(!text.contains("third-party info"), "{text}");
    assert!(!text.contains("third-party debug"), "{text}");
    assert!(!text.contains("own debug"), "{text}");
}

#[test]
fn verbose_adds_own_debug_but_not_third_party_info() {
    let text = run(true);
    assert!(text.contains("own debug"), "{text}");
    assert!(text.contains("own info"), "{text}");
    assert!(text.contains("third-party warn"), "{text}");
    assert!(!text.contains("third-party info"), "{text}");
    assert!(!text.contains("third-party debug"), "{text}");
}
