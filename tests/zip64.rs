//! Slow ZIP64 tests. Run with `cargo test --release --test zip64 -- --ignored`.

mod common;

use std::io::Read;

use common::start;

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
    let mut s2 = String::new();
    z.by_name("big/after.txt")
        .expect("entry")
        .read_to_string(&mut s2)
        .expect("read");
    assert_eq!(s2, "after");
    let _ = std::fs::remove_file(out);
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
    let mut s2 = String::new();
    z.by_name("many/69999.txt")
        .expect("entry")
        .read_to_string(&mut s2)
        .expect("read");
    assert_eq!(s2, "69999");
    let _ = std::fs::remove_file(out);
}
