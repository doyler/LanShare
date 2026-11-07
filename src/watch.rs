//! Filesystem watcher: turns changes made outside LanShare (or by other
//! processes) into directory-change events. Changes made through the API are
//! also published directly by the handlers, so live refresh keeps working for
//! those even if the watcher can't be started.

use std::path::{Component, Path};

use notify::{EventKind, RecursiveMode, Watcher};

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

/// Start watching the share root in a background thread (initial recursive
/// registration can take a while on large trees).
pub fn start(state: AppState) {
    std::thread::spawn(move || {
        let st = state.clone();
        let root = st.root.clone();
        let handler = move |res: notify::Result<notify::Event>| {
            let Ok(event) = res else { return };
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            for p in &event.paths {
                if p
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().ends_with(PARTIAL_SUFFIX))
                {
                    continue;
                }
                if let Some(rel) = rel_of(&root, p) {
                    if !rel.is_empty() {
                        st.publish(parent_rel(&rel));
                    }
                    // Some backends (FSEvents) report the directory itself.
                    st.publish(&rel);
                }
            }
        };
        let mut watcher = match notify::recommended_watcher(handler) {
            Ok(w) => w,
            Err(e) => {
                tracing::warn!(
                    "file watcher unavailable ({e}); live refresh will only show changes made through LanShare"
                );
                return;
            }
        };
        if let Err(e) = watcher.watch(&state.root, RecursiveMode::Recursive) {
            tracing::warn!(
                "could not watch the shared folder ({e}); live refresh will only show changes made through LanShare"
            );
            return;
        }
        if let Ok(mut slot) = state.watcher.lock() {
            *slot = Some(watcher);
        }
    });
}
