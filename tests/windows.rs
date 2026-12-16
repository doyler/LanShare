//! Windows-only integration tests: real Windows path rules and file semantics
//! (verbatim `\\?\` root, rename over an existing file, deleting files that
//! were just written) against a running server.
#![cfg(windows)]

mod common;

use common::{random_bytes, start};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const RESERVED: &[&str] = &["CON", "nul.txt", "a:b", "trailing."];

fn sha(b: &[u8]) -> Vec<u8> {
    Sha256::digest(b).to_vec()
}

#[tokio::test]
async fn upload_download_roundtrip_on_windows() {
    let s = start().await;
    assert!(
        s.root.to_string_lossy().starts_with(r"\\?\"),
        "server root should be canonical (verbatim): {:?}",
        s.root
    );

    // Upload into folders that don't exist yet, then download and compare.
    let data = random_bytes(5 * 1024 * 1024 + 17, 22);
    let r = s.upload("nested/dir/file.bin", "ask", data.clone()).await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.expect("json");
    assert_eq!(v["path"], "nested/dir/file.bin");
    let r = s.download("nested/dir/file.bin").await;
    assert_eq!(r.status(), 200);
    assert_eq!(sha(&r.bytes().await.expect("body")), sha(&data));
    assert_eq!(s.all_files(), vec!["nested/dir/file.bin".to_string()]);

    // Overwrite: the partial file is renamed over the existing one.
    let data2 = random_bytes(1024 * 1024, 23);
    let r = s
        .upload("nested/dir/file.bin", "overwrite", data2.clone())
        .await;
    assert_eq!(r.status(), 200);
    let r = s.download("nested/dir/file.bin").await;
    assert_eq!(sha(&r.bytes().await.expect("body")), sha(&data2));
    assert_eq!(s.all_files(), vec!["nested/dir/file.bin".to_string()]);

    // Keep both.
    let v: Value = s
        .upload("nested/dir/file.bin", "rename", b"third".to_vec())
        .await
        .json()
        .await
        .expect("json");
    assert_eq!(v["name"], "file (1).bin");

    // Rename (move across folders) and delete.
    let r = s
        .post_json(
            "/api/rename",
            json!({"from": "nested/dir/file (1).bin", "to": "nested/moved.bin"}),
        )
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(
        std::fs::read(s.path("nested/moved.bin")).expect("read"),
        b"third"
    );
    // Case-only rename on the case-insensitive filesystem.
    let r = s
        .post_json(
            "/api/rename",
            json!({"from": "nested/moved.bin", "to": "nested/MOVED.bin"}),
        )
        .await;
    assert_eq!(r.status(), 200);
    let v = s.list("nested").await;
    assert!(
        v["entries"]
            .as_array()
            .expect("arr")
            .iter()
            .any(|e| e["name"] == "MOVED.bin"),
        "{v}"
    );
    assert_eq!(s.delete("nested/MOVED.bin").await.status(), 200);
    assert_eq!(s.delete("nested").await.status(), 200);
    assert!(s.all_files().is_empty());
    assert!(!s.path("nested").exists());
}

/// A `SystemTime` on Windows counts 100 ns ticks from 1601 in 64 bits, so a
/// huge client `mtime` overflowed `UNIX_EPOCH + Duration` and panicked: the
/// finished upload came back as a 500 (#147). It is ignored like any
/// far-future time.
#[tokio::test]
async fn upload_huge_mtime_is_ignored_on_windows() {
    let s = start().await;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64;
    let r = s
        .client
        .put(s.url("/api/upload?path=a.txt&conflict=ask&mtime=9223372036854775807"))
        .header("X-LanShare", "1")
        .body("x")
        .send()
        .await
        .expect("upload");
    assert_eq!(r.status(), 200);
    assert_eq!(s.all_files(), vec!["a.txt".to_string()]);
    let v = s.list("").await;
    let modified = v["entries"][0]["modified"].as_i64().expect("modified");
    assert!(
        (modified - now_ms).abs() < 600_000,
        "stored as {modified}, expected about {now_ms}"
    );
}

#[tokio::test]
async fn reserved_names_rejected_over_http() {
    let s = start().await;
    std::fs::write(s.path("ok.txt"), b"ok").expect("write");
    for name in RESERVED {
        for rel in [name.to_string(), format!("sub/{name}")] {
            let r = s.upload(&rel, "overwrite", b"x".to_vec()).await;
            assert_eq!(r.status(), 400, "upload {rel:?}");
            let r = s.post_json("/api/mkdir", json!({"path": rel})).await;
            assert_eq!(r.status(), 400, "mkdir {rel:?}");
            let r = s
                .post_json("/api/rename", json!({"from": "ok.txt", "to": rel}))
                .await;
            assert_eq!(r.status(), 400, "rename to {rel:?}");
            let r = s.download(&rel).await;
            assert_eq!(r.status(), 400, "download {rel:?}");
        }
    }
    // Nothing was created; the source file is untouched.
    assert_eq!(s.all_files(), vec!["ok.txt".to_string()]);
    let dirs: Vec<_> = std::fs::read_dir(&s.root)
        .expect("read_dir")
        .flatten()
        .filter(|e| e.path().is_dir())
        .collect();
    assert!(dirs.is_empty(), "unexpected folders: {dirs:?}");
    assert_eq!(std::fs::read(s.path("ok.txt")).expect("read"), b"ok");
}

/// Open `rel` the way Word opens a `.docx`: readable and writable by others,
/// but not deletable or renamable while the handle lives.
fn hold_without_delete_share(path: &std::path::Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    const FILE_SHARE_WRITE: u32 = 2;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)
        .expect("open without delete sharing")
}

/// Without `FILE_SHARE_DELETE` the old name can't be removed after the
/// hard link to the trash. The move used to be reported anyway, leaving the
/// file in place with a second name in the trash (#161).
#[tokio::test]
async fn delete_of_a_file_held_open_fails_on_windows() {
    let s = start().await;
    std::fs::write(s.path("held.docx"), b"content").expect("write");
    let _held = hold_without_delete_share(&s.path("held.docx"));

    let r = s.delete("held.docx").await;
    assert!(!r.status().is_success(), "status {}", r.status());

    assert_eq!(
        std::fs::read(s.path("held.docx")).expect("read"),
        b"content"
    );
    assert!(s.trash_entries().await.is_empty());
    assert_eq!(s.all_files(), vec!["held.docx".to_string()]);
}

/// The same path serves rename: it used to answer 200 and leave both names.
#[tokio::test]
async fn rename_of_a_file_held_open_fails_on_windows() {
    let s = start().await;
    std::fs::write(s.path("held.docx"), b"content").expect("write");
    let _held = hold_without_delete_share(&s.path("held.docx"));

    let r = s
        .post_json(
            "/api/rename",
            json!({"from": "held.docx", "to": "renamed.docx"}),
        )
        .await;
    assert!(!r.status().is_success(), "status {}", r.status());

    assert_eq!(s.all_files(), vec!["held.docx".to_string()]);
    assert!(!s.path("renamed.docx").exists());
}
