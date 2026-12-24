//! A big trash must not cost inotify watches (#165). The count is read from
//! the whole test process, so this lives in its own test binary, where no other
//! test's watcher can add to it. Linux only: CI checks it.

#![cfg(target_os = "linux")]

use std::time::{Duration, Instant};

use lanshare::{ServerConfig, build_app};

/// Watches held by every inotify instance of this process.
fn inotify_watches() -> usize {
    let mut n = 0;
    for fd in std::fs::read_dir("/proc/self/fdinfo")
        .expect("fdinfo")
        .flatten()
    {
        if let Ok(info) = std::fs::read_to_string(fd.path()) {
            n += info
                .lines()
                .filter(|l| l.starts_with("inotify wd:"))
                .count();
        }
    }
    n
}

#[test]
fn a_trashed_tree_adds_no_inotify_watches() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("share");
    for top in ["a", "b", "c"] {
        std::fs::create_dir_all(root.join(top)).expect("mkdir");
    }
    for i in 0..1000 {
        std::fs::create_dir_all(root.join(format!(".lanshare-trash/id{i}/dir"))).expect("mkdir");
    }
    assert_eq!(inotify_watches(), 0, "nothing has been registered yet");

    let (_app, state) = build_app(ServerConfig {
        root,
        read_only: false,
        passphrase: None,
        max_upload: None,
        trash_days: 30,
        allow_hosts: Vec::new(),
        ignore_names: Vec::new(),
        watch: true,
    })
    .expect("build app");
    let deadline = Instant::now() + Duration::from_secs(20);
    while state.watcher.lock().expect("lock").is_none() {
        assert!(Instant::now() < deadline, "the watcher never registered");
        std::thread::sleep(Duration::from_millis(50));
    }

    // The root and its three folders, not the 2,000 below the trash.
    let n = inotify_watches();
    assert!(
        (4..50).contains(&n),
        "expected a handful of inotify watches, found {n}"
    );
}
