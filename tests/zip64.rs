//! Slow ZIP64 tests. Run with
//! `cargo test --release --test zip64 -- --ignored --test-threads=1`
//! (one at a time: each writes an archive of 4+ GB).
//!
//! Every archive is read in full by the `zip` crate (which checks each entry's
//! CRC-32 at end of data) and then cross-checked by two independent readers:
//! Python's `zipfile` through `scripts/zipcheck.py`, and Info-ZIP `unzip -tq`.
//! Both must be installed. Set `LANSHARE_ZIPCHECK_PYTHON` to pick the Python.

mod common;

use std::io::Read;
use std::path::Path;
use std::process::Command;

use common::start;

const U32_MAX: u64 = 0xFFFF_FFFF;

async fn fetch_zip(s: &common::TestServer, path: &str) -> std::path::PathBuf {
    // Stream to a temp file so a 4+ GB archive never sits in memory.
    let mut r = s
        .client
        .get(s.url(&format!("/api/zip?path={}", common::enc(path))))
        .send()
        .await
        .expect("zip");
    assert_eq!(r.status(), 200);
    let declared: u64 = r.headers()["content-length"]
        .to_str()
        .expect("cl")
        .parse()
        .expect("n");
    let out = s.outside.join("out.zip");
    let mut f = std::fs::File::create(&out).expect("create");
    let mut total = 0u64;
    while let Some(chunk) = r.chunk().await.expect("chunk") {
        total += chunk.len() as u64;
        std::io::Write::write_all(&mut f, &chunk).expect("write");
    }
    assert_eq!(total, declared);
    out
}

/// Read an entry to the end, discarding the data. The `zip` crate verifies the
/// CRC-32 when it reaches the end, so a wrong CRC or short data fails here.
fn read_fully(z: &mut zip::ZipArchive<std::fs::File>, name: &str) -> u64 {
    let mut e = z.by_name(name).expect("entry");
    std::io::copy(&mut e, &mut std::io::sink()).expect("read entry; CRC must match")
}

/// Validate `archive` with readers other than the `zip` crate: Python's
/// `zipfile` (`testzip()` plus the entry count and sizes) and, when
/// `run_unzip`, `unzip -tq`. `label` names the case in failure messages.
fn cross_check(
    label: &str,
    archive: &Path,
    count: usize,
    entries: &[(&str, u64)],
    run_unzip: bool,
) {
    let python = std::env::var("LANSHARE_ZIPCHECK_PYTHON").unwrap_or_else(|_| "python3".into());
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/zipcheck.py");
    let mut cmd = Command::new(&python);
    cmd.arg(script)
        .arg(archive)
        .args(["--count", &count.to_string()]);
    for (name, size) in entries {
        cmd.args(["--entry", &format!("{name}={size}")]);
    }
    let out = cmd.output().unwrap_or_else(|e| {
        panic!("{label}: cannot run `{python}` (set LANSHARE_ZIPCHECK_PYTHON): {e}")
    });
    assert!(
        out.status.success(),
        "{label}: Python zipfile rejected the archive: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if run_unzip {
        let out = Command::new("unzip")
            .arg("-tq")
            .arg(archive)
            .output()
            .unwrap_or_else(|e| panic!("{label}: cannot run `unzip` (Info-ZIP): {e}"));
        assert!(
            out.status.success(),
            "{label}: unzip -tq rejected the archive: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[tokio::test]
#[ignore = "writes and reads a 4.5 GB sparse file"]
async fn zip64_large_file() {
    let s = start().await;
    std::fs::create_dir(s.root.join("big")).expect("mkdir");
    let f = std::fs::File::create(s.path("big/huge.bin")).expect("create");
    let size = 4u64 * 1024 * 1024 * 1024 + 512 * 1024 * 1024;
    f.set_len(size).expect("sparse");
    drop(f);
    std::fs::write(s.path("big/after.txt"), b"after").expect("w");
    let out = fetch_zip(&s, "big").await;
    let mut z =
        zip::ZipArchive::new(std::fs::File::open(&out).expect("open")).expect("valid zip64");
    assert_eq!(z.by_name("big/huge.bin").expect("entry").size(), size);
    // Read all 4.5 GB, so the crate checks the entry's CRC.
    assert_eq!(read_fully(&mut z, "big/huge.bin"), size);
    let mut s2 = String::new();
    z.by_name("big/after.txt")
        .expect("entry")
        .read_to_string(&mut s2)
        .expect("read");
    assert_eq!(s2, "after");
    cross_check(
        "4.5 GB entry",
        &out,
        3,
        &[("big/huge.bin", size), ("big/after.txt", 5)],
        true,
    );
    let _ = std::fs::remove_file(out);
}

struct Boundary {
    label: &'static str,
    size: u64,
    /// Add an entry that sorts after the big one, so the archive has data and
    /// header bytes beyond the big entry.
    trailing: bool,
    /// Info-ZIP 6.0 misreports an entry of exactly 0xFFFFFFFF bytes that is
    /// followed by another entry (a bug in `unzip`: Python `zipfile`, 7z and
    /// bsdtar all read such an archive). Skip `unzip` for that one case.
    run_unzip: bool,
}

async fn check_boundary(c: &Boundary) {
    let s = start().await;
    std::fs::create_dir(s.root.join("b")).expect("mkdir");
    let f = std::fs::File::create(s.path("b/huge.bin")).expect("create");
    f.set_len(c.size).expect("sparse");
    drop(f);
    // Entries are sorted by name, so `zz-after.txt` follows `huge.bin`.
    if c.trailing {
        std::fs::write(s.path("b/zz-after.txt"), b"after").expect("w");
    }
    let out = fetch_zip(&s, "b").await;
    let mut z = zip::ZipArchive::new(std::fs::File::open(&out).expect("open")).expect(c.label);
    assert_eq!(
        z.by_name("b/huge.bin").expect("entry").size(),
        c.size,
        "{}",
        c.label
    );
    assert_eq!(
        read_fully(&mut z, "b/huge.bin"),
        c.size,
        "{}: bytes read",
        c.label
    );
    let mut entries = vec![("b/huge.bin", c.size)];
    if c.trailing {
        let mut text = String::new();
        z.by_name("b/zz-after.txt")
            .expect("entry")
            .read_to_string(&mut text)
            .expect("read");
        assert_eq!(text, "after", "{}", c.label);
        entries.push(("b/zz-after.txt", 5));
    }
    // The directory entry counts too.
    cross_check(c.label, &out, entries.len() + 1, &entries, c.run_unzip);
    // `s` removes the archive and the sparse file when it drops.
}

/// Entry sizes at the 4 GiB thresholds. One test, so only one 4+ GB archive
/// exists at a time.
#[tokio::test]
#[ignore = "writes and reads three to four archives of 4+ GB"]
async fn zip64_size_boundaries() {
    for c in [
        Boundary {
            label: "2^32 - 1 bytes, last entry",
            size: U32_MAX,
            trailing: false,
            run_unzip: true,
        },
        Boundary {
            label: "2^32 - 1 bytes, followed by another entry",
            size: U32_MAX,
            trailing: true,
            run_unzip: false,
        },
        Boundary {
            label: "2^32 bytes",
            size: U32_MAX + 1,
            trailing: true,
            run_unzip: true,
        },
        Boundary {
            label: "2^32 + 1 bytes",
            size: U32_MAX + 2,
            trailing: true,
            run_unzip: true,
        },
    ] {
        check_boundary(&c).await;
    }
}

#[tokio::test]
#[ignore = "creates 70,000 files"]
async fn zip64_many_entries() {
    let s = start().await;
    let dir = s.root.join("many");
    std::fs::create_dir(&dir).expect("mkdir");
    for i in 0..70_000 {
        std::fs::write(dir.join(format!("{i:05}.txt")), i.to_string()).expect("w");
    }
    let out = fetch_zip(&s, "many").await;
    let mut z =
        zip::ZipArchive::new(std::fs::File::open(&out).expect("open")).expect("valid zip64");
    assert_eq!(z.len(), 70_001);
    // Every entry is read and CRC-checked, then the readers cross-check it.
    for i in 0..70_000 {
        let mut text = String::new();
        z.by_name(&format!("many/{i:05}.txt"))
            .expect("entry")
            .read_to_string(&mut text)
            .expect("read");
        assert_eq!(text, i.to_string());
    }
    cross_check("70,001 entries", &out, 70_001, &[], true);
    let _ = std::fs::remove_file(out);
}
