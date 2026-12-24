mod common;

use std::io::Read;
use std::time::Duration;

use common::{Opts, enc, random_bytes, start, start_with};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

// `"` is not allowed in Windows file names, so the Windows variant drops it.
#[cfg(not(windows))]
const WEIRD: &str = "it's \"weird\" #1 & 100%.txt";
#[cfg(not(windows))]
const WEIRD_CD: &str = "filename*=UTF-8''it%27s%20%22weird%22%20#1%20&%20100%25.txt";
#[cfg(windows)]
const WEIRD: &str = "it's weird #1 & 100%.txt";
#[cfg(windows)]
const WEIRD_CD: &str = "filename*=UTF-8''it%27s%20weird%20#1%20&%20100%25.txt";
const JAPANESE: &str = "日本語 ✓.pdf";

fn sha(b: &[u8]) -> Vec<u8> {
    Sha256::digest(b).to_vec()
}

#[tokio::test]
async fn upload_download_roundtrip_with_hash() {
    let s = start().await;
    let data = random_bytes(20 * 1024 * 1024 + 123, 1);
    let r = s.upload("nested/dir/big.bin", "ask", data.clone()).await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.expect("json");
    assert_eq!(v["name"], "big.bin");
    assert_eq!(v["path"], "nested/dir/big.bin");
    assert_eq!(v["size"], data.len() as u64);

    let r = s.download("nested/dir/big.bin").await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["accept-ranges"], "bytes");
    let cd = r.headers()["content-disposition"]
        .to_str()
        .expect("cd")
        .to_string();
    assert!(cd.starts_with("attachment;"), "{cd}");
    let body = r.bytes().await.expect("body");
    assert_eq!(sha(&body), sha(&data));

    // No partial files left behind.
    assert_eq!(s.all_files(), vec!["nested/dir/big.bin".to_string()]);
}

#[tokio::test]
async fn upload_sets_mtime() {
    let s = start().await;
    let r = s
        .client
        .put(s.url("/api/upload?path=old.txt&mtime=1000000000000"))
        .header("X-LanShare", "1")
        .body("x")
        .send()
        .await
        .expect("send");
    assert_eq!(r.status(), 200);
    let v = s.list("").await;
    assert_eq!(v["entries"][0]["modified"], 1_000_000_000_000i64);
}

/// A client time that is far ahead, or too large for the platform's
/// `SystemTime` (Windows overflows long before `i64::MAX`), is ignored: the
/// file is stored with the server's time and the request succeeds (#147).
#[tokio::test]
async fn upload_ignores_out_of_range_mtime() {
    let s = start().await;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64;
    for (i, mtime) in [4_102_444_800_000i64, i64::MAX].into_iter().enumerate() {
        let name = format!("far{i}.txt");
        let r = upload_with(&s, &name, &format!("conflict=ask&mtime={mtime}"), b"x").await;
        assert_eq!(r.status(), 200, "mtime={mtime}");
        let (modified, size) = version_of(&s, &name).await;
        assert_eq!(size, 1);
        assert!(
            (modified - now_ms).abs() < 600_000,
            "mtime={mtime} stored as {modified}, expected about {now_ms}"
        );
    }
    assert_eq!(
        s.all_files(),
        vec!["far0.txt".to_string(), "far1.txt".to_string()]
    );
}

/// `/api/list`'s `modified` and `size` for the root entry `name`.
async fn version_of(s: &common::TestServer, name: &str) -> (i64, u64) {
    let v = s.list("").await;
    let e = v["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|e| e["name"] == name)
        .unwrap_or_else(|| panic!("{name} not listed: {v}"));
    (
        e["modified"].as_i64().expect("modified"),
        e["size"].as_u64().expect("size"),
    )
}

/// PUT `data` to `path` with `query` appended to the upload URL.
async fn upload_with(
    s: &common::TestServer,
    path: &str,
    query: &str,
    data: &[u8],
) -> reqwest::Response {
    s.client
        .put(s.url(&format!("/api/upload?path={}&{query}", enc(path))))
        .header("X-LanShare", "1")
        .body(data.to_vec())
        .send()
        .await
        .expect("upload")
}

#[tokio::test]
async fn upload_precondition_matches_overwrites() {
    let s = start().await;
    std::fs::write(s.path("n.txt"), b"one").expect("w");
    let (modified, size) = version_of(&s, "n.txt").await;
    let q = format!("conflict=overwrite&ifModified={modified}&ifSize={size}");
    let r = upload_with(&s, "n.txt", &q, b"two!").await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.expect("json");
    assert_eq!(std::fs::read(s.path("n.txt")).expect("r"), b"two!");
    // The response carries the new version, so the next save can chain on it.
    let (modified, size) = version_of(&s, "n.txt").await;
    assert_eq!(v["modified"], modified, "{v}");
    assert_eq!(v["size"], size);
    let q = format!("conflict=overwrite&ifModified={modified}&ifSize={size}");
    assert_eq!(upload_with(&s, "n.txt", &q, b"three").await.status(), 200);
    // Either check alone is honoured too.
    let (modified, size) = version_of(&s, "n.txt").await;
    let q = format!("conflict=overwrite&ifModified={modified}");
    assert_eq!(upload_with(&s, "n.txt", &q, b"four").await.status(), 200);
    let q = format!("conflict=overwrite&ifSize={size}");
    assert_eq!(upload_with(&s, "n.txt", &q, b"five").await.status(), 412);
    assert_eq!(std::fs::read(s.path("n.txt")).expect("r"), b"four");
    assert_eq!(s.all_files(), vec!["n.txt".to_string()]);
}

#[tokio::test]
async fn upload_precondition_stale_is_412() {
    let s = start().await;
    let f = s.path("n.txt");
    std::fs::write(&f, b"one").expect("w");
    let (modified, size) = version_of(&s, "n.txt").await;
    let q = format!("conflict=overwrite&ifModified={modified}&ifSize={size}");

    // Changed size.
    std::fs::write(&f, b"longer").expect("w");
    let r = upload_with(&s, "n.txt", &q, b"mine").await;
    assert_eq!(r.status(), 412);
    let v: Value = r.json().await.expect("json");
    assert_eq!(v["error"], "The file changed since it was opened");
    assert_eq!(std::fs::read(&f).expect("r"), b"longer");
    assert_eq!(s.all_files(), vec!["n.txt".to_string()]);

    // Same size, different mtime.
    std::fs::write(&f, b"uno").expect("w");
    std::fs::File::options()
        .write(true)
        .open(&f)
        .expect("open")
        .set_modified(std::time::UNIX_EPOCH + Duration::from_millis((modified - 5000) as u64))
        .expect("mtime");
    assert_eq!(upload_with(&s, "n.txt", &q, b"mine").await.status(), 412);
    assert_eq!(std::fs::read(&f).expect("r"), b"uno");
    assert_eq!(s.all_files(), vec!["n.txt".to_string()]);
}

#[tokio::test]
async fn upload_precondition_missing_file_is_412() {
    let s = start().await;
    std::fs::write(s.path("n.txt"), b"one").expect("w");
    let (modified, size) = version_of(&s, "n.txt").await;
    std::fs::remove_file(s.path("n.txt")).expect("rm");
    let q = format!("conflict=overwrite&ifModified={modified}&ifSize={size}");
    assert_eq!(upload_with(&s, "n.txt", &q, b"mine").await.status(), 412);
    assert!(s.all_files().is_empty(), "{:?}", s.all_files());
    // A folder in its place is still the folder error.
    std::fs::create_dir(s.path("n.txt")).expect("mkdir");
    assert_eq!(upload_with(&s, "n.txt", &q, b"mine").await.status(), 409);
}

#[tokio::test]
async fn upload_precondition_requires_overwrite() {
    let s = start().await;
    for conflict in ["ask", "skip", "rename"] {
        let q = format!("conflict={conflict}&ifModified=1");
        let r = upload_with(&s, "n.txt", &q, b"x").await;
        assert_eq!(r.status(), 400, "conflict={conflict}");
    }
    let r = upload_with(&s, "n.txt", "conflict=overwrite&ifSize=abc", b"x").await;
    assert_eq!(r.status(), 400);
    assert!(s.all_files().is_empty());
}

#[tokio::test]
async fn range_requests() {
    let s = start().await;
    let data = random_bytes(1000, 2);
    assert_eq!(s.upload("r.bin", "ask", data.clone()).await.status(), 200);

    let r = s
        .client
        .get(s.url("/api/download?path=r.bin"))
        .header("Range", "bytes=10-19")
        .send()
        .await
        .expect("range");
    assert_eq!(r.status(), 206);
    assert_eq!(r.headers()["content-range"], "bytes 10-19/1000");
    assert_eq!(&r.bytes().await.expect("b")[..], &data[10..20]);

    let r = s
        .client
        .get(s.url("/api/download?path=r.bin"))
        .header("Range", "bytes=990-")
        .send()
        .await
        .expect("range");
    assert_eq!(r.status(), 206);
    assert_eq!(&r.bytes().await.expect("b")[..], &data[990..]);

    let r = s
        .client
        .get(s.url("/api/download?path=r.bin"))
        .header("Range", "bytes=5000-")
        .send()
        .await
        .expect("range");
    assert_eq!(r.status(), 416);

    // A multi-range request is ignored: the whole file, with 200.
    let r = s
        .client
        .get(s.url("/api/download?path=r.bin"))
        .header("Range", "bytes=0-1,5-6")
        .send()
        .await
        .expect("range");
    assert_eq!(r.status(), 200);
    assert!(r.headers().get("content-range").is_none());
    assert_eq!(&r.bytes().await.expect("b")[..], &data[..]);
}

#[tokio::test]
async fn head_download_has_headers_and_no_body() {
    let s = start().await;
    let data = random_bytes(1000, 4);
    assert_eq!(s.upload("h.bin", "ask", data).await.status(), 200);

    let get = s.download("h.bin").await;
    assert_eq!(get.status(), 200);
    let get_headers = get.headers().clone();

    // Raw, so nothing between us and the wire hides a body.
    let (code, text) = s
        .raw("HEAD /api/download?path=h.bin HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .await;
    assert_eq!(code, 200, "{text}");
    let (head, body) = text.split_once("\r\n\r\n").expect("response head");
    assert_eq!(body, "", "HEAD must not send a body");
    let head = head.to_ascii_lowercase();
    assert!(head.contains("content-length: 1000\r\n"), "{head}");
    assert!(
        head.contains("content-disposition: attachment; filename=\"h.bin\""),
        "{head}"
    );

    // Same headers as GET, via a normal client too.
    let r = s
        .client
        .head(s.url("/api/download?path=h.bin"))
        .send()
        .await
        .expect("head");
    assert_eq!(r.status(), 200);
    for name in [
        "content-length",
        "content-disposition",
        "content-type",
        "last-modified",
        "accept-ranges",
    ] {
        assert_eq!(r.headers()[name], get_headers[name], "{name}");
    }
    assert!(r.bytes().await.expect("body").is_empty());

    // Errors keep working under HEAD, and a folder is still not a download.
    assert_eq!(
        s.post_json("/api/mkdir", json!({"path": "d"}))
            .await
            .status(),
        200
    );
    for (path, want) in [("nope.bin", 404), ("d", 400)] {
        let r = s
            .client
            .head(s.url(&format!("/api/download?path={path}")))
            .send()
            .await
            .expect("head");
        assert_eq!(r.status(), want, "{path}");
    }
}

#[tokio::test]
async fn multi_range_request_gets_whole_file() {
    let s = start().await;
    let data = random_bytes(1000, 5);
    assert_eq!(s.upload("r.bin", "ask", data.clone()).await.status(), 200);
    // Multi-range is deliberately ignored (RFC 9110 14.2; README): the whole
    // file with 200, not 416, not a multipart/byteranges body and not just the
    // first range. That includes a list whose ranges all miss the file.
    for range in [
        "bytes=0-1,5-6",
        "bytes=0-0, 10-19, 990-",
        "bytes=5000-6000,7000-8000",
    ] {
        let r = s
            .client
            .get(s.url("/api/download?path=r.bin"))
            .header("Range", range)
            .send()
            .await
            .expect("range");
        assert_eq!(r.status(), 200, "{range}");
        assert!(r.headers().get("content-range").is_none(), "{range}");
        let ct = r
            .headers()
            .get("content-type")
            .map(|v| v.to_str().expect("ct").to_string());
        assert!(
            !ct.is_some_and(|c| c.contains("multipart")),
            "{range}: multipart reply"
        );
        assert_eq!(&r.bytes().await.expect("body")[..], &data[..], "{range}");
    }

    // A single range that misses the file is still 416, with no file bytes.
    let r = s
        .client
        .get(s.url("/api/download?path=r.bin"))
        .header("Range", "bytes=5000-6000")
        .send()
        .await
        .expect("range");
    assert_eq!(r.status(), 416);
    assert_eq!(r.headers()["content-range"], "bytes */1000");
    assert!(r.bytes().await.expect("body").len() < 100);
}

#[tokio::test]
async fn range_honours_if_range() {
    let s = start().await;
    let data = random_bytes(1000, 3);
    assert_eq!(s.upload("r.bin", "ask", data.clone()).await.status(), 200);
    let last_modified = s.download("r.bin").await.headers()["last-modified"]
        .to_str()
        .expect("last-modified")
        .to_string();

    let ranged = |if_range: String| {
        s.client
            .get(s.url("/api/download?path=r.bin"))
            .header("Range", "bytes=10-19")
            .header("If-Range", if_range)
            .send()
    };

    // Entity-tags never match: we send no ETag.
    for etag in ["\"nope\"", "W/\"nope\""] {
        let r = ranged(etag.to_string()).await.expect("range");
        assert_eq!(r.status(), 200, "{etag}");
        assert!(r.headers().get("content-range").is_none());
        assert_eq!(&r.bytes().await.expect("b")[..], &data[..]);
    }

    // A date that isn't exactly Last-Modified gets the whole file.
    let r = ranged("Thu, 01 Jan 1970 00:00:00 GMT".into())
        .await
        .expect("range");
    assert_eq!(r.status(), 200);
    assert_eq!(&r.bytes().await.expect("b")[..], &data[..]);

    // The exact Last-Modified keeps the range.
    let r = ranged(last_modified).await.expect("range");
    assert_eq!(r.status(), 206);
    assert_eq!(r.headers()["content-range"], "bytes 10-19/1000");
    assert_eq!(&r.bytes().await.expect("b")[..], &data[10..20]);
}

#[tokio::test]
async fn conflict_modes() {
    let s = start().await;
    assert_eq!(
        s.upload("a.txt", "ask", b"one".to_vec()).await.status(),
        200
    );

    // ask -> 409 with a readable message
    let r = s.upload("a.txt", "ask", b"two".to_vec()).await;
    assert_eq!(r.status(), 409);
    let v: Value = r.json().await.expect("json");
    assert!(v["error"].as_str().expect("msg").contains("already exists"));

    // skip -> unchanged
    let r = s.upload("a.txt", "skip", b"two".to_vec()).await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.expect("json");
    assert_eq!(v["skipped"], true);
    assert_eq!(std::fs::read(s.root.join("a.txt")).expect("r"), b"one");

    // overwrite -> replaced
    let r = s.upload("a.txt", "overwrite", b"three".to_vec()).await;
    assert_eq!(r.status(), 200);
    assert_eq!(std::fs::read(s.root.join("a.txt")).expect("r"), b"three");

    // rename -> "a (1).txt", then "a (2).txt"
    let v: Value = s
        .upload("a.txt", "rename", b"4".to_vec())
        .await
        .json()
        .await
        .expect("j");
    assert_eq!(v["name"], "a (1).txt");
    let v: Value = s
        .upload("a.txt", "rename", b"5".to_vec())
        .await
        .json()
        .await
        .expect("j");
    assert_eq!(v["name"], "a (2).txt");
    assert_eq!(std::fs::read(s.root.join("a (2).txt")).expect("r"), b"5");

    // invalid mode
    assert_eq!(
        s.upload("a.txt", "bogus", b"x".to_vec()).await.status(),
        400
    );

    // a folder with that name can't be overwritten by a file
    std::fs::create_dir(s.root.join("dir")).expect("mkdir");
    assert_eq!(
        s.upload("dir", "overwrite", b"x".to_vec()).await.status(),
        409
    );

    // exists endpoint
    let r = s
        .post_json(
            "/api/exists",
            json!({"paths": ["a.txt", "nope.txt", "dir", "../x"]}),
        )
        .await;
    let v: Value = r.json().await.expect("json");
    assert_eq!(v["exists"], json!([true, false, true, false]));
    assert_eq!(v["kinds"], json!(["file", null, "dir", null]));
}

#[tokio::test]
async fn conflict_against_folder() {
    let s = start().await;
    std::fs::create_dir(s.root.join("dirx")).expect("mkdir");
    std::fs::write(s.root.join("dirx/inner.txt"), b"inner").expect("write");

    // ask -> 409 naming the folder
    let r = s.upload("dirx", "ask", b"a".to_vec()).await;
    assert_eq!(r.status(), 409);
    let v: Value = r.json().await.expect("json");
    assert!(v["error"].as_str().expect("msg").contains("folder"));

    // overwrite -> 409, a file can't replace a folder
    let r = s.upload("dirx", "overwrite", b"b".to_vec()).await;
    assert_eq!(r.status(), 409);
    let v: Value = r.json().await.expect("json");
    assert_eq!(v["error"], "Cannot replace a folder with a file");

    // skip -> still refused, nothing stored
    assert_eq!(s.upload("dirx", "skip", b"c".to_vec()).await.status(), 409);

    // rename ("Keep both") -> saved next to the folder as "dirx (1)", then "dirx (2)"
    let r = s.upload("dirx", "rename", b"d".to_vec()).await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.expect("json");
    assert_eq!(v["name"], "dirx (1)");
    assert_eq!(v["path"], "dirx (1)");
    assert_eq!(v["skipped"], false);
    let v: Value = s
        .upload("dirx", "rename", b"e".to_vec())
        .await
        .json()
        .await
        .expect("json");
    assert_eq!(v["name"], "dirx (2)");

    assert!(s.root.join("dirx").is_dir());
    assert_eq!(
        std::fs::read(s.root.join("dirx/inner.txt")).expect("r"),
        b"inner"
    );
    assert_eq!(std::fs::read(s.root.join("dirx (1)")).expect("r"), b"d");
    assert_eq!(std::fs::read(s.root.join("dirx (2)")).expect("r"), b"e");
    // Refused uploads left no partial files behind.
    assert_eq!(
        s.all_files(),
        vec![
            "dirx (1)".to_string(),
            "dirx (2)".to_string(),
            "dirx/inner.txt".to_string()
        ]
    );
}

#[tokio::test]
async fn aborted_upload_leaves_no_partial_file() {
    let s = start().await;
    let mut sock = tokio::net::TcpStream::connect(s.addr)
        .await
        .expect("connect");
    let head = format!(
        "PUT /api/upload?path={} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-LanShare: 1\r\nContent-Length: 50000000\r\n\r\n",
        enc("sub/aborted.bin")
    );
    sock.write_all(head.as_bytes()).await.expect("head");
    sock.write_all(&random_bytes(2 * 1024 * 1024, 3))
        .await
        .expect("body");
    sock.flush().await.expect("flush");

    // Wait until the partial file is visible on disk (proves the test is meaningful).
    let mut saw_partial = false;
    for _ in 0..100 {
        if s.all_files()
            .iter()
            .any(|f| f.ends_with(".lanshare-partial"))
        {
            saw_partial = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(saw_partial, "partial file never appeared");
    // Hidden from listings.
    assert_eq!(s.list("sub").await["entries"], json!([]));

    drop(sock); // client vanishes mid-upload

    let mut clean = false;
    for _ in 0..250 {
        if s.all_files().is_empty() {
            clean = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(clean, "leftover files: {:?}", s.all_files());
}

#[tokio::test]
async fn max_upload_enforced() {
    let s = start_with(Opts {
        max_upload: Some(1000),
        ..Default::default()
    })
    .await;
    let r = s.upload("big.bin", "ask", vec![0u8; 2000]).await;
    assert_eq!(r.status(), 413);
    assert_eq!(
        s.upload("ok.bin", "ask", vec![0u8; 1000]).await.status(),
        200
    );
    assert_eq!(s.all_files(), vec!["ok.bin".to_string()]);
}

/// A body that breaks off mid-stream (here: bad chunk framing) is an error
/// the client still hears about, and the partial must already be gone then.
#[tokio::test]
async fn broken_chunked_body_is_400_and_leaves_no_partial() {
    use tokio::io::AsyncReadExt;

    let s = start().await;
    let mut sock = tokio::net::TcpStream::connect(s.addr)
        .await
        .expect("connect");
    let head = format!(
        "PUT /api/upload?path={} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-LanShare: 1\r\n\
         Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
        enc("broken.bin")
    );
    sock.write_all(head.as_bytes()).await.expect("head");
    sock.write_all(b"64\r\n").await.expect("size");
    sock.write_all(&[b'x'; 100]).await.expect("data");
    sock.write_all(b"\r\n").await.expect("end of chunk");
    let mut saw_partial = false;
    for _ in 0..250 {
        if s.all_files()
            .iter()
            .any(|f| f.ends_with(".lanshare-partial"))
        {
            saw_partial = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(saw_partial, "partial file never appeared");

    // `zz` is not a chunk size, so the body stream fails.
    sock.write_all(b"zz\r\n").await.expect("bad framing");
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut tmp))
            .await
            .expect("response timed out")
            .expect("read");
        assert!(n > 0, "connection closed without a response");
        buf.extend_from_slice(&tmp[..n]);
    }
    let text = String::from_utf8_lossy(&buf);
    assert!(text.starts_with("HTTP/1.1 400 "), "got: {text}");
    // The partial must be gone before the response is sent, so look at once.
    assert_eq!(
        s.all_files(),
        Vec::<String>::new(),
        "partial file left behind"
    );
}

/// A chunked upload has no `Content-Length`, so the limit can only be enforced
/// while the body streams in.
#[tokio::test]
async fn chunked_upload_over_limit_is_413_and_leaves_no_partial() {
    use tokio::io::AsyncReadExt;

    let s = start_with(Opts {
        max_upload: Some(1000),
        ..Default::default()
    })
    .await;
    let mut sock = tokio::net::TcpStream::connect(s.addr)
        .await
        .expect("connect");
    let head = format!(
        "PUT /api/upload?path={} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-LanShare: 1\r\n\
         Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
        enc("sub/chunked.bin")
    );
    let chunk = |n: usize| {
        let mut c = format!("{n:x}\r\n").into_bytes();
        c.extend(std::iter::repeat_n(b'x', n));
        c.extend_from_slice(b"\r\n");
        c
    };
    sock.write_all(head.as_bytes()).await.expect("head");
    // Within the limit so far: the server must be holding a partial file.
    sock.write_all(&chunk(600)).await.expect("chunk 1");
    let mut saw_partial = false;
    for _ in 0..250 {
        if s.all_files()
            .iter()
            .any(|f| f.ends_with(".lanshare-partial"))
        {
            saw_partial = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(saw_partial, "partial file never appeared");

    // The second chunk takes the total to 1200 bytes. The body is never
    // finished, so the 413 can only come from the running byte count.
    sock.write_all(&chunk(600)).await.expect("chunk 2");
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut tmp))
            .await
            .expect("response timed out")
            .expect("read");
        assert!(n > 0, "connection closed without a response");
        buf.extend_from_slice(&tmp[..n]);
    }
    let text = String::from_utf8_lossy(&buf);
    assert!(text.starts_with("HTTP/1.1 413 "), "got: {text}");
    // The partial must be gone before the response is sent, so look at once.
    assert_eq!(
        s.all_files(),
        Vec::<String>::new(),
        "partial file left behind"
    );
}

/// Every file and folder under the share root (folders end in `/`), sorted.
fn tree(s: &common::TestServer) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![(s.root.clone(), String::new())];
    while let Some((d, rel)) = stack.pop() {
        for e in std::fs::read_dir(&d).expect("read_dir").flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if e.path().is_dir() {
                out.push(format!("{rel}{name}/"));
                stack.push((e.path(), format!("{rel}{name}/")));
            } else {
                out.push(format!("{rel}{name}"));
            }
        }
    }
    out.sort();
    out
}

/// Everything published so far, in order.
fn drain_events(
    rx: &mut tokio::sync::broadcast::Receiver<lanshare::state::FsEvent>,
) -> Vec<lanshare::state::FsEvent> {
    let mut out = Vec::new();
    while let Ok(e) = rx.try_recv() {
        out.push(e);
    }
    out
}

fn changed(dir: &str) -> lanshare::state::FsEvent {
    lanshare::state::FsEvent::Changed(dir.to_string())
}

/// Read from `sock` until the response headers are complete; the text so far.
async fn read_head(sock: &mut tokio::net::TcpStream) -> String {
    use tokio::io::AsyncReadExt;
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut tmp))
            .await
            .expect("response timed out")
            .expect("read");
        assert!(n > 0, "connection closed without a response");
        buf.extend_from_slice(&tmp[..n]);
    }
    String::from_utf8_lossy(&buf).to_string()
}

/// Open a chunked `PUT /api/upload` of `path` and send its headers.
async fn start_chunked_upload(s: &common::TestServer, path: &str) -> tokio::net::TcpStream {
    let mut sock = tokio::net::TcpStream::connect(s.addr)
        .await
        .expect("connect");
    let head = format!(
        "PUT /api/upload?path={} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-LanShare: 1\r\n\
         Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
        enc(path)
    );
    sock.write_all(head.as_bytes()).await.expect("head");
    sock
}

/// One chunk of `n` bytes in chunked encoding.
fn http_chunk(n: usize) -> Vec<u8> {
    let mut c = format!("{n:x}\r\n").into_bytes();
    c.extend(std::iter::repeat_n(b'x', n));
    c.extend_from_slice(b"\r\n");
    c
}

/// Wait until some `.lanshare-partial` exists, i.e. the server is mid-body.
async fn wait_for_partial(s: &common::TestServer) {
    for _ in 0..250 {
        if s.all_files()
            .iter()
            .any(|f| f.ends_with(".lanshare-partial"))
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("partial file never appeared");
}

/// A body over `--max-upload` is refused after the server created `new/` and
/// `new/deep/`: both go again, and viewers are told as they go.
#[tokio::test]
async fn upload_over_limit_removes_folders_it_created() {
    let s = start_with(Opts {
        max_upload: Some(1000),
        ..Default::default()
    })
    .await;
    let mut rx = s.state.events.subscribe();
    let mut sock = start_chunked_upload(&s, "new/deep/f.bin").await;
    sock.write_all(&http_chunk(600)).await.expect("chunk 1");
    wait_for_partial(&s).await;
    sock.write_all(&http_chunk(600)).await.expect("chunk 2");
    let head = read_head(&mut sock).await;
    assert!(head.starts_with("HTTP/1.1 413 "), "got: {head}");
    // Gone before the response was sent, so look at once.
    assert_eq!(tree(&s), Vec::<String>::new());
    // Announced when created (`new/`, then `new/deep/`), then, deepest first,
    // when removed (`new/deep/` is listed in `new/`, `new/` in the root).
    assert_eq!(
        drain_events(&mut rx),
        vec![changed(""), changed("new"), changed("new"), changed("")]
    );
}

/// Content-Length says 100 bytes, 10 arrive, then the client stops sending.
#[tokio::test]
async fn cut_off_upload_removes_folders_it_created() {
    let s = start().await;
    let mut sock = tokio::net::TcpStream::connect(s.addr)
        .await
        .expect("connect");
    let head = format!(
        "PUT /api/upload?path={} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-LanShare: 1\r\n\
         Content-Length: 100\r\nConnection: close\r\n\r\n",
        enc("new/deep/f.bin")
    );
    sock.write_all(head.as_bytes()).await.expect("head");
    sock.write_all(&[b'x'; 10]).await.expect("body");
    wait_for_partial(&s).await;
    sock.shutdown().await.expect("half-close");
    let head = read_head(&mut sock).await;
    assert!(head.starts_with("HTTP/1.1 400 "), "got: {head}");
    assert_eq!(tree(&s), Vec::<String>::new());
}

/// A Content-Length no disk has room for is refused with 507, after the
/// folders were created.
#[tokio::test]
async fn upload_without_space_removes_folders_it_created() {
    let s = start().await;
    let mut rx = s.state.events.subscribe();
    let (code, text) = s
        .raw(&format!(
            "PUT /api/upload?path={} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-LanShare: 1\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n",
            enc("new/deep/f.bin"),
            1u64 << 60
        ))
        .await;
    assert_eq!(code, 507, "got: {text}");
    assert_eq!(tree(&s), Vec::<String>::new());
    assert_eq!(
        drain_events(&mut rx),
        vec![changed(""), changed("new"), changed("new"), changed("")]
    );
}

/// `new/` existed before the request, so it stays when the upload is refused;
/// only `new/deep/`, which the request made, goes.
#[tokio::test]
async fn rejected_upload_keeps_folders_that_existed() {
    let s = start_with(Opts {
        max_upload: Some(1000),
        ..Default::default()
    })
    .await;
    std::fs::create_dir(s.path("new")).expect("mkdir");
    let mut rx = s.state.events.subscribe();
    let mut sock = start_chunked_upload(&s, "new/deep/f.bin").await;
    sock.write_all(&http_chunk(1200)).await.expect("chunk");
    let head = read_head(&mut sock).await;
    assert!(head.starts_with("HTTP/1.1 413 "), "got: {head}");
    assert_eq!(tree(&s), vec!["new/".to_string()]);
    // `new/deep/` was announced and withdrawn; `new/` never was.
    assert_eq!(drain_events(&mut rx), vec![changed("new"), changed("new")]);
}

/// A name no filesystem takes: the request is refused with 400 only after
/// `resolve_new` has created the folders above it.
fn too_long_name() -> String {
    "n".repeat(300)
}

/// The share looks as it did before the request, to the disk, to `/api/list`
/// and to viewers (nothing was announced, so nothing needs withdrawing).
async fn assert_share_unchanged(
    s: &common::TestServer,
    rx: &mut tokio::sync::broadcast::Receiver<lanshare::state::FsEvent>,
    expected_tree: Vec<String>,
) {
    assert_eq!(tree(s), expected_tree);
    let names: Vec<String> = s.list("").await["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|e| e["name"].as_str().expect("name").to_string())
        .collect();
    let expected_top: Vec<String> = expected_tree
        .iter()
        .filter(|p| p.trim_end_matches('/').split('/').count() == 1)
        .map(|p| p.trim_end_matches('/').to_string())
        .collect();
    assert_eq!(names, expected_top);
    assert_eq!(drain_events(rx), Vec::new());
}

/// The leaf name is refused after `up/` and `up/deep/` were created: both go
/// again before the response is sent.
#[tokio::test]
async fn rejected_upload_removes_folders_it_created() {
    let s = start().await;
    let mut rx = s.state.events.subscribe();
    let r = s
        .upload(&format!("up/deep/{}", too_long_name()), "ask", Vec::new())
        .await;
    assert_eq!(r.status(), 400);
    assert_share_unchanged(&s, &mut rx, Vec::new()).await;
}

/// `up/` existed before the request, so it stays; only `up/deep/` goes.
#[tokio::test]
async fn rejected_upload_keeps_folders_that_existed_before_lookup_failed() {
    let s = start().await;
    std::fs::create_dir(s.path("up")).expect("mkdir");
    let mut rx = s.state.events.subscribe();
    let r = s
        .upload(&format!("up/deep/{}", too_long_name()), "ask", Vec::new())
        .await;
    assert_eq!(r.status(), 400);
    assert_share_unchanged(&s, &mut rx, vec!["up/".to_string()]).await;
}

#[tokio::test]
async fn rejected_mkdir_removes_folders_it_created() {
    let s = start().await;
    let mut rx = s.state.events.subscribe();
    let r = s
        .post_json(
            "/api/mkdir",
            json!({"path": format!("mk/deep/{}", too_long_name())}),
        )
        .await;
    assert_eq!(r.status(), 400);
    assert_share_unchanged(&s, &mut rx, Vec::new()).await;
}

#[tokio::test]
async fn rejected_mkdir_keeps_folders_that_existed() {
    let s = start().await;
    std::fs::create_dir(s.path("mk")).expect("mkdir");
    let mut rx = s.state.events.subscribe();
    let r = s
        .post_json(
            "/api/mkdir",
            json!({"path": format!("mk/deep/{}", too_long_name())}),
        )
        .await;
    assert_eq!(r.status(), 400);
    assert_share_unchanged(&s, &mut rx, vec!["mk/".to_string()]).await;
}

/// A path of `len` bytes made of one-character folders, ending in a
/// two-or-more-character name (`len` must be at least 4).
fn deep_path(len: usize) -> String {
    let folders = (len - 2) / 2;
    let leaf = len - folders * 2;
    format!("{}{}", "a/".repeat(folders), "b".repeat(leaf))
}

/// Folders made with names near the filesystem limit: 15 x 255 bytes and a
/// leaf, 4090 bytes in all. Few components, so any OS path limit on the test
/// side can't mask what the server does.
fn long_path_under_the_bound() -> String {
    let name = "n".repeat(255);
    format!("{}/{}", vec![name.as_str(); 15].join("/"), "l".repeat(250))
}

#[tokio::test]
async fn mkdir_with_a_path_over_the_bound_is_400_and_creates_nothing() {
    let s = start().await;
    let mut rx = s.state.events.subscribe();
    let path = deep_path(4097);
    assert_eq!(path.len(), 4097);
    let r = s.post_json("/api/mkdir", json!({ "path": path })).await;
    assert_eq!(r.status(), 400);
    let v: Value = r.json().await.expect("json");
    assert!(v["error"].as_str().expect("error").contains("4096"), "{v}");
    assert_share_unchanged(&s, &mut rx, Vec::new()).await;
}

#[tokio::test]
async fn upload_with_a_path_over_the_bound_is_400_and_creates_nothing() {
    let s = start().await;
    let mut rx = s.state.events.subscribe();
    let r = s.upload(&deep_path(4097), "ask", b"x".to_vec()).await;
    assert_eq!(r.status(), 400);
    assert_share_unchanged(&s, &mut rx, Vec::new()).await;
}

#[tokio::test]
async fn move_to_a_path_over_the_bound_is_400_and_the_source_stays() {
    let s = start().await;
    std::fs::write(s.path("f.txt"), b"f").expect("w");
    let r = s
        .post_json(
            "/api/rename",
            json!({ "from": "f.txt", "to": deep_path(4097) }),
        )
        .await;
    assert_eq!(r.status(), 400);
    assert_eq!(tree(&s), ["f.txt"]);
}

#[tokio::test]
async fn paths_just_under_the_bound_still_work() {
    let s = start().await;
    let path = long_path_under_the_bound();
    assert!(path.len() <= 4096 && path.len() > 4000, "{}", path.len());
    let r = s.post_json("/api/mkdir", json!({ "path": path })).await;
    assert_eq!(r.status(), 200);
    let r = s
        .upload(&format!("{path}/f.bin"), "ask", b"hello".to_vec())
        .await;
    assert_eq!(r.status(), 200, "{}", r.text().await.expect("body"));
    // Reads are not bounded: this path is listed and downloaded.
    assert_eq!(s.list(&path).await["entries"][0]["name"], "f.bin");
    assert_eq!(
        s.download(&format!("{path}/f.bin"))
            .await
            .bytes()
            .await
            .expect("body"),
        "hello"
    );
}

/// A trash entry whose recorded path is over the bound (a hand-edited
/// `meta.json`; the server never writes one) is refused with a clear error
/// and stays in the trash, with nothing made on the way.
#[tokio::test]
async fn restore_over_the_bound_fails_and_the_item_stays_in_the_trash() {
    let s = start().await;
    std::fs::write(s.path("f.txt"), b"f").expect("w");
    let id = s.trash("f.txt").await;
    let meta = s.path(&format!(".lanshare-trash/{id}/meta.json"));
    std::fs::write(
        &meta,
        json!({ "path": deep_path(4097), "name": "bbb", "isDir": false, "deletedAt": 1_700_000_000 })
            .to_string(),
    )
    .expect("meta");

    let r = s.restore(&id).await;
    assert_eq!(r.status(), 400);
    let v: Value = r.json().await.expect("json");
    assert!(v["error"].as_str().expect("error").contains("4096"), "{v}");
    assert!(!s.path("a").exists(), "no folder was made");
    assert!(s.path(&format!(".lanshare-trash/{id}/item")).exists());
    assert_eq!(s.trash_entries().await.len(), 1);
}

/// A second upload stored a file in `new/deep/` while the first was still
/// receiving: its folders stay, only the first one's partial goes.
#[tokio::test]
async fn rejected_upload_keeps_folders_another_upload_used() {
    let s = start_with(Opts {
        max_upload: Some(1000),
        ..Default::default()
    })
    .await;
    let mut sock = start_chunked_upload(&s, "new/deep/a.bin").await;
    sock.write_all(&http_chunk(600)).await.expect("chunk 1");
    wait_for_partial(&s).await;
    let r = s.upload("new/deep/b.bin", "ask", b"b".to_vec()).await;
    assert_eq!(r.status(), 200);
    sock.write_all(&http_chunk(600)).await.expect("chunk 2");
    let head = read_head(&mut sock).await;
    assert!(head.starts_with("HTTP/1.1 413 "), "got: {head}");
    assert_eq!(
        tree(&s),
        vec![
            "new/".to_string(),
            "new/deep/".to_string(),
            "new/deep/b.bin".to_string()
        ]
    );
    assert_eq!(s.all_files(), vec!["new/deep/b.bin".to_string()]);
}

#[tokio::test]
async fn zip_folder_nested_unicode() {
    let s = start().await;
    let base = s.root.join("photos");
    std::fs::create_dir_all(base.join("2026").join("日本語")).expect("mkdir");
    std::fs::create_dir_all(base.join("empty")).expect("mkdir");
    let big = random_bytes(3 * 1024 * 1024 + 7, 4);
    std::fs::write(base.join("2026").join("日本語").join(JAPANESE), &big).expect("w");
    std::fs::write(base.join(WEIRD), b"weird").expect("w");
    std::fs::write(s.root.join("top.txt"), b"top").expect("w");

    let r = s
        .client
        .get(s.url("/api/zip?path=photos"))
        .send()
        .await
        .expect("zip");
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "application/zip");
    let cd = r.headers()["content-disposition"]
        .to_str()
        .expect("cd")
        .to_string();
    assert!(cd.contains("filename=\"photos.zip\""), "{cd}");
    let declared: u64 = r.headers()["content-length"]
        .to_str()
        .expect("cl")
        .parse()
        .expect("n");
    let body = r.bytes().await.expect("body");
    assert_eq!(body.len() as u64, declared);

    let mut z = zip::ZipArchive::new(std::io::Cursor::new(body.to_vec())).expect("valid zip");
    let mut names: Vec<String> = (0..z.len())
        .map(|i| z.by_index(i).expect("e").name().expect("n").to_string())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "photos/".to_string(),
            "photos/2026/".into(),
            "photos/2026/日本語/".into(),
            format!("photos/2026/日本語/{JAPANESE}"),
            "photos/empty/".into(),
            format!("photos/{WEIRD}"),
        ]
    );
    let mut got = Vec::new();
    z.by_name(&format!("photos/2026/日本語/{JAPANESE}"))
        .expect("entry")
        .read_to_end(&mut got)
        .expect("read");
    assert_eq!(sha(&got), sha(&big));

    // Multi-selection: timestamped name, both items at the top level.
    let r = s
        .client
        .get(s.url("/api/zip?path=photos&path=top.txt"))
        .send()
        .await
        .expect("zip");
    let cd = r.headers()["content-disposition"]
        .to_str()
        .expect("cd")
        .to_string();
    assert!(cd.contains("filename=\"lanshare-"), "{cd}");
    let body = r.bytes().await.expect("body");
    let z = zip::ZipArchive::new(std::io::Cursor::new(body.to_vec())).expect("valid zip");
    assert!(z.file_names().any(|n| n.is_ok_and(|n| n == "top.txt")));

    // Whole share root.
    let r = s
        .client
        .get(s.url("/api/zip?path="))
        .send()
        .await
        .expect("zip");
    let cd = r.headers()["content-disposition"]
        .to_str()
        .expect("cd")
        .to_string();
    assert!(cd.contains("filename=\"lanshare.zip\""), "{cd}");
    let body = r.bytes().await.expect("body");
    let z = zip::ZipArchive::new(std::io::Cursor::new(body.to_vec())).expect("valid zip");
    // Everything sits under one top-level folder, so extracting doesn't scatter files.
    let names: Vec<String> = z
        .file_names()
        .map(|n| n.expect("utf-8 name").into_owned())
        .collect();
    assert!(names.iter().any(|n| n == "lanshare/"), "{names:?}");
    assert!(names.iter().any(|n| n == "lanshare/top.txt"), "{names:?}");
    assert!(names.iter().any(|n| n == "lanshare/photos/"), "{names:?}");
    assert!(
        names.iter().all(|n| n.starts_with("lanshare/")),
        "{names:?}"
    );

    // Traversal is rejected.
    let r = s
        .client
        .get(s.url("/api/zip?path=.."))
        .send()
        .await
        .expect("zip");
    assert_eq!(r.status(), 400);
}

/// Size of the file in the zip-source-change tests: far more than the zip
/// channel (8 MiB) and the socket buffers can hold, so with the body unread
/// the writer is still partway through the file when the test changes it.
const ZIP_SOURCE_LEN: usize = 32 * 1024 * 1024;

/// Start `GET /api/zip?path=big.bin` and return once the response head is in,
/// before any of the body has been read.
async fn start_zip_of_big_file(s: &common::TestServer, data: &[u8]) -> reqwest::Response {
    std::fs::write(s.path("big.bin"), data).expect("write");
    let r = s
        .client
        .get(s.url("/api/zip?path=big.bin"))
        .send()
        .await
        .expect("zip");
    assert_eq!(r.status(), 200);
    r
}

/// Read a body to its end or its first error.
async fn read_body(mut r: reqwest::Response) -> (Vec<u8>, Option<reqwest::Error>) {
    let mut got = Vec::new();
    loop {
        match r.chunk().await {
            Ok(Some(c)) => got.extend_from_slice(&c),
            Ok(None) => return (got, None),
            Err(e) => return (got, Some(e)),
        }
    }
}

#[tokio::test]
async fn zip_of_a_file_that_shrinks_fails_instead_of_corrupting() {
    let s = start().await;
    let r = start_zip_of_big_file(&s, &random_bytes(ZIP_SOURCE_LEN, 7)).await;
    let advertised: usize = r.headers()["content-length"]
        .to_str()
        .expect("cl")
        .parse()
        .expect("number");

    // The writer has read only part of the file. Cut it short.
    std::fs::OpenOptions::new()
        .write(true)
        .open(s.path("big.bin"))
        .expect("open")
        .set_len(1024 * 1024)
        .expect("truncate");

    let (got, err) = read_body(r).await;
    // The transfer must visibly fail: an error, or at least a body shorter
    // than advertised. And what arrived must not pass for an archive.
    assert!(
        err.is_some() || got.len() < advertised,
        "got {} of {advertised} bytes with no error",
        got.len()
    );
    assert!(
        got.len() < advertised,
        "a full-length body from a short file"
    );
    assert!(
        zip::ZipArchive::new(std::io::Cursor::new(got)).is_err(),
        "a truncated transfer opened as a valid zip"
    );
}

#[tokio::test]
async fn zip_of_a_file_that_grows_keeps_its_original_size() {
    let s = start().await;
    let original = random_bytes(ZIP_SOURCE_LEN, 8);
    let r = start_zip_of_big_file(&s, &original).await;
    let advertised: usize = r.headers()["content-length"]
        .to_str()
        .expect("cl")
        .parse()
        .expect("number");

    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(s.path("big.bin"))
        .expect("open");
    std::io::Write::write_all(&mut f, &random_bytes(1024 * 1024, 9)).expect("append");
    drop(f);

    let (got, err) = read_body(r).await;
    assert!(err.is_none(), "{err:?}");
    assert_eq!(got.len(), advertised, "Content-Length still holds");
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(got)).expect("valid zip");
    let mut entry = z.by_name("big.bin").expect("entry");
    assert_eq!(entry.size(), ZIP_SOURCE_LEN as u64);
    let mut data = Vec::new();
    // Reading to the end also checks the stored CRC-32.
    entry.read_to_end(&mut data).expect("read");
    assert!(data == original, "entry is not the original contents");
}

#[tokio::test]
async fn mutating_requests_need_custom_header() {
    let s = start().await;
    let r = s
        .client
        .put(s.url("/api/upload?path=x.txt"))
        .body("x")
        .send()
        .await
        .expect("put");
    assert_eq!(r.status(), 403);
    let r = s
        .client
        .post(s.url("/api/mkdir"))
        .header("content-type", "application/json")
        .body(r#"{"path":"d"}"#)
        .send()
        .await
        .expect("post");
    assert_eq!(r.status(), 403);
    std::fs::write(s.root.join("keep.txt"), b"k").expect("w");
    let r = s
        .client
        .delete(s.url("/api/item?path=keep.txt"))
        .send()
        .await
        .expect("delete");
    assert_eq!(r.status(), 403);
    // Wrong value is also rejected.
    let r = s
        .client
        .delete(s.url("/api/item?path=keep.txt"))
        .header("X-LanShare", "yes")
        .send()
        .await
        .expect("delete");
    assert_eq!(r.status(), 403);
    // Cross-origin Origin header is rejected even with the header.
    let r = s
        .client
        .delete(s.url("/api/item?path=keep.txt"))
        .header("X-LanShare", "1")
        .header("Origin", "http://evil.example")
        .send()
        .await
        .expect("delete");
    assert_eq!(r.status(), 403);
    assert_eq!(s.all_files(), vec!["keep.txt".to_string()]);
    // No CORS headers, and preflights aren't answered.
    let r = s
        .client
        .request(reqwest::Method::OPTIONS, s.url("/api/upload?path=x"))
        .header("Origin", "http://evil.example")
        .header("Access-Control-Request-Method", "PUT")
        .send()
        .await
        .expect("options");
    assert_eq!(r.status(), 405);
    let cors: Vec<_> = r
        .headers()
        .keys()
        .filter(|k| k.as_str().starts_with("access-control-allow-"))
        .collect();
    assert!(cors.is_empty(), "CORS headers on a preflight: {cors:?}");
}

#[tokio::test]
async fn bad_host_header_rejected() {
    let s = start().await;
    let (code, _) = s
        .raw("GET /api/list?path= HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n")
        .await;
    assert_eq!(code, 403);
    let (code, _) = s
        .raw("GET / HTTP/1.1\r\nHost: attacker.com:8080\r\nConnection: close\r\n\r\n")
        .await;
    assert_eq!(code, 403);
    let (code, _) = s
        .raw("GET /api/list?path= HTTP/1.1\r\nHost: localhost:8080\r\nConnection: close\r\n\r\n")
        .await;
    assert_eq!(code, 200);
    let (code, _) = s
        .raw("GET /api/list?path= HTTP/1.1\r\nHost: 192.168.1.20:8080\r\nConnection: close\r\n\r\n")
        .await;
    assert_eq!(code, 200);
}

/// Status of `GET /api/list` sent with exactly this `Host` header line value.
async fn list_status_with_host(s: &common::TestServer, host: &str) -> u16 {
    s.raw(&format!(
        "GET /api/list?path= HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    ))
    .await
    .0
}

#[tokio::test]
async fn host_header_accepts_own_names_and_ipv6_literal() {
    let s = start().await;
    let name = lanshare::hostname();
    if name.is_empty() {
        eprintln!("no hostname on this machine; skipping the own-name cases");
    } else {
        let base = name.strip_suffix(".local").unwrap_or(&name);
        let port = s.addr.port();
        for host in [
            name.clone(),
            format!("{name}:{port}"),
            base.to_string(),
            format!("{base}.local"),
            format!("{base}.local:{port}"),
            format!("{}.LOCAL:{port}", base.to_ascii_uppercase()),
        ] {
            assert_eq!(list_status_with_host(&s, &host).await, 200, "{host}");
        }
    }
    let port = s.addr.port();
    for host in ["[::1]".to_string(), format!("[::1]:{port}")] {
        assert_eq!(list_status_with_host(&s, &host).await, 200, "{host}");
    }
}

#[tokio::test]
async fn host_header_accepts_allow_host_values() {
    let s = start_with(Opts {
        allow_hosts: vec!["nas.lan".into(), "Box.Example:9000".into()],
        ..Default::default()
    })
    .await;
    let port = s.addr.port();
    for host in [
        "nas.lan".to_string(),
        format!("nas.lan:{port}"),
        "NAS.LAN".to_string(),
        format!("Nas.Lan:{port}"),
        // The configured port is ignored, as is a trailing dot.
        "box.example".to_string(),
        format!("BOX.EXAMPLE:{port}"),
        "nas.lan.".to_string(),
    ] {
        assert_eq!(list_status_with_host(&s, &host).await, 200, "{host}");
    }
    // Without `--allow-host` the same names are refused.
    let plain = start().await;
    assert_eq!(list_status_with_host(&plain, "nas.lan").await, 403);
    // Only the exact name is allowed, not look-alikes.
    for host in ["nas.lan.evil.com", "evilnas.lan", "xnas.lan:80"] {
        assert_eq!(list_status_with_host(&s, host).await, 403, "{host}");
    }
}

#[tokio::test]
async fn host_header_rejects_lookalikes_and_empty() {
    let s = start().await;
    let mut bad = vec![
        "localhost.evil.com".to_string(),
        "localhost.evil.com:8080".to_string(),
        "127.0.0.1.nip.io".to_string(),
        "127.0.0.1.nip.io:8080".to_string(),
    ];
    let name = lanshare::hostname();
    if !name.is_empty() {
        bad.push(format!("{name}.evil.com"));
        bad.push(format!("{name}.local.evil.com"));
    }
    for host in &bad {
        assert_eq!(list_status_with_host(&s, host).await, 403, "{host}");
    }
    // An empty Host header, and no Host header at all.
    assert_eq!(list_status_with_host(&s, "").await, 403, "empty Host");
    let (code, _) = s
        .raw("GET /api/list?path= HTTP/1.1\r\nConnection: close\r\n\r\n")
        .await;
    assert_eq!(code, 403, "no Host header");
}

/// Asserts a response is a JSON `{ "error": "<text>" }` with `status`, and that
/// the text leaks no absolute server path.
async fn assert_json_error(s: &common::TestServer, r: reqwest::Response, status: u16, what: &str) {
    let code = r.status().as_u16();
    let ct = r
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let text = r.text().await.expect("body");
    assert_json_error_parts(s, (code, &ct, &text), status, what);
}

/// The checks of [`assert_json_error`] on an already-read response
/// `(status, content-type, body)`.
fn assert_json_error_parts(
    s: &common::TestServer,
    (code, ct, text): (u16, &str, &str),
    status: u16,
    what: &str,
) {
    assert_eq!(code, status, "{what}: status");
    assert!(
        ct.starts_with("application/json"),
        "{what}: content-type {ct:?}"
    );
    let v: Value = serde_json::from_str(text).unwrap_or_else(|e| panic!("{what}: {e}: {text:?}"));
    let msg = v["error"].as_str().unwrap_or("");
    assert!(!msg.is_empty(), "{what}: empty error in {text:?}");
    for p in [&s.root, &s.outside] {
        assert!(
            !text.contains(&*p.to_string_lossy()),
            "{what}: leaked path in {text:?}"
        );
    }
}

/// POST `body` to `path` over raw TCP, send ALL of it, then read the response.
/// Returns `(status, content-type, body)`.
///
/// For a body the server refuses before reading it (the 2 MB JSON limit). A
/// server that just closes the socket with that body unread resets the
/// connection: our writes fail, and on Windows the reset also throws away the
/// unread response (reqwest then reports `ConnectionAborted`). The server must
/// keep reading until we are done ("lingering close"), so both steps succeed.
async fn post_rejected_early(
    s: &common::TestServer,
    path: &str,
    body: Vec<u8>,
) -> (u16, String, String) {
    use tokio::io::AsyncReadExt;
    let mut c = tokio::net::TcpStream::connect(s.addr)
        .await
        .expect("connect");
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-LanShare: 1\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    c.write_all(head.as_bytes()).await.expect("send head");
    c.write_all(&body)
        .await
        .expect("send body: the server reset the connection before reading it all");
    let mut buf = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), c.read_to_end(&mut buf))
        .await
        .expect("response timed out")
        .expect("read response: the connection was reset");
    let text = String::from_utf8_lossy(&buf).to_string();
    let (head, body) = text
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("no complete response from the server: {text:?}"));
    let code = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or_else(|| panic!("bad status line in {head:?}"));
    let ct = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-type").then(|| v.trim())
        })
        .unwrap_or("")
        .to_string();
    (code, ct, body.to_string())
}

#[tokio::test]
async fn error_responses_are_json() {
    let s = start().await;
    let post = |path: &str, body: String| {
        s.client
            .post(s.url(path))
            .header("X-LanShare", "1")
            .header("content-type", "application/json")
            .body(body)
            .send()
    };
    // Malformed JSON -> 400, missing field -> 422.
    let r = post("/api/mkdir", "{bad".into()).await.expect("post");
    assert_json_error(&s, r, 400, "malformed JSON").await;
    let r = post("/api/mkdir", "{}".into()).await.expect("post");
    assert_json_error(&s, r, 422, "missing field").await;
    // Wrong content type -> 415.
    let r = s
        .client
        .post(s.url("/api/mkdir"))
        .header("X-LanShare", "1")
        .header("content-type", "text/plain")
        .body(r#"{"path":"d"}"#)
        .send()
        .await
        .expect("post");
    assert_json_error(&s, r, 415, "wrong content type").await;
    // Over axum's 2 MB JSON limit -> 413.
    // Raw TCP, sending the whole body: the server answers before reading it
    // (see `post_rejected_early`).
    let big = json!({ "paths": vec!["a/b/c/d/e/f/g/h.txt"; 150_000] }).to_string();
    assert!(big.len() > 2 * 1024 * 1024);
    let (code, ct, text) = post_rejected_early(&s, "/api/exists", big.into_bytes()).await;
    assert_json_error_parts(&s, (code, &ct, &text), 413, "oversized body");
    // Wrong method: GET on a POST route, PATCH on a GET route.
    let r = s.client.get(s.url("/api/mkdir")).send().await.expect("get");
    assert_json_error(&s, r, 405, "GET /api/mkdir").await;
    let r = s
        .client
        .patch(s.url("/api/list"))
        .header("X-LanShare", "1")
        .send()
        .await
        .expect("patch");
    assert_json_error(&s, r, 405, "PATCH /api/list").await;
    // The handlers still work.
    assert_eq!(
        s.post_json("/api/mkdir", json!({"path": "d"}))
            .await
            .status(),
        200
    );
}

fn assert_security_headers(h: &reqwest::header::HeaderMap, what: &str) {
    let get = |n: &str| h.get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
    assert_eq!(
        get("x-content-type-options").as_deref(),
        Some("nosniff"),
        "{what}"
    );
    assert_eq!(
        get("referrer-policy").as_deref(),
        Some("no-referrer"),
        "{what}"
    );
    assert_eq!(get("x-frame-options").as_deref(), Some("DENY"), "{what}");
    assert!(
        get("content-security-policy").is_some_and(|c| c.contains("default-src")),
        "{what}: CSP missing"
    );
}

#[tokio::test]
async fn guard_403s_carry_security_headers() {
    let s = start().await;
    // Missing X-LanShare.
    let r = s
        .client
        .post(s.url("/api/mkdir"))
        .header("content-type", "application/json")
        .body(r#"{"path":"d"}"#)
        .send()
        .await
        .expect("post");
    assert_eq!(r.status(), 403);
    assert_security_headers(r.headers(), "missing X-LanShare");
    // Cross-origin.
    let r = s
        .client
        .delete(s.url("/api/item?path=x"))
        .header("X-LanShare", "1")
        .header("Origin", "http://evil.example")
        .send()
        .await
        .expect("delete");
    assert_eq!(r.status(), 403);
    assert_security_headers(r.headers(), "bad Origin");
    // Bad Host.
    let (code, text) = s
        .raw("GET /api/list?path= HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n")
        .await;
    assert_eq!(code, 403);
    let lower = text.to_ascii_lowercase();
    for h in [
        "x-content-type-options: nosniff",
        "referrer-policy: no-referrer",
        "x-frame-options: deny",
        "content-security-policy:",
    ] {
        assert!(lower.contains(h), "bad Host: missing {h} in {text:?}");
    }
    // Read-only.
    let ro = start_with(Opts {
        read_only: true,
        ..Default::default()
    })
    .await;
    let r = ro.delete("f.txt").await;
    assert_eq!(r.status(), 403);
    assert_security_headers(r.headers(), "read-only");
}

#[tokio::test]
async fn traversal_rejected_everywhere() {
    let s = start().await;
    std::fs::write(s.outside.join("secret.txt"), b"secret").expect("w");
    let hostile = [
        "..",
        "../secret.txt",
        "a/../../secret.txt",
        "..\\secret.txt",
        "/etc/passwd",
        "\\\\server\\share",
        "C:\\Windows\\win.ini",
        "c:/x",
        "C:",
        "C:/Windows",
        "a//b",
        "a\0b",
        ".lanshare-trash",
        ".LanShare-Trash",
        ".lanshare-trash/x/item",
        "a/.lanshare-trash",
    ];
    for h in hostile {
        let e = enc(h);
        let r = s
            .client
            .get(s.url(&format!("/api/list?path={e}")))
            .send()
            .await
            .expect("r");
        assert_eq!(r.status(), 400, "list {h:?}");
        let r = s.download(h).await;
        assert_eq!(r.status(), 400, "download {h:?}");
        let r = s.upload(h, "overwrite", b"pwned".to_vec()).await;
        assert_eq!(r.status(), 400, "upload {h:?}");
        let r = s.delete(h).await;
        assert_eq!(r.status(), 400, "delete {h:?}");
        let r = s.post_json("/api/mkdir", json!({"path": h})).await;
        assert_eq!(r.status(), 400, "mkdir {h:?}");
        let r = s
            .post_json("/api/rename", json!({"from": h, "to": "x"}))
            .await;
        assert_eq!(r.status(), 400, "rename from {h:?}");
        let r = s
            .client
            .get(s.url(&format!("/api/zip?path={e}")))
            .send()
            .await
            .expect("r");
        assert_eq!(r.status(), 400, "zip {h:?}");
    }
    // Encoded dot-dot decodes once to ".." and is rejected...
    let r = s
        .client
        .get(s.url("/api/list?path=%2e%2e"))
        .send()
        .await
        .expect("r");
    assert_eq!(r.status(), 400);
    // ...while a double-encoded one is just a literal (in-root) name.
    let r = s.upload("%2e%2e", "ask", b"literal".to_vec()).await;
    assert_eq!(r.status(), 200);
    assert!(s.root.join("%2e%2e").is_file());

    std::fs::write(s.root.join("inside.txt"), b"i").expect("w");
    let r = s
        .post_json(
            "/api/rename",
            json!({"from": "inside.txt", "to": "../escaped.txt"}),
        )
        .await;
    assert_eq!(r.status(), 400);

    // Nothing outside the root was touched.
    let mut outside: Vec<String> = std::fs::read_dir(&s.outside)
        .expect("rd")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    outside.sort();
    assert_eq!(outside, vec!["secret.txt".to_string(), "share".to_string()]);
    assert_eq!(
        std::fs::read(s.outside.join("secret.txt")).expect("r"),
        b"secret"
    );
}

/// Names that merely start like a drive (`A: note.txt`) are ordinary on Unix:
/// whatever the listing shows must work for every operation, while real drive
/// specs stay rejected.
#[cfg(unix)]
#[tokio::test]
async fn drive_like_names_work_on_unix() {
    let s = start().await;
    std::fs::write(s.root.join("A: note.txt"), b"hi").expect("w");
    std::fs::create_dir(s.root.join("B: dir")).expect("mkdir");
    std::fs::write(s.root.join("B: dir").join("f.txt"), b"in dir").expect("w");

    let v = s.list("").await;
    let mut names: Vec<&str> = v["entries"]
        .as_array()
        .expect("arr")
        .iter()
        .map(|e| e["name"].as_str().expect("s"))
        .collect();
    names.sort();
    assert_eq!(names, vec!["A: note.txt", "B: dir"]);

    // Navigation into the folder, and download of both.
    let v = s.list("B: dir").await;
    assert_eq!(v["path"], "B: dir");
    assert_eq!(v["entries"][0]["name"], "f.txt");
    let r = s.download("A: note.txt").await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.text().await.expect("t"), "hi");
    let r = s.download("B: dir/f.txt").await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.text().await.expect("t"), "in dir");

    // Zip a file and a folder.
    for p in ["A: note.txt", "B: dir"] {
        let r = s
            .client
            .get(s.url(&format!("/api/zip?path={}", enc(p))))
            .send()
            .await
            .expect("zip");
        assert_eq!(r.status(), 200, "zip {p}");
        let body = r.bytes().await.expect("body");
        zip::ZipArchive::new(std::io::Cursor::new(body.to_vec())).expect("valid zip");
    }

    // Rename away and back, for the file and the folder.
    for (from, to) in [("A: note.txt", "renamed.txt"), ("B: dir", "plain")] {
        let r = s
            .post_json("/api/rename", json!({"from": from, "to": to}))
            .await;
        assert_eq!(r.status(), 200, "rename {from}");
        assert!(s.root.join(to).exists());
        let r = s
            .post_json("/api/rename", json!({"from": to, "to": from}))
            .await;
        assert_eq!(r.status(), 200, "rename back {to}");
        assert!(s.root.join(from).exists());
    }

    // Real drive specs are still refused.
    for h in ["C:", "C:\\Windows\\win.ini", "c:/x"] {
        assert_eq!(s.download(h).await.status(), 400, "download {h:?}");
        let r = s
            .client
            .get(s.url(&format!("/api/list?path={}", enc(h))))
            .send()
            .await
            .expect("r");
        assert_eq!(r.status(), 400, "list {h:?}");
    }

    assert_eq!(s.delete("A: note.txt").await.status(), 200);
    assert_eq!(s.delete("B: dir").await.status(), 200);
    assert_eq!(s.list("").await["entries"], json!([]));
}

/// Names the resolver can never address are hidden, so nothing listed is a
/// dead end. Normal files next to them stay visible.
#[cfg(unix)]
#[tokio::test]
async fn unaddressable_names_hidden_from_listing() {
    let s = start().await;
    std::fs::write(s.root.join("ok.txt"), b"ok").expect("w");
    std::fs::write(s.root.join("back\\slash.txt"), b"x").expect("w");
    std::fs::write(s.root.join("new\nline.txt"), b"x").expect("w");
    std::fs::create_dir(s.root.join("sub")).expect("mkdir");
    std::fs::write(s.root.join("sub").join("also\\bad.txt"), b"x").expect("w");
    std::fs::write(s.root.join("sub").join("fine.txt"), b"abc").expect("w");

    for dir in ["", "sub"] {
        let v = s.list(dir).await;
        let names: Vec<&str> = v["entries"]
            .as_array()
            .expect("arr")
            .iter()
            .map(|e| e["name"].as_str().expect("s"))
            .collect();
        assert!(
            names.iter().all(|n| !n.contains('\\') && !n.contains('\n')),
            "{dir:?}: {names:?}"
        );
    }
    assert_eq!(
        s.list("sub").await["entries"].as_array().expect("a").len(),
        1
    );

    let r = s
        .client
        .get(s.url("/api/count?path="))
        .send()
        .await
        .expect("count");
    let v: Value = r.json().await.expect("j");
    assert_eq!(
        (v["files"].as_u64(), v["dirs"].as_u64()),
        (Some(2), Some(1))
    );
    assert_eq!(v["bytes"], 5);

    let r = s
        .client
        .get(s.url("/api/zip?path="))
        .send()
        .await
        .expect("zip");
    assert_eq!(r.status(), 200);
    let body = r.bytes().await.expect("body");
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(body.to_vec())).expect("valid zip");
    let mut names: Vec<String> = (0..z.len())
        .map(|i| z.by_index(i).expect("e").name().expect("n").to_string())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "lanshare/",
            "lanshare/ok.txt",
            "lanshare/sub/",
            "lanshare/sub/fine.txt"
        ]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_not_listed_or_served() {
    let s = start().await;
    std::fs::write(s.outside.join("secret.txt"), b"secret").expect("w");
    std::os::unix::fs::symlink(s.outside.join("secret.txt"), s.root.join("link.txt")).expect("ln");
    std::os::unix::fs::symlink(&s.outside, s.root.join("linkdir")).expect("ln");
    assert_eq!(s.list("").await["entries"], json!([]));
    assert_eq!(s.download("link.txt").await.status(), 400);
    assert_eq!(s.download("linkdir/secret.txt").await.status(), 400);
    let r = s
        .upload("linkdir/new.txt", "overwrite", b"x".to_vec())
        .await;
    assert_eq!(r.status(), 400);
    let r = s
        .client
        .get(s.url("/api/zip?path="))
        .send()
        .await
        .expect("zip");
    let body = r.bytes().await.expect("b");
    let z = zip::ZipArchive::new(std::io::Cursor::new(body.to_vec())).expect("zip");
    // Only the wrapper folder: no symlinks.
    let names: Vec<String> = z
        .file_names()
        .map(|n| n.expect("utf-8 name").into_owned())
        .collect();
    assert_eq!(names, ["lanshare/"]);
    assert!(!s.outside.join("new.txt").exists());
}

/// The layout behind the swap tests below (#116). `docs/link` points outside
/// the share, `x/link` is a real folder holding a placeholder with the same
/// names, and swapping `x` and `docs` makes `x/link` the outside link. What
/// the client sent a request for stays the placeholder; what an outside link
/// would add is `OUTSIDE-SECRET` and two more files.
#[cfg(unix)]
mod swap {
    use super::common::TestServer;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    pub const OUTSIDE: &[u8] = b"OUTSIDE-SECRET";

    pub fn setup(s: &TestServer) {
        let target = s.outside.join("alice");
        std::fs::create_dir_all(&target).expect("mkdir");
        std::fs::write(target.join("inside.txt"), OUTSIDE).expect("w");
        std::fs::write(target.join("extra-a"), b"a").expect("w");
        std::fs::write(target.join("extra-b"), b"b").expect("w");
        std::fs::create_dir_all(s.path("docs")).expect("mkdir");
        std::os::unix::fs::symlink(&target, s.path("docs/link")).expect("ln");
        std::fs::create_dir_all(s.path("x/link")).expect("mkdir");
        // As long as the outside file, so a zip of it streams all of it.
        std::fs::write(s.path("x/link/inside.txt"), vec![b'p'; OUTSIDE.len()]).expect("w");
    }

    /// `x` ↔ `docs`, with `x2` as the parking spot.
    pub fn swap_in(s: &TestServer) {
        std::fs::rename(s.path("x"), s.path("x2")).expect("x -> x2");
        std::fs::rename(s.path("docs"), s.path("x")).expect("docs -> x");
    }

    /// Flips the swap on and off until dropped.
    pub struct Swapper {
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl Swapper {
        pub fn start(s: &TestServer) -> Self {
            let (x, x2, docs): (PathBuf, PathBuf, PathBuf) =
                (s.path("x"), s.path("x2"), s.path("docs"));
            let stop = Arc::new(AtomicBool::new(false));
            let flag = stop.clone();
            let handle = std::thread::spawn(move || {
                while !flag.load(Ordering::Relaxed) {
                    std::fs::rename(&x, &x2).expect("x -> x2");
                    std::fs::rename(&docs, &x).expect("docs -> x");
                    std::thread::sleep(std::time::Duration::from_millis(2));
                    std::fs::rename(&x, &docs).expect("x -> docs");
                    std::fs::rename(&x2, &x).expect("x2 -> x");
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            });
            Self {
                stop,
                handle: Some(handle),
            }
        }
    }

    impl Drop for Swapper {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }
}

/// A slow zip download. While the first entry streams, `x` is swapped for a
/// folder holding an outside link, as in #116. Entries used to be opened by
/// their path when their turn came, so the link was followed and the outside
/// file went into the archive. The client sets the pace, so this needs no luck.
#[cfg(unix)]
#[tokio::test]
async fn zip_never_reads_outside_through_a_link_swapped_in_mid_download() {
    let s = start().await;
    swap::setup(&s);
    // Far more than the response channel and socket buffers hold.
    std::fs::write(s.path("x/aaa.bin"), random_bytes(64 << 20, 7)).expect("w");

    let mut res = s
        .client
        .get(s.url("/api/zip?path=x"))
        .send()
        .await
        .expect("zip");
    assert_eq!(res.status(), 200);
    swap::swap_in(&s);

    let mut body = Vec::new();
    // The archive may end in an error: what matters is what it carried.
    while let Ok(Some(chunk)) = res.chunk().await {
        body.extend_from_slice(&chunk);
    }
    assert!(
        !body
            .windows(swap::OUTSIDE.len())
            .any(|w| w == swap::OUTSIDE),
        "the archive carries a file from outside the share"
    );
}

/// Folder swaps running while download, list, count and zip are asked about
/// `x/link`. Whatever answers, it must never be the outside folder. The window
/// between a check and a use is tiny, so a pass here proves little by itself;
/// with a 300 ms delay injected there it fails on the by-path code (see the
/// pull request).
#[cfg(unix)]
#[tokio::test]
async fn reads_never_reach_outside_while_folders_are_swapped() {
    let s = start().await;
    swap::setup(&s);
    let _swapper = swap::Swapper::start(&s);
    let outside = swap::OUTSIDE;
    let leaks = |b: &[u8]| b.windows(outside.len()).any(|w| w == outside);

    for _ in 0..150 {
        let r = s.download("x/link/inside.txt").await;
        if r.status() == 200 {
            assert!(!leaks(&r.bytes().await.expect("body")), "download leaked");
        }

        let r = s
            .client
            .get(s.url("/api/list?path=x%2Flink"))
            .send()
            .await
            .expect("list");
        if r.status() == 200 {
            let v: Value = r.json().await.expect("json");
            let names: Vec<&str> = v["entries"]
                .as_array()
                .expect("entries")
                .iter()
                .map(|e| e["name"].as_str().expect("name"))
                .collect();
            assert_eq!(names, ["inside.txt"], "list leaked");
        }

        let r = s
            .client
            .get(s.url("/api/count?path=x%2Flink"))
            .send()
            .await
            .expect("count");
        if r.status() == 200 {
            let v: Value = r.json().await.expect("json");
            // The placeholder folder holds one file; the outside folder, three.
            assert_eq!(v["files"], 1, "count leaked: {v}");
        }

        let r = s
            .client
            .get(s.url("/api/zip?path=x"))
            .send()
            .await
            .expect("zip");
        if r.status() == 200 {
            let mut r = r;
            let mut body = Vec::new();
            while let Ok(Some(chunk)) = r.chunk().await {
                body.extend_from_slice(&chunk);
            }
            assert!(!leaks(&body), "zip leaked");
        }
    }
}

/// Names and contents of everything in `dir`, to compare before and after.
#[cfg(unix)]
fn snapshot(dir: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .expect("read_dir")
        .flatten()
        .map(|e| {
            (
                e.file_name().to_string_lossy().to_string(),
                std::fs::read(e.path()).unwrap_or_default(),
            )
        })
        .collect();
    v.sort();
    v
}

/// One write sink, asked about `x/link` while `x` and `docs` are swapped, as in
/// #117: at times `x/link` is a symlink to a folder outside the share. Whatever
/// each request answers, the outside folder must never be created in, changed
/// or removed from. The window between a check and a use is tiny, so a pass
/// here proves little by itself; with a 300 ms delay injected there it fails on
/// the by-path code (see the pull request).
#[cfg(unix)]
const SWAP_ROUNDS: usize = 150;

#[cfg(unix)]
async fn writes_stay_inside_while_folders_are_swapped(sink: &str) {
    let s = start().await;
    swap::setup(&s);
    let alice = s.outside.join("alice");
    std::fs::write(alice.join(".bashrc"), b"original").expect("w");
    // A file per round in the outside folder and in its placeholder, so each
    // round can move or delete one, and a request that hits the placeholder
    // can't use one up for the rounds after it.
    for i in 0..SWAP_ROUNDS {
        std::fs::write(alice.join(format!("f{i}")), b"outside").expect("w");
        std::fs::write(s.path(&format!("x/link/f{i}")), b"inside").expect("w");
    }
    let before = snapshot(&alice);
    let _swapper = swap::Swapper::start(&s);

    for i in 0..SWAP_ROUNDS {
        match sink {
            "upload-overwrite" | "upload-rename" => {
                let conflict = sink.trim_start_matches("upload-");
                s.upload("x/link/.bashrc", conflict, b"pwned".to_vec())
                    .await;
            }
            "upload-new-folder" => {
                let path = format!("x/link/nd{i}/f.txt");
                s.upload(&path, "overwrite", b"pwned".to_vec()).await;
            }
            "mkdir" => {
                let path = format!("x/link/made{i}");
                s.post_json("/api/mkdir", json!({ "path": path })).await;
            }
            "delete" => {
                s.delete(&format!("x/link/f{i}")).await;
            }
            "rename-from" => {
                let body = json!({"from": format!("x/link/f{i}"), "to": format!("stolen{i}")});
                s.post_json("/api/rename", body).await;
            }
            "rename-to" => {
                std::fs::write(s.path(&format!("y{i}")), b"mine").expect("w");
                let body = json!({"from": format!("y{i}"), "to": format!("x/link/planted{i}")});
                s.post_json("/api/rename", body).await;
            }
            other => panic!("unknown sink {other}"),
        }
        assert_eq!(
            snapshot(&alice),
            before,
            "{sink}: outside folder changed, round {i}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn upload_overwrite_stays_inside_while_folders_are_swapped() {
    writes_stay_inside_while_folders_are_swapped("upload-overwrite").await;
}

#[cfg(unix)]
#[tokio::test]
async fn upload_rename_stays_inside_while_folders_are_swapped() {
    writes_stay_inside_while_folders_are_swapped("upload-rename").await;
}

#[cfg(unix)]
#[tokio::test]
async fn upload_into_new_folder_stays_inside_while_folders_are_swapped() {
    writes_stay_inside_while_folders_are_swapped("upload-new-folder").await;
}

#[cfg(unix)]
#[tokio::test]
async fn mkdir_stays_inside_while_folders_are_swapped() {
    writes_stay_inside_while_folders_are_swapped("mkdir").await;
}

#[cfg(unix)]
#[tokio::test]
async fn delete_stays_inside_while_folders_are_swapped() {
    writes_stay_inside_while_folders_are_swapped("delete").await;
}

#[cfg(unix)]
#[tokio::test]
async fn rename_from_outside_stays_inside_while_folders_are_swapped() {
    writes_stay_inside_while_folders_are_swapped("rename-from").await;
}

#[cfg(unix)]
#[tokio::test]
async fn rename_to_outside_stays_inside_while_folders_are_swapped() {
    writes_stay_inside_while_folders_are_swapped("rename-to").await;
}

/// An upload whose last body byte is held back while `x` and `docs` are
/// swapped: the folder it started in is no longer what `x/link` names, and
/// `x/link` is now a link to a folder outside the share. Finishing the upload
/// must not follow it, whatever the conflict mode. Needs no luck: the window is
/// the whole body transfer.
#[cfg(unix)]
async fn upload_finishing_after_a_swap(conflict: &str) {
    let s = start().await;
    swap::setup(&s);
    let alice = s.outside.join("alice");
    std::fs::write(alice.join(".bashrc"), b"original").expect("w");
    let before = snapshot(&alice);
    let head = format!(
        "PUT /api/upload?path={}&conflict={conflict}",
        enc("x/link/.bashrc")
    );
    let (results, ()) = tokio::join!(race_raw(&s, vec![(head, race_body(0))]), async {
        // After the head and all but the last byte are in, before the last.
        tokio::time::sleep(Duration::from_millis(150)).await;
        swap::swap_in(&s);
    });
    let (status, v) = &results[0];
    assert!(
        (400..500).contains(status),
        "an upload into a swapped-out folder must be refused: {status} {v}"
    );
    assert_eq!(snapshot(&alice), before, "outside folder changed");
}

#[cfg(unix)]
#[tokio::test]
async fn upload_overwrite_finishing_after_a_swap_never_writes_outside() {
    upload_finishing_after_a_swap("overwrite").await;
}

#[cfg(unix)]
#[tokio::test]
async fn upload_rename_finishing_after_a_swap_never_writes_outside() {
    upload_finishing_after_a_swap("rename").await;
}

/// The server reads through the handle it opened on the share root at startup.
/// If the root's own path is later pointed somewhere else, nothing is looked up
/// by that path again: every read still answers from the original folder and
/// none from the new target. Needs no timing, and fails on any read that walks
/// a path string a second time.
#[cfg(unix)]
#[tokio::test]
async fn reads_stay_in_the_original_share_when_its_path_is_repointed() {
    let s = start().await;
    std::fs::create_dir_all(s.path("sub")).expect("mkdir");
    std::fs::write(s.path("sub/mine.txt"), b"mine").expect("w");
    let elsewhere = s.outside.join("elsewhere");
    std::fs::create_dir_all(elsewhere.join("sub")).expect("mkdir");
    std::fs::write(elsewhere.join("sub/theirs.txt"), b"theirs").expect("w");
    std::fs::rename(&s.root, s.outside.join("share-moved")).expect("mv");
    std::os::unix::fs::symlink(&elsewhere, &s.root).expect("ln");

    let v = s.list("sub").await;
    assert_eq!(v["entries"][0]["name"], "mine.txt");
    assert_eq!(v["entries"].as_array().expect("entries").len(), 1);
    let r = s.download("sub/mine.txt").await;
    assert_eq!(r.bytes().await.expect("body"), "mine");
    assert_eq!(s.download("sub/theirs.txt").await.status(), 404);
    let v: Value = s
        .client
        .get(s.url("/api/count?path="))
        .send()
        .await
        .expect("count")
        .json()
        .await
        .expect("json");
    assert_eq!(
        (v["files"].as_u64(), v["dirs"].as_u64()),
        (Some(1), Some(1))
    );
    let body = s
        .client
        .get(s.url("/api/zip?path="))
        .send()
        .await
        .expect("zip")
        .bytes()
        .await
        .expect("body");
    let z = zip::ZipArchive::new(std::io::Cursor::new(body.to_vec())).expect("zip");
    let mut names: Vec<String> = z
        .file_names()
        .map(|n| n.expect("utf-8 name").into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["lanshare/", "lanshare/sub/", "lanshare/sub/mine.txt"]
    );
}

#[cfg(unix)]
fn mkfifo(path: &std::path::Path) {
    let st = std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("run mkfifo");
    assert!(st.success(), "mkfifo failed");
}

/// A FIFO used to be listed as a file, and opening it for a zip or download
/// blocked forever. Every request is bounded so a regression fails fast.
#[cfg(unix)]
#[tokio::test]
async fn special_files_not_listed_or_served() {
    let five = Duration::from_secs(5);
    let s = start().await;
    mkfifo(&s.root.join("fifo"));
    std::fs::write(s.root.join("ok.txt"), b"ok").expect("w");
    std::fs::create_dir(s.root.join("sub")).expect("mkdir");
    mkfifo(&s.root.join("sub/inner-fifo"));

    let v = tokio::time::timeout(five, s.list(""))
        .await
        .expect("list timed out");
    let mut names: Vec<&str> = v["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|e| e["name"].as_str().expect("name"))
        .collect();
    names.sort();
    assert_eq!(names, ["ok.txt", "sub"]);
    let v = tokio::time::timeout(five, s.list("sub"))
        .await
        .expect("list timed out");
    assert_eq!(v["entries"], json!([]));

    let r = tokio::time::timeout(five, s.client.get(s.url("/api/count?path=")).send())
        .await
        .expect("count timed out")
        .expect("count");
    let v: Value = r.json().await.expect("json");
    assert_eq!(
        (v["files"].as_u64(), v["dirs"].as_u64()),
        (Some(1), Some(1))
    );
    let r = tokio::time::timeout(five, s.client.get(s.url("/api/count?path=fifo")).send())
        .await
        .expect("count timed out")
        .expect("count");
    assert_eq!(r.status(), 400);

    let r = tokio::time::timeout(five, s.download("fifo"))
        .await
        .expect("download timed out");
    assert_eq!(r.status(), 400);

    for query in ["path=", "path=fifo&path=ok.txt"] {
        let r = tokio::time::timeout(
            five,
            s.client.get(s.url(&format!("/api/zip?{query}"))).send(),
        )
        .await
        .expect("zip timed out")
        .expect("zip");
        assert_eq!(r.status(), 200, "{query}");
        let body = tokio::time::timeout(five, r.bytes())
            .await
            .expect("zip body timed out")
            .expect("body");
        let z = zip::ZipArchive::new(std::io::Cursor::new(body.to_vec())).expect("zip");
        let mut names: Vec<String> = z
            .file_names()
            .map(|n| n.expect("utf-8 name").into_owned())
            .collect();
        names.sort();
        let want: &[&str] = if query == "path=" {
            &["lanshare/", "lanshare/ok.txt", "lanshare/sub/"]
        } else {
            &["ok.txt"]
        };
        assert_eq!(names, want, "{query}");
    }
}

#[tokio::test]
async fn weird_names_work_everywhere() {
    let s = start().await;
    for name in [WEIRD, JAPANESE] {
        let r = s
            .upload(&format!("dir/{name}"), "ask", name.as_bytes().to_vec())
            .await;
        assert_eq!(r.status(), 200, "{name}");
        let v: Value = r.json().await.expect("j");
        assert_eq!(v["name"], name);
    }
    let v = s.list("dir").await;
    let mut names: Vec<&str> = v["entries"]
        .as_array()
        .expect("arr")
        .iter()
        .map(|e| e["name"].as_str().expect("s"))
        .collect();
    names.sort();
    assert_eq!(names, vec![WEIRD, JAPANESE]);

    let r = s.download(&format!("dir/{WEIRD}")).await;
    let cd = r.headers()["content-disposition"]
        .to_str()
        .expect("cd")
        .to_string();
    assert!(cd.contains(WEIRD_CD), "{cd}");
    assert_eq!(r.text().await.expect("t"), WEIRD);

    let r = s.download(&format!("dir/{JAPANESE}")).await;
    let cd = r.headers()["content-disposition"]
        .to_str()
        .expect("cd")
        .to_string();
    assert!(
        cd.contains("filename*=UTF-8''%E6%97%A5%E6%9C%AC%E8%AA%9E%20%E2%9C%93.pdf"),
        "{cd}"
    );

    let r = s
        .post_json(
            "/api/rename",
            json!({"from": format!("dir/{WEIRD}"), "to": format!("dir/{JAPANESE} & {WEIRD}")}),
        )
        .await;
    assert_eq!(r.status(), 200);
    assert!(
        s.root
            .join("dir")
            .join(format!("{JAPANESE} & {WEIRD}"))
            .is_file()
    );

    let r = s.delete(&format!("dir/{JAPANESE} & {WEIRD}")).await;
    assert_eq!(r.status(), 200);
    let r = s.delete(&format!("dir/{JAPANESE}")).await;
    assert_eq!(r.status(), 200);
    assert_eq!(s.list("dir").await["entries"], json!([]));
}

#[tokio::test]
async fn manage_endpoints() {
    let s = start().await;
    // mkdir
    let r = s.post_json("/api/mkdir", json!({"path": "new"})).await;
    assert_eq!(r.status(), 200);
    assert!(s.root.join("new").is_dir());
    let r = s.post_json("/api/mkdir", json!({"path": "new"})).await;
    assert_eq!(r.status(), 409);
    let r = s
        .post_json("/api/mkdir", json!({"path": "new", "existOk": true}))
        .await;
    assert_eq!(r.status(), 200);
    let r = s
        .post_json("/api/mkdir", json!({"path": "a/b/c", "existOk": true}))
        .await;
    assert_eq!(r.status(), 200);
    assert!(s.path("a/b/c").is_dir());

    // count
    std::fs::write(s.path("a/b/f1"), b"12345").expect("w");
    std::fs::write(s.path("a/f2"), b"123").expect("w");
    let v: Value = s
        .client
        .get(s.url("/api/count?path=a"))
        .send()
        .await
        .expect("c")
        .json()
        .await
        .expect("j");
    assert_eq!(v, json!({"files": 2, "dirs": 2, "bytes": 8}));

    // list ordering data
    let v = s.list("a").await;
    let entries = v["entries"].as_array().expect("arr");
    assert_eq!(entries.len(), 2);
    assert!(
        entries
            .iter()
            .any(|e| e["name"] == "b" && e["kind"] == "dir")
    );
    assert!(
        entries
            .iter()
            .any(|e| e["name"] == "f2" && e["kind"] == "file" && e["size"] == 3)
    );

    // rename / move
    let r = s
        .post_json(
            "/api/rename",
            json!({"from": "a/f2", "to": "new/f2-renamed"}),
        )
        .await;
    assert_eq!(r.status(), 200);
    assert!(s.path("new/f2-renamed").is_file());
    let r = s
        .post_json("/api/rename", json!({"from": "a", "to": "a/b/inside"}))
        .await;
    assert_eq!(r.status(), 400);
    let r = s
        .post_json("/api/rename", json!({"from": "a", "to": "new"}))
        .await;
    assert_eq!(r.status(), 409);
    let r = s
        .post_json("/api/rename", json!({"from": "missing", "to": "x"}))
        .await;
    assert_eq!(r.status(), 404);

    // root protection
    assert_eq!(s.delete("").await.status(), 403);
    let r = s
        .post_json("/api/rename", json!({"from": "", "to": "x"}))
        .await;
    assert_eq!(r.status(), 403);

    // delete folder recursively
    assert_eq!(s.delete("a").await.status(), 200);
    assert!(!s.root.join("a").exists());
    assert_eq!(s.delete("a").await.status(), 404);

    // download of a folder is refused with a helpful message
    let r = s.download("new").await;
    assert_eq!(r.status(), 400);
    let v: Value = r.json().await.expect("j");
    assert!(v["error"].as_str().expect("e").contains("zip"));

    // info
    let v: Value = s
        .client
        .get(s.url("/api/info"))
        .send()
        .await
        .expect("i")
        .json()
        .await
        .expect("j");
    assert_eq!(v["readOnly"], false);
    assert!(v["freeBytes"].as_u64().is_some());
    assert_eq!(v["ignoreNames"], serde_json::json!([]));
}

#[tokio::test]
async fn info_serves_the_ignore_list() {
    let names = lanshare::config::resolve_ignore(&["dist".to_string()], false);
    let s = start_with(Opts {
        ignore_names: names,
        ..Default::default()
    })
    .await;
    let v: Value = s
        .client
        .get(s.url("/api/info"))
        .send()
        .await
        .expect("i")
        .json()
        .await
        .expect("j");
    assert_eq!(
        v["ignoreNames"],
        serde_json::json!(["node_modules", ".venv", "__pycache__", ".git", "dist"])
    );
    // The server never filters: a path inside an ignored folder is stored.
    let r = s
        .upload("node_modules/x/index.js", "ask", b"x".to_vec())
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(s.all_files(), vec!["node_modules/x/index.js".to_string()]);
}

#[tokio::test]
async fn read_only_mode() {
    let s = start_with(Opts {
        read_only: true,
        ..Default::default()
    })
    .await;
    std::fs::write(s.root.join("f.txt"), b"f").expect("w");
    assert_eq!(s.upload("x.txt", "ask", b"x".to_vec()).await.status(), 403);
    assert_eq!(
        s.post_json("/api/mkdir", json!({"path": "d"}))
            .await
            .status(),
        403
    );
    assert_eq!(s.delete("f.txt").await.status(), 403);
    assert_eq!(s.download("f.txt").await.status(), 200);
    let v: Value = s
        .client
        .get(s.url("/api/info"))
        .send()
        .await
        .expect("i")
        .json()
        .await
        .expect("j");
    assert_eq!(v["readOnly"], true);
    assert_eq!(s.all_files(), vec!["f.txt".to_string()]);
}

#[tokio::test]
async fn read_only_blocks_rename_exists_and_put() {
    let s = start_with(Opts {
        read_only: true,
        ..Default::default()
    })
    .await;
    std::fs::write(s.root.join("f.txt"), b"keep").expect("w");
    std::fs::create_dir(s.root.join("d")).expect("mkdir");
    let before = s.all_files();

    let r = s
        .post_json("/api/rename", json!({"from": "f.txt", "to": "g.txt"}))
        .await;
    assert_eq!(r.status(), 403, "rename a file");
    let r = s
        .post_json("/api/rename", json!({"from": "d", "to": "e"}))
        .await;
    assert_eq!(r.status(), 403, "rename a folder");
    let r = s
        .post_json("/api/exists", json!({"paths": ["f.txt", "nope"]}))
        .await;
    assert_eq!(r.status(), 403, "exists");
    // PUT, both over an existing file and as a new file, in every conflict mode.
    for conflict in ["ask", "overwrite", "skip", "rename"] {
        let r = s.upload("f.txt", conflict, b"changed".to_vec()).await;
        assert_eq!(r.status(), 403, "PUT existing, conflict={conflict}");
        let r = s.upload("new.txt", conflict, b"new".to_vec()).await;
        assert_eq!(r.status(), 403, "PUT new, conflict={conflict}");
    }
    // A conditional overwrite with the current version is refused as well.
    let (modified, size) = version_of(&s, "f.txt").await;
    let q = format!("conflict=overwrite&ifModified={modified}&ifSize={size}");
    let r = upload_with(&s, "f.txt", &q, b"changed").await;
    assert_eq!(r.status(), 403, "conditional PUT");

    assert_eq!(s.all_files(), before, "files changed");
    assert!(s.root.join("d").is_dir(), "folder renamed away");
    assert_eq!(std::fs::read(s.root.join("f.txt")).expect("r"), b"keep");
}

#[tokio::test]
async fn inline_preview_is_safe() {
    // (file, content-type with inline=1, disposition with inline=1,
    //  content-type with inline=0, sandboxed with inline=1)
    // Active content is downgraded to text/plain or forced to download, and
    // everything but a PDF (the browser viewer refuses a sandbox) is sandboxed.
    const TEXT: &str = "text/plain; charset=utf-8";
    let cases: &[(&str, &str, &str, &str, bool)] = &[
        ("evil.html", TEXT, "inline", "text/html", true),
        ("evil.svg", TEXT, "inline", "image/svg+xml", true),
        ("a.js", TEXT, "inline", "text/javascript", true),
        (
            "a.pdf",
            "application/pdf",
            "inline",
            "application/pdf",
            false,
        ),
        ("a.png", "image/png", "inline", "image/png", true),
        ("a.mp4", "video/mp4", "inline", "video/mp4", true),
        (
            "evil.xhtml",
            "application/xhtml+xml",
            "attachment",
            "application/xhtml+xml",
            true,
        ),
        (
            "a.zip",
            "application/zip",
            "attachment",
            "application/zip",
            true,
        ),
    ];
    let s = start().await;
    for (name, ..) in cases {
        std::fs::write(s.root.join(name), b"<script>alert(1)</script>").expect("w");
    }
    let fetch = |name: &str, inline: &str| {
        s.client
            .get(s.url(&format!("/api/download?path={name}&inline={inline}")))
            .send()
    };
    let header = |r: &reqwest::Response, n: &str| {
        r.headers()
            .get(n)
            .map(|v| v.to_str().expect("ascii header").to_string())
    };
    for &(name, ctype, disposition, plain_ctype, sandboxed) in cases {
        let what = format!("{name} inline=1");
        let r = fetch(name, "1").await.expect("r");
        assert_eq!(r.status(), 200, "{what}");
        assert_eq!(header(&r, "content-type").as_deref(), Some(ctype), "{what}");
        let cd = header(&r, "content-disposition").expect("disposition");
        assert!(cd.starts_with(&format!("{disposition};")), "{what}: {cd}");
        let csp = header(&r, "content-security-policy");
        if sandboxed {
            let csp = csp.unwrap_or_else(|| panic!("{what}: no CSP"));
            assert!(csp.starts_with("sandbox"), "{what}: {csp}");
        } else {
            assert_eq!(csp, None, "{what}: must carry no CSP");
        }

        // `inline=0` downloads everything, as its real type, sandboxed.
        let what = format!("{name} inline=0");
        let r = fetch(name, "0").await.expect("r");
        assert_eq!(r.status(), 200, "{what}");
        assert_eq!(
            header(&r, "content-type").as_deref(),
            Some(plain_ctype),
            "{what}"
        );
        let cd = header(&r, "content-disposition").expect("disposition");
        assert!(cd.starts_with("attachment;"), "{what}: {cd}");
        let csp = header(&r, "content-security-policy").unwrap_or_else(|| panic!("{what}: no CSP"));
        assert!(csp.starts_with("sandbox"), "{what}: {csp}");
    }
    // The app itself is served with a strict CSP.
    let r = s.client.get(s.url("/")).send().await.expect("r");
    let csp = r.headers()["content-security-policy"]
        .to_str()
        .expect("csp")
        .to_string();
    assert!(
        csp.contains("script-src 'self'") && !csp.contains("unsafe-inline"),
        "{csp}"
    );
    // A cross-origin opener must lose its handle on the app's window (#114).
    assert_eq!(
        header(&r, "cross-origin-opener-policy").as_deref(),
        Some("same-origin")
    );
}

#[tokio::test]
async fn the_highlighter_is_served_like_the_app() {
    // app.js imports it, so it needs the same strict CSP (#131).
    let s = start().await;
    let r = s
        .client
        .get(s.url("/highlight.js"))
        .send()
        .await
        .expect("r");
    assert_eq!(r.status(), 200);
    assert_eq!(
        r.headers()["content-type"],
        "text/javascript; charset=utf-8"
    );
    let csp = r.headers()["content-security-policy"]
        .to_str()
        .expect("csp")
        .to_string();
    assert!(
        csp.contains("script-src 'self'") && !csp.contains("unsafe-inline"),
        "{csp}"
    );
    assert!(r.text().await.expect("body").contains("createHighlighter"));
}

#[tokio::test]
async fn sse_notifies_on_change() {
    let s = start().await;
    let mut r = s
        .client
        .get(s.url("/api/events?path="))
        .send()
        .await
        .expect("sse");
    assert_eq!(r.status(), 200);
    let first = tokio::time::timeout(Duration::from_secs(2), r.chunk())
        .await
        .expect("timeout")
        .expect("chunk")
        .expect("some");
    let first = String::from_utf8_lossy(&first).to_string();
    assert!(first.contains("event: ready"), "{first}");
    // Browsers drop SSE events with empty data, so the root ("") must still carry a payload.
    assert!(first.contains("data: {\"path\":\"\"}"), "{first}");
    assert_eq!(
        s.post_json("/api/mkdir", json!({"path": "live"}))
            .await
            .status(),
        200
    );
    let mut seen = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !seen.contains("event: change") {
        let c = tokio::time::timeout_at(deadline, r.chunk())
            .await
            .expect("no change event")
            .expect("chunk")
            .expect("some");
        seen.push_str(&String::from_utf8_lossy(&c));
    }
}

/// The fallback used when the native watch can't be set up (e.g. inotify's
/// `max_user_watches` is exhausted): changes made on disk still reach the
/// event stream.
#[tokio::test]
async fn polling_watcher_reports_external_changes() {
    let s = start().await;
    std::fs::create_dir(s.path("sub")).expect("mkdir");
    lanshare::watch::start_polling(s.state.clone(), Duration::from_millis(200));
    let mut r = s
        .client
        .get(s.url("/api/events?path=sub"))
        .send()
        .await
        .expect("sse");
    let first = tokio::time::timeout(Duration::from_secs(2), r.chunk())
        .await
        .expect("timeout")
        .expect("chunk")
        .expect("some");
    assert!(String::from_utf8_lossy(&first).contains("event: ready"));
    // Give the poller time to take its first snapshot before the change.
    tokio::time::sleep(Duration::from_millis(600)).await;
    std::fs::write(s.path("sub/external.txt"), b"x").expect("write");
    let mut seen = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !seen.contains("event: change") {
        let c = tokio::time::timeout_at(deadline, r.chunk())
            .await
            .expect("no change event from the polling watcher")
            .expect("chunk")
            .expect("some");
        seen.push_str(&String::from_utf8_lossy(&c));
    }
}

/// Open the event stream for `path` and read past its `ready` event.
async fn open_sse(s: &common::TestServer, path: &str) -> reqwest::Response {
    let mut r = s
        .client
        .get(s.url(&format!("/api/events?path={}", enc(path))))
        .send()
        .await
        .expect("sse");
    assert_eq!(r.status(), 200);
    let first = tokio::time::timeout(Duration::from_secs(2), r.chunk())
        .await
        .expect("timeout")
        .expect("chunk")
        .expect("some");
    assert!(String::from_utf8_lossy(&first).contains("event: ready"));
    r
}

/// Read the stream until `needle` shows up (true) or `within` runs out (false).
async fn sse_sees(r: &mut reqwest::Response, needle: &str, within: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    let mut seen = String::new();
    while !seen.contains(needle) {
        match tokio::time::timeout_at(deadline, r.chunk()).await {
            Ok(Ok(Some(c))) => seen.push_str(&String::from_utf8_lossy(&c)),
            _ => return false,
        }
    }
    true
}

/// Rewrite `file` in short slices until the stream reports a change (true) or
/// `within` runs out (false). For a watch that is registered at an unknown
/// moment: a write made before it exists is lost, so write again.
async fn write_until_change(
    r: &mut reqwest::Response,
    file: &std::path::Path,
    within: Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    let mut round = 0u32;
    while tokio::time::Instant::now() < deadline {
        round += 1;
        std::fs::write(file, round.to_string()).expect("write");
        if sse_sees(r, "event: change", Duration::from_millis(300)).await {
            return true;
        }
    }
    false
}

/// The poller doesn't scan the trash, and still follows the top-level folders
/// that come and go after it started (#165).
#[tokio::test]
async fn polling_watcher_skips_the_trash_and_follows_new_top_level_folders() {
    let s = start().await;
    std::fs::create_dir_all(s.path(".lanshare-trash/abc")).expect("mkdir");
    lanshare::watch::start_polling(s.state.clone(), Duration::from_millis(200));
    let mut root = open_sse(&s, "").await;
    // Give the poller time to take its first snapshot.
    tokio::time::sleep(Duration::from_millis(800)).await;

    std::fs::write(s.path(".lanshare-trash/abc/item"), b"x").expect("write");
    assert!(
        !sse_sees(&mut root, "event: change", Duration::from_secs(1)).await,
        "the trash produced a change event"
    );

    // A folder that did not exist at start, then one removed and recreated.
    for round in 0..2 {
        std::fs::create_dir_all(s.path("late/deep")).expect("mkdir");
        // One level down: a plain `late` watch would report a change to
        // `late` itself (its mtime moves), which proves nothing.
        let mut late = open_sse(&s, "late/deep").await;
        // Let the follower register it, and the poller snapshot it.
        tokio::time::sleep(Duration::from_millis(800)).await;
        // The folders' own creation is reported too: drain it, so that only the
        // write below counts.
        while sse_sees(&mut late, "event: change", Duration::from_millis(400)).await {}
        std::fs::write(s.path("late/deep/x.txt"), b"x").expect("write");
        assert!(
            sse_sees(&mut late, "event: change", Duration::from_secs(5)).await,
            "round {round}: no change event inside a top-level folder created after start"
        );
        std::fs::remove_dir_all(s.path("late")).expect("rmdir");
        assert!(
            sse_sees(&mut late, "event: gone", Duration::from_secs(5)).await,
            "round {round}: no gone event for the removed folder"
        );
    }
}

/// Start a server with the real watcher, with `sub` already on disk, and wait
/// until the watcher has registered. FSEvents can still miss writes made in the
/// first moments after that, so the caller gets a short settle time too.
async fn start_watched() -> common::TestServer {
    let s = start_with(Opts {
        watch: true,
        ..Opts::default()
    })
    .await;
    std::fs::create_dir(s.path("sub")).expect("mkdir");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while s.state.watcher.lock().expect("lock").is_none() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the watcher never registered"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    s
}

/// A change made directly on disk, not through the API, reaches the viewers of
/// the folder through the real watcher (inotify on Linux, FSEvents on macOS).
#[tokio::test]
async fn sse_watcher_reports_external_writes() {
    let s = start_watched().await;
    let mut r = open_sse(&s, "sub").await;
    std::fs::write(s.path("sub/x"), b"x").expect("write");
    assert!(
        sse_sees(&mut r, "event: change", Duration::from_secs(3)).await,
        "no change event for a file written directly into sub"
    );
}

/// `*.lanshare-partial` files are an upload's scratch space: creating and
/// removing one must not make viewers refresh.
#[tokio::test]
async fn sse_watcher_ignores_partial_files() {
    let s = start_watched().await;
    let mut r = open_sse(&s, "sub").await;
    let partial = s.path("sub/up.bin.lanshare-partial");
    std::fs::write(&partial, b"half").expect("write");
    std::fs::remove_file(&partial).expect("remove");
    assert!(
        !sse_sees(&mut r, "event: change", Duration::from_secs(1)).await,
        "a partial file produced a change event"
    );
    // The watcher is alive: a real file still gets through.
    std::fs::write(s.path("sub/real.txt"), b"x").expect("write");
    assert!(
        sse_sees(&mut r, "event: change", Duration::from_secs(3)).await,
        "no change event for a real file after the partial one"
    );
}

/// A top-level folder that appears after the watcher started, by creation or
/// by a rename from somewhere else, is watched too (#165): the root itself is
/// no longer watched recursively.
#[tokio::test]
async fn sse_watcher_follows_top_level_folders_that_appear_later() {
    let s = start_watched().await;
    // The viewers sit one level down. The follower announces the top-level
    // folder itself once it has registered it, and the root watch reports its
    // creation, so a viewer of `fresh` would hear a change even if `fresh`
    // were never watched. A viewer of `fresh/deep` hears only what the watch
    // on `fresh` reports.
    std::fs::create_dir(s.path("sub/deep")).expect("mkdir");
    std::fs::create_dir_all(s.path("fresh/deep")).expect("mkdir");
    std::fs::rename(s.path("sub"), s.path("moved")).expect("rename");
    for dir in ["fresh", "moved"] {
        let mut r = open_sse(&s, &format!("{dir}/deep")).await;
        assert!(
            write_until_change(
                &mut r,
                &s.path(&format!("{dir}/deep/x.txt")),
                Duration::from_secs(10)
            )
            .await,
            "no change event for a file written below {dir}"
        );
    }
}

/// Viewers anywhere below a deleted folder are told it is gone, not just
/// those of its parent.
#[tokio::test]
async fn sse_gone_reaches_viewers_of_a_deleted_folders_descendants() {
    let s = start().await;
    std::fs::create_dir_all(s.path("a/b")).expect("mkdir");
    let mut deep = open_sse(&s, "a/b").await;
    assert_eq!(s.delete("a").await.status(), 200);
    assert!(
        sse_sees(&mut deep, "event: gone", Duration::from_secs(3)).await,
        "no gone event for a viewer of a/b after deleting a"
    );
}

#[tokio::test]
async fn sse_gone_reaches_viewers_of_a_renamed_folders_descendants() {
    let s = start().await;
    std::fs::create_dir_all(s.path("a/b")).expect("mkdir");
    let mut deep = open_sse(&s, "a/b").await;
    let r = s
        .post_json("/api/rename", json!({"from": "a", "to": "x"}))
        .await;
    assert_eq!(r.status(), 200);
    assert!(
        sse_sees(&mut deep, "event: gone", Duration::from_secs(3)).await,
        "no gone event for a viewer of a/b after renaming a"
    );
}

/// `gone` matches whole path segments: deleting `a` must not reach `ab`.
#[tokio::test]
async fn sse_gone_ignores_unrelated_folders() {
    let s = start().await;
    std::fs::create_dir_all(s.path("a/b")).expect("mkdir");
    std::fs::create_dir(s.path("ab")).expect("mkdir");
    let mut sibling = open_sse(&s, "ab").await;
    let mut deep = open_sse(&s, "a/b").await;
    assert_eq!(s.delete("a").await.status(), 200);
    // Once the viewer of a/b has heard, the sibling would have too.
    assert!(sse_sees(&mut deep, "event: gone", Duration::from_secs(3)).await);
    assert!(
        !sse_sees(&mut sibling, "event: gone", Duration::from_millis(700)).await,
        "a viewer of ab was told it is gone"
    );
}

/// Distinct ~64 KiB body for concurrent upload `i`.
fn race_body(i: usize) -> Vec<u8> {
    let mut v = format!("upload-{i}\n").into_bytes();
    v.resize(64 * 1024, b'.');
    v
}

/// Send every request except the last body byte, then all last bytes at once,
/// so the server handles them at the same instant. Returns (status, JSON body).
async fn race_raw(s: &common::TestServer, reqs: Vec<(String, Vec<u8>)>) -> Vec<(u16, Value)> {
    let mut conns = Vec::new();
    for (head, body) in reqs {
        let mut c = tokio::net::TcpStream::connect(s.addr)
            .await
            .expect("connect");
        let head = format!(
            "{head} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-LanShare: 1\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n",
            body.len()
        );
        c.write_all(head.as_bytes()).await.expect("head");
        c.write_all(&body[..body.len() - 1]).await.expect("body");
        conns.push((c, body[body.len() - 1]));
    }
    // Let the server drain every body up to the last byte.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let finish = conns.into_iter().map(|(mut c, last)| async move {
        c.write_all(&[last]).await.expect("last byte");
        let mut buf = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut c, &mut buf)
            .await
            .expect("response");
        let text = String::from_utf8_lossy(&buf).to_string();
        let status = text
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        let json = text.split_once("\r\n\r\n").map_or("", |(_, b)| b);
        (status, serde_json::from_str(json).expect("json body"))
    });
    futures_util::future::join_all(finish).await
}

/// `n` simultaneous uploads of `path`; upload `i` sends [`race_body`]`(i)`.
async fn race_uploads(
    s: &common::TestServer,
    path: &str,
    conflict: &str,
    n: usize,
) -> Vec<(u16, Value)> {
    let head = format!("PUT /api/upload?path={}&conflict={conflict}", enc(path));
    race_raw(s, (0..n).map(|i| (head.clone(), race_body(i))).collect()).await
}

#[tokio::test]
async fn race_rename_keeps_every_upload() {
    let s = start().await;
    let n = 30;
    let results = race_uploads(&s, "race.txt", "rename", n).await;
    let mut names = Vec::new();
    for (i, (status, v)) in results.iter().enumerate() {
        assert_eq!(*status, 200, "{v}");
        assert_eq!(v["skipped"], false);
        let name = v["name"].as_str().expect("name").to_string();
        assert_eq!(
            std::fs::read(s.path(&name)).expect("read"),
            race_body(i),
            "{name}"
        );
        names.push(name);
    }
    names.sort();
    names.dedup();
    assert_eq!(names.len(), n, "names must be distinct");
    assert!(names.contains(&"race.txt".to_string()));
    // Exactly the stored files, no partials left behind.
    assert_eq!(s.all_files(), names);
}

/// N concurrent uploads of a new name in `ask`/`skip` mode: exactly one wins,
/// and the stored file is the winner's.
async fn race_single_winner(conflict: &str) {
    let s = start().await;
    let results = race_uploads(&s, "new.txt", conflict, 20).await;
    let mut winners = Vec::new();
    for (i, (status, v)) in results.iter().enumerate() {
        match (conflict, *status) {
            (_, 200) if v["skipped"] == false => winners.push(i),
            ("skip", 200) => assert_eq!(v["skipped"], true, "{v}"),
            ("ask", 409) => {}
            _ => panic!("unexpected {status} {v}"),
        }
    }
    assert_eq!(winners.len(), 1, "exactly one upload stored: {results:?}");
    assert_eq!(
        std::fs::read(s.path("new.txt")).expect("read"),
        race_body(winners[0])
    );
    assert_eq!(s.all_files(), vec!["new.txt".to_string()]);
}

/// N concurrent conditional overwrites made from the same version: exactly one
/// is stored, every other one gets 412 and leaves no partial file.
#[tokio::test]
async fn race_precondition_single_winner() {
    let s = start().await;
    std::fs::write(s.path("doc.txt"), b"original").expect("w");
    let (modified, size) = version_of(&s, "doc.txt").await;
    let head = format!(
        "PUT /api/upload?path=doc.txt&conflict=overwrite&ifModified={modified}&ifSize={size}"
    );
    let results = race_raw(&s, (0..20).map(|i| (head.clone(), race_body(i))).collect()).await;
    let mut winners = Vec::new();
    for (i, (status, v)) in results.iter().enumerate() {
        match *status {
            200 => winners.push(i),
            412 => {}
            _ => panic!("unexpected {status} {v}"),
        }
    }
    assert_eq!(winners.len(), 1, "exactly one save stored: {results:?}");
    assert_eq!(
        std::fs::read(s.path("doc.txt")).expect("read"),
        race_body(winners[0])
    );
    assert_eq!(s.all_files(), vec!["doc.txt".to_string()]);
    // The one winner replaced the original once: it is in the trash, and no
    // loser took a copy.
    assert_eq!(trashed_bodies(&s), vec![b"original".to_vec()]);
}

/// The content of every trash entry's item, sorted.
fn trashed_bodies(s: &common::TestServer) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = std::fs::read_dir(s.path(".lanshare-trash"))
        .map(|d| {
            d.flatten()
                .map(|e| std::fs::read(e.path().join("item")).expect("item"))
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

/// Unconditional overwrites of one file made at the same instant: every one
/// stores, and each version it replaced is kept, so the trash plus the file
/// that is left hold the original and every upload exactly once.
#[tokio::test]
async fn race_overwrite_keeps_every_replaced_version() {
    let s = start().await;
    std::fs::write(s.path("doc.txt"), b"original").expect("w");
    let n = 20;
    let results = race_uploads(&s, "doc.txt", "overwrite", n).await;
    for (status, v) in &results {
        assert_eq!(*status, 200, "{v}");
    }
    let mut all = trashed_bodies(&s);
    all.push(std::fs::read(s.path("doc.txt")).expect("read"));
    all.sort();
    let mut expected: Vec<Vec<u8>> = (0..n).map(race_body).collect();
    expected.push(b"original".to_vec());
    expected.sort();
    assert_eq!(all, expected);
    assert_eq!(s.trash_entries().await.len(), n);
    assert_eq!(s.all_files(), vec!["doc.txt".to_string()]);
}

/// A conditional save (A) against an unconditional overwrite (B) of the same
/// file. Either A fails with 412, or B lands after A. A can never replace a B
/// that arrived after its check, and a response never carries another
/// writer's modification time. Each upload sets its own `mtime`, so the
/// version a response reports says whose file it describes.
#[tokio::test]
async fn race_conditional_vs_unconditional_overwrite() {
    const MTIME_A: i64 = 1_700_000_000_000;
    const MTIME_B: i64 = 1_700_000_100_000;
    let s = start().await;
    std::fs::write(s.path("doc.txt"), b"original").expect("w");
    let (modified, size) = version_of(&s, "doc.txt").await;
    let a = format!(
        "PUT /api/upload?path=doc.txt&conflict=overwrite&ifModified={modified}&ifSize={size}\
         &mtime={MTIME_A}"
    );
    let b = format!("PUT /api/upload?path=doc.txt&conflict=overwrite&mtime={MTIME_B}");
    let results = race_raw(&s, vec![(a, race_body(0)), (b, race_body(1))]).await;
    let (status_a, json_a) = &results[0];
    let (status_b, json_b) = &results[1];
    assert_eq!(*status_b, 200, "{json_b}");
    assert_eq!(json_b["modified"], MTIME_B, "B reports its own version");
    assert!(*status_a == 200 || *status_a == 412, "{status_a} {json_a}");
    let stored = std::fs::read(s.path("doc.txt")).expect("read");
    if *status_a == 200 {
        assert_eq!(json_a["modified"], MTIME_A, "A reports its own version");
    }
    // B always stores. If A stored too, it went first, so B's file is left.
    assert!(
        stored == race_body(1),
        "A replaced a B that came after it: {results:?}"
    );
    // What is stored carries the version its response reported.
    let (listed, _) = version_of(&s, "doc.txt").await;
    assert_eq!(listed, MTIME_B);
    assert_eq!(s.all_files(), vec!["doc.txt".to_string()]);
}

#[tokio::test]
async fn race_ask_stores_exactly_one() {
    race_single_winner("ask").await;
}

#[tokio::test]
async fn race_skip_stores_exactly_one() {
    race_single_winner("skip").await;
}

#[tokio::test]
async fn race_rename_endpoint_never_replaces() {
    let s = start().await;
    let n = 20;
    for i in 0..n {
        std::fs::write(s.path(&format!("src{i}")), format!("src-{i}")).expect("w");
    }
    let reqs = (0..n)
        .map(|i| {
            let body = json!({"from": format!("src{i}"), "to": "dest.txt"});
            (
                "POST /api/rename".to_string(),
                body.to_string().into_bytes(),
            )
        })
        .collect();
    let statuses: Vec<u16> = race_raw(&s, reqs).await.into_iter().map(|r| r.0).collect();
    let winners: Vec<usize> = (0..n).filter(|&i| statuses[i] == 200).collect();
    assert_eq!(winners.len(), 1, "{statuses:?}");
    assert!(
        statuses.iter().all(|&c| c == 200 || c == 409),
        "{statuses:?}"
    );
    let w = winners[0];
    assert_eq!(
        std::fs::read_to_string(s.path("dest.txt")).expect("read"),
        format!("src-{w}")
    );
    for i in (0..n).filter(|&i| i != w) {
        assert!(s.path(&format!("src{i}")).is_file(), "src{i} lost");
    }
}

#[tokio::test]
async fn rename_never_replaces_existing_target() {
    let s = start().await;
    std::fs::write(s.path("a.txt"), b"a").expect("w");
    std::fs::write(s.path("b.txt"), b"b").expect("w");
    let r = s
        .post_json("/api/rename", json!({"from": "a.txt", "to": "b.txt"}))
        .await;
    assert_eq!(r.status(), 409);
    assert_eq!(std::fs::read(s.path("b.txt")).expect("r"), b"b");
    assert_eq!(std::fs::read(s.path("a.txt")).expect("r"), b"a");

    // A plain rename(2) would silently replace an empty folder.
    std::fs::create_dir(s.path("d1")).expect("mkdir");
    std::fs::write(s.path("d1/f"), b"f").expect("w");
    std::fs::create_dir(s.path("d2")).expect("mkdir");
    let r = s
        .post_json("/api/rename", json!({"from": "d1", "to": "d2"}))
        .await;
    assert_eq!(r.status(), 409);
    assert!(s.path("d1/f").is_file());
    assert!(s.path("d2").is_dir());
}

#[tokio::test]
async fn rename_folder_into_itself_is_a_clear_400() {
    let s = start().await;
    std::fs::create_dir_all(s.path("photos/sub")).expect("mkdir");
    std::fs::write(s.path("photos/f.txt"), b"f").expect("w");

    let mut attempts = vec!["photos/x", "photos/sub/x"];
    // On a case-insensitive filesystem (macOS and Windows default), a
    // differently-cased spelling of the same folder is still the folder itself.
    // A case-sensitive volume (Linux) has no such spelling, so skip it there.
    let case_insensitive = s.path("PHOTOS").exists();
    if case_insensitive {
        attempts.extend(["PHOTOS/x", "Photos/SUB/x"]);
    }
    for to in attempts {
        let r = s
            .post_json("/api/rename", json!({"from": "photos", "to": to}))
            .await;
        assert_eq!(r.status(), 400, "photos -> {to}");
        let v: serde_json::Value = r.json().await.expect("json");
        assert_eq!(
            v["error"], "A folder cannot be moved into itself",
            "photos -> {to}"
        );
        assert!(s.path("photos/f.txt").is_file(), "photos -> {to} lost data");
    }
}

#[tokio::test]
async fn rename_case_only_with_differently_cased_parent() {
    let s = start().await;
    std::fs::create_dir(s.path("Docs")).expect("mkdir");
    std::fs::write(s.path("Docs/a.txt"), b"a").expect("w");
    // A case-sensitive volume (Linux) has no such spelling of the folder.
    if !s.path("docs").exists() {
        return;
    }
    let names = |v: serde_json::Value| -> Vec<String> {
        v["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .map(|e| e["name"].as_str().expect("name").to_string())
            .collect()
    };

    let r = s
        .post_json(
            "/api/rename",
            json!({"from": "Docs/a.txt", "to": "docs/A.txt"}),
        )
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(names(s.list("Docs").await), ["A.txt"]);
    assert_eq!(std::fs::read(s.path("Docs/A.txt")).expect("r"), b"a");

    // A different existing file is still never replaced.
    std::fs::write(s.path("Docs/b.txt"), b"b").expect("w");
    let r = s
        .post_json(
            "/api/rename",
            json!({"from": "Docs/A.txt", "to": "docs/b.txt"}),
        )
        .await;
    assert_eq!(r.status(), 409);
    assert_eq!(std::fs::read(s.path("Docs/A.txt")).expect("r"), b"a");
    assert_eq!(std::fs::read(s.path("Docs/b.txt")).expect("r"), b"b");
}

async fn zip_body(s: &common::TestServer, query: &str) -> Vec<u8> {
    let r = s
        .client
        .get(s.url(&format!("/api/zip?{query}")))
        .send()
        .await
        .expect("zip");
    assert_eq!(r.status(), 200);
    r.bytes().await.expect("body").to_vec()
}

#[tokio::test]
async fn zip_repeated_path_gives_the_same_archive_as_one() {
    let s = start().await;
    std::fs::create_dir_all(s.path("a/b")).expect("mkdir");
    std::fs::write(s.path("a/x.txt"), b"x").expect("w");
    std::fs::write(s.path("a/b/y.txt"), b"y").expect("w");
    std::fs::write(s.path("top.txt"), b"top").expect("w");

    for (one, many) in [
        ("path=", "path=&".repeat(1000)),
        ("path=a", "path=a&".repeat(1000)),
        ("path=a&path=top.txt", "path=a&path=top.txt&".repeat(500)),
    ] {
        let want = zip_body(&s, one).await;
        let got = tokio::time::timeout(Duration::from_secs(10), zip_body(&s, &many))
            .await
            .expect("repeated zip timed out");
        assert_eq!(got, want, "{one} repeated");
    }
}

#[tokio::test]
async fn zip_nested_selection_keeps_both_trees() {
    let s = start().await;
    std::fs::create_dir_all(s.path("a/b")).expect("mkdir");
    std::fs::write(s.path("a/x.txt"), b"x").expect("w");
    std::fs::write(s.path("a/b/y.txt"), b"y").expect("w");
    let body = zip_body(&s, "path=a&path=a/b").await;
    let z = zip::ZipArchive::new(std::io::Cursor::new(body)).expect("zip");
    let mut names: Vec<String> = z
        .file_names()
        .map(|n| n.expect("utf-8 name").into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["a/", "a/b/", "a/b/y.txt", "a/x.txt", "b/", "b/y.txt"]
    );
}

/// Make `levels` nested folders named `d` inside the existing folder `rel`,
/// one level at a time through a `cap-std` handle: the chain is deeper than a
/// path `std::fs::create_dir_all` could open at `PATH_MAX`.
#[cfg(unix)]
fn deep_chain(s: &common::TestServer, rel: &str, levels: usize) {
    use cap_std::ambient_authority;
    use cap_std::fs::Dir;

    let mut dir = Dir::open_ambient_dir(s.path(rel), ambient_authority()).expect("open");
    for _ in 0..levels {
        dir.create_dir("d").expect("create level");
        dir = dir.open_dir("d").expect("open level");
    }
}

/// A walk deeper than the cap is refused before the count answers or the zip
/// starts, and the walk's slot comes back.
#[cfg(unix)]
async fn assert_walks_refused_as_too_deep(s: &common::TestServer, path: &str) {
    for (api, query) in [("count", "path"), ("zip", "path")] {
        let r = s
            .client
            .get(s.url(&format!("/api/{api}?{query}={path}")))
            .send()
            .await
            .expect("walk");
        assert_eq!(r.status(), 400, "/api/{api}");
        let v: Value = r.json().await.expect("json error body");
        let msg = v["error"].as_str().expect("error");
        assert!(msg.contains("1024"), "/api/{api}: {v}");
    }
    assert_eq!(
        s.state.walks.available_permits(),
        lanshare::walk::MAX_CONCURRENT_WALKS
    );
}

#[cfg(unix)]
#[tokio::test]
async fn walks_one_level_over_the_depth_cap_are_400() {
    let s = start().await;
    std::fs::create_dir(s.path("top")).expect("mkdir");
    deep_chain(&s, "top", lanshare::walk::MAX_DEPTH + 1);
    assert_walks_refused_as_too_deep(&s, "top").await;
}

#[cfg(unix)]
#[tokio::test]
async fn walks_at_the_depth_cap_still_count_and_zip() {
    let s = start().await;
    std::fs::create_dir(s.path("top")).expect("mkdir");
    let levels = lanshare::walk::MAX_DEPTH;
    deep_chain(&s, "top", levels);
    std::fs::write(s.path("top/f"), b"12345").expect("w");

    let v: Value = s
        .client
        .get(s.url("/api/count?path=top"))
        .send()
        .await
        .expect("count")
        .json()
        .await
        .expect("json");
    assert_eq!(v, json!({"files": 1, "dirs": levels, "bytes": 5}));

    let body = zip_body(&s, "path=top").await;
    let z = zip::ZipArchive::new(std::io::Cursor::new(body)).expect("zip");
    assert_eq!(z.len(), levels + 2, "top, its levels and the file");
}

/// A chain made by renames, each of which passes the per-request path bound,
/// is refused by the walk.
#[cfg(unix)]
#[tokio::test]
async fn a_chain_built_by_renames_is_refused_too() {
    let s = start().await;
    std::fs::create_dir(s.path("top")).expect("mkdir");
    deep_chain(&s, "top", 1000);
    std::fs::create_dir(s.path("moved")).expect("mkdir");
    deep_chain(&s, "moved", 100);
    // Fine on its own: far below the cap.
    let v: Value = s
        .client
        .get(s.url("/api/count?path=moved"))
        .send()
        .await
        .expect("count")
        .json()
        .await
        .expect("json");
    assert_eq!(v["dirs"], 100);

    let to = format!("top{}/moved", "/d".repeat(1000));
    assert!(to.len() < 4096);
    let r = s
        .post_json("/api/rename", json!({ "from": "moved", "to": to }))
        .await;
    assert_eq!(r.status(), 200);
    assert_walks_refused_as_too_deep(&s, "top").await;
}

/// Walks beyond the limit wait without holding a blocking thread, a client that
/// gives up leaves the queue, and the server stays responsive meanwhile.
#[tokio::test]
async fn walks_over_the_limit_queue_and_abandoned_ones_leave() {
    let s = start().await;
    std::fs::create_dir_all(s.path("a/b")).expect("mkdir");
    std::fs::write(s.path("a/b/f"), b"12345").expect("w");

    // Occupy every walk slot, as if that many large walks were running.
    let held = s
        .state
        .walks
        .clone()
        .acquire_many_owned(lanshare::walk::MAX_CONCURRENT_WALKS as u32)
        .await
        .expect("permits");

    let mut pending = Vec::new();
    for i in 0..30 {
        let client = s.client.clone();
        let url = s.url(if i % 2 == 0 {
            "/api/count?path=a"
        } else {
            "/api/zip?path=a"
        });
        pending.push(tokio::spawn(async move { client.get(url).send().await }));
    }
    // A request that gives up: its future is dropped while it waits.
    let gave_up = tokio::time::timeout(
        Duration::from_millis(200),
        s.client.get(s.url("/api/count?path=a")).send(),
    )
    .await;
    assert!(gave_up.is_err(), "the walk must be waiting for a slot");

    // Everything else still answers while the walks are queued.
    let v = tokio::time::timeout(Duration::from_secs(5), s.list("a"))
        .await
        .expect("list stalled behind queued walks");
    assert_eq!(v["entries"].as_array().map(Vec::len), Some(1));
    assert!(pending.iter().all(|p| !p.is_finished()));

    drop(held);
    for p in pending {
        let r = tokio::time::timeout(Duration::from_secs(10), p)
            .await
            .expect("queued walk never ran")
            .expect("join")
            .expect("request");
        assert_eq!(r.status(), 200);
    }
    // Every slot is free again once the walks have ended.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while s.state.walks.available_permits() != lanshare::walk::MAX_CONCURRENT_WALKS {
        assert!(tokio::time::Instant::now() < deadline, "a walk slot leaked");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// ---- Trash (#130) ----

/// `GET /api/list`, as the names it shows.
async fn names(s: &common::TestServer, path: &str) -> Vec<String> {
    s.list(path).await["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|e| e["name"].as_str().expect("name").to_string())
        .collect()
}

#[tokio::test]
async fn delete_moves_to_the_trash_and_restore_brings_it_back() {
    let s = start().await;
    let data = random_bytes(10_000, 7);
    assert_eq!(
        s.upload("docs/a.bin", "ask", data.clone()).await.status(),
        200
    );
    let when = std::time::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    std::fs::File::options()
        .write(true)
        .open(s.path("docs/a.bin"))
        .expect("open")
        .set_modified(when)
        .expect("mtime");
    let before = s.list("docs").await["entries"][0]["modified"].clone();

    let id = s.trash("docs/a.bin").await;
    assert!(names(&s, "docs").await.is_empty());
    let entries = s.trash_entries().await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["id"], id.as_str());
    assert_eq!(entries[0]["path"], "docs/a.bin");
    assert_eq!(entries[0]["name"], "a.bin");
    assert_eq!(entries[0]["isDir"], false);
    assert_eq!(entries[0]["size"], 10_000);
    assert!(entries[0]["deletedAt"].as_i64().expect("time") > 1_700_000_000);

    let r = s.restore(&id).await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.expect("json");
    assert_eq!(v["path"], "docs/a.bin");
    let body = s.download("docs/a.bin").await.bytes().await.expect("body");
    assert_eq!(sha(&body), sha(&data));
    assert_eq!(s.list("docs").await["entries"][0]["modified"], before);
    assert!(s.trash_entries().await.is_empty());
    // Restoring twice finds nothing.
    assert_eq!(s.restore(&id).await.status(), 404);
}

/// An upload that overwrites a file keeps the old version in the trash.
/// Restoring it puts it beside the newer file, never over it.
#[tokio::test]
async fn overwrite_keeps_the_old_version_in_the_trash() {
    let s = start().await;
    std::fs::create_dir(s.path("docs")).expect("mkdir");
    std::fs::write(s.path("docs/a.txt"), b"old bytes").expect("w");
    let when = std::time::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    std::fs::File::options()
        .write(true)
        .open(s.path("docs/a.txt"))
        .expect("open")
        .set_modified(when)
        .expect("mtime");

    let r = s.upload("docs/a.txt", "overwrite", b"new".to_vec()).await;
    assert_eq!(r.status(), 200);
    assert_eq!(std::fs::read(s.path("docs/a.txt")).expect("r"), b"new");
    let entries = s.trash_entries().await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["path"], "docs/a.txt");
    assert_eq!(entries[0]["name"], "a.txt");
    assert_eq!(entries[0]["isDir"], false);
    assert_eq!(entries[0]["size"], 9);

    let id = entries[0]["id"].as_str().expect("id");
    let v: Value = s.restore(id).await.json().await.expect("json");
    assert_eq!(v["path"], "docs/a (1).txt");
    assert_eq!(
        std::fs::read(s.path("docs/a (1).txt")).expect("r"),
        b"old bytes"
    );
    let mtime = std::fs::metadata(s.path("docs/a (1).txt"))
        .and_then(|m| m.modified())
        .expect("mtime");
    assert_eq!(mtime, when);
    assert_eq!(std::fs::read(s.path("docs/a.txt")).expect("r"), b"new");
    assert!(s.trash_entries().await.is_empty());
}

/// An editor save is a conditional overwrite; it keeps the old version too.
#[tokio::test]
async fn a_conditional_overwrite_keeps_the_old_version_in_the_trash() {
    let s = start().await;
    std::fs::write(s.path("n.txt"), b"one").expect("w");
    let (modified, size) = version_of(&s, "n.txt").await;
    let q = format!("conflict=overwrite&ifModified={modified}&ifSize={size}");
    assert_eq!(upload_with(&s, "n.txt", &q, b"two!").await.status(), 200);
    assert_eq!(trashed_bodies(&s), vec![b"one".to_vec()]);
    // The next save from the new version keeps that one as well.
    let (modified, size) = version_of(&s, "n.txt").await;
    let q = format!("conflict=overwrite&ifModified={modified}&ifSize={size}");
    assert_eq!(upload_with(&s, "n.txt", &q, b"three").await.status(), 200);
    assert_eq!(trashed_bodies(&s), vec![b"one".to_vec(), b"two!".to_vec()]);
    assert_eq!(s.trash_entries().await.len(), 2);
}

/// An overwrite that doesn't happen leaves the original, no trash entry and
/// no partial file.
#[tokio::test]
async fn a_refused_overwrite_leaves_no_trash_entry() {
    let s = start().await;
    std::fs::write(s.path("n.txt"), b"one").expect("w");
    let (modified, size) = version_of(&s, "n.txt").await;
    std::fs::write(s.path("n.txt"), b"longer").expect("w");
    let q = format!("conflict=overwrite&ifModified={modified}&ifSize={size}");
    assert_eq!(upload_with(&s, "n.txt", &q, b"mine").await.status(), 412);
    std::fs::create_dir(s.path("d")).expect("mkdir");
    assert_eq!(
        s.upload("d", "overwrite", b"x".to_vec()).await.status(),
        409
    );
    assert_eq!(std::fs::read(s.path("n.txt")).expect("r"), b"longer");
    assert!(s.trash_entries().await.is_empty());
    assert_eq!(s.all_files(), vec!["n.txt".to_string()]);
}

/// When the trash can't take the old version the overwrite is refused (409):
/// the original stays, and neither a partial file nor an entry is left.
#[tokio::test]
async fn an_overwrite_the_trash_cannot_take_is_refused() {
    let s = start().await;
    std::fs::write(s.path("n.txt"), b"one").expect("w");
    // A file where the trash folder should be.
    std::fs::write(s.path(".lanshare-trash"), b"in the way").expect("w");
    let r = s.upload("n.txt", "overwrite", b"two".to_vec()).await;
    assert_eq!(r.status(), 409);
    assert_eq!(std::fs::read(s.path("n.txt")).expect("r"), b"one");
    // (`all_files` leaves the trash name out, even as a file.)
    assert_eq!(s.all_files(), vec!["n.txt".to_string()]);
    assert_eq!(
        std::fs::read(s.path(".lanshare-trash")).expect("r"),
        b"in the way"
    );
}

#[tokio::test]
async fn trash_days_zero_overwrites_without_a_trash_entry() {
    let s = start_with(Opts {
        trash_days: Some(0),
        ..Opts::default()
    })
    .await;
    std::fs::write(s.path("n.txt"), b"one").expect("w");
    let r = s.upload("n.txt", "overwrite", b"two".to_vec()).await;
    assert_eq!(r.status(), 200);
    assert_eq!(std::fs::read(s.path("n.txt")).expect("r"), b"two");
    assert!(!s.path(".lanshare-trash").exists());
}

#[tokio::test]
async fn a_trashed_folder_keeps_its_tree() {
    let s = start().await;
    std::fs::create_dir_all(s.path("p/q")).expect("mkdir");
    std::fs::write(s.path("p/q/x.txt"), b"x").expect("w");
    std::fs::write(s.path("p/y.txt"), b"y").expect("w");
    let id = s.trash("p").await;
    assert!(!s.path("p").exists());
    let entries = s.trash_entries().await;
    assert_eq!(
        (entries[0]["isDir"].clone(), entries[0]["size"].clone()),
        (json!(true), json!(0))
    );
    assert_eq!(s.restore(&id).await.status(), 200);
    assert_eq!(std::fs::read(s.path("p/q/x.txt")).expect("r"), b"x");
    assert_eq!(std::fs::read(s.path("p/y.txt")).expect("r"), b"y");
}

#[tokio::test]
async fn deleting_the_same_name_twice_gives_two_entries() {
    let s = start().await;
    std::fs::write(s.path("a.txt"), b"one").expect("w");
    let first = s.trash("a.txt").await;
    std::fs::write(s.path("a.txt"), b"second").expect("w");
    let second = s.trash("a.txt").await;
    assert_ne!(first, second);
    assert_eq!(s.trash_entries().await.len(), 2);
    // The second copy takes the free name, the first one the next.
    assert_eq!(s.restore(&second).await.status(), 200);
    let v: Value = s.restore(&first).await.json().await.expect("json");
    assert_eq!(v["path"], "a (1).txt");
    assert_eq!(std::fs::read(s.path("a.txt")).expect("r"), b"second");
    assert_eq!(std::fs::read(s.path("a (1).txt")).expect("r"), b"one");
}

#[tokio::test]
async fn restore_recreates_missing_parents() {
    let s = start().await;
    std::fs::create_dir_all(s.path("a/b")).expect("mkdir");
    std::fs::write(s.path("a/b/f.txt"), b"f").expect("w");
    let id = s.trash("a/b/f.txt").await;
    let _folder = s.trash("a").await;
    assert!(!s.path("a").exists());
    let v: Value = s.restore(&id).await.json().await.expect("json");
    assert_eq!(v["path"], "a/b/f.txt");
    assert_eq!(std::fs::read(s.path("a/b/f.txt")).expect("r"), b"f");
}

/// A link standing in for the trash folder is refused (403), not a server
/// fault (500), and nothing is moved through it.
#[cfg(unix)]
#[tokio::test]
async fn a_symlink_in_place_of_the_trash_is_refused() {
    let s = start().await;
    std::fs::write(s.path("keep.txt"), b"k").expect("w");
    let elsewhere = s.outside.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("mkdir");
    std::os::unix::fs::symlink(&elsewhere, s.path(".lanshare-trash")).expect("ln");

    assert_eq!(s.delete("keep.txt").await.status(), 403);
    assert_eq!(std::fs::read(s.path("keep.txt")).expect("r"), b"k");
    assert_eq!(
        std::fs::read_dir(&elsewhere).expect("dir").count(),
        0,
        "nothing went through the link"
    );
}

#[tokio::test]
async fn the_trash_is_invisible_and_unaddressable() {
    let s = start().await;
    std::fs::write(s.path("keep.txt"), b"k").expect("w");
    std::fs::write(s.path("gone.txt"), b"g").expect("w");
    let id = s.trash("gone.txt").await;
    assert!(s.path(".lanshare-trash").is_dir());

    assert_eq!(names(&s, "").await, ["keep.txt"]);
    let c: Value = s
        .client
        .get(s.url("/api/count?path="))
        .send()
        .await
        .expect("count")
        .json()
        .await
        .expect("json");
    assert_eq!(
        (c["files"].clone(), c["dirs"].clone()),
        (json!(1), json!(0))
    );
    let body = s
        .client
        .get(s.url("/api/zip?path="))
        .send()
        .await
        .expect("zip")
        .bytes()
        .await
        .expect("body");
    let z = zip::ZipArchive::new(std::io::Cursor::new(body.to_vec())).expect("valid zip");
    let all: Vec<String> = z
        .file_names()
        .map(|n| n.expect("utf-8").into_owned())
        .collect();
    assert!(all.iter().all(|n| !n.contains("lanshare-trash")), "{all:?}");
    assert!(all.iter().all(|n| !n.ends_with("gone.txt")), "{all:?}");

    for p in [
        ".lanshare-trash",
        ".LANSHARE-TRASH",
        &format!(".lanshare-trash/{id}/item"),
    ] {
        let e = enc(p);
        for url in [
            format!("/api/list?path={e}"),
            format!("/api/download?path={e}"),
            format!("/api/count?path={e}"),
            format!("/api/zip?path={e}"),
            format!("/api/events?path={e}"),
        ] {
            let r = s.client.get(s.url(&url)).send().await.expect("get");
            assert_eq!(r.status(), 400, "{url}");
        }
        assert_eq!(s.delete(p).await.status(), 400, "delete {p}");
        assert_eq!(s.upload(p, "overwrite", b"x".to_vec()).await.status(), 400);
        assert_eq!(
            s.post_json("/api/mkdir", json!({ "path": p }))
                .await
                .status(),
            400
        );
        assert_eq!(
            s.post_json("/api/rename", json!({ "from": "keep.txt", "to": p }))
                .await
                .status(),
            400
        );
        assert_eq!(
            s.post_json("/api/rename", json!({ "from": p, "to": "x" }))
                .await
                .status(),
            400
        );
    }
    assert_eq!(std::fs::read(s.path("keep.txt")).expect("r"), b"k");
}

#[tokio::test]
async fn trash_ids_cannot_climb_out() {
    let s = start().await;
    std::fs::write(s.path("keep.txt"), b"k").expect("w");
    for bad in ["..", "../keep.txt", "a/b", "a\\b", ""] {
        assert_eq!(s.restore(bad).await.status(), 400, "restore {bad:?}");
        assert_eq!(s.trash_remove(bad).await.status(), 400, "remove {bad:?}");
    }
    assert_eq!(s.restore("nope").await.status(), 404);
    assert_eq!(s.trash_remove("nope").await.status(), 404);
    assert!(s.path("keep.txt").exists());
}

#[tokio::test]
async fn delete_permanently_from_the_trash() {
    let s = start().await;
    std::fs::write(s.path("a.txt"), b"a").expect("w");
    let id = s.trash("a.txt").await;
    let r = s.trash_remove(&id).await;
    assert_eq!(r.status(), 200);
    assert!(s.trash_entries().await.is_empty());
    assert_eq!(s.restore(&id).await.status(), 404);
    assert!(!s.path("a.txt").exists());
}

#[tokio::test]
async fn permanent_delete_and_trash_days_zero_skip_the_trash() {
    let s = start().await;
    std::fs::write(s.path("a.txt"), b"a").expect("w");
    let r = s
        .client
        .delete(s.url("/api/item?path=a.txt&permanent=1"))
        .header("X-LanShare", "1")
        .send()
        .await
        .expect("delete");
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.expect("json");
    assert!(v["trash"].is_null());
    assert!(s.trash_entries().await.is_empty());

    let off = start_with(Opts {
        trash_days: Some(0),
        ..Default::default()
    })
    .await;
    std::fs::write(off.path("b.txt"), b"b").expect("w");
    let r = off.delete("b.txt").await;
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.expect("json");
    assert!(v["trash"].is_null());
    assert!(off.all_files().is_empty(), "{:?}", off.all_files());
    let info: Value = off
        .client
        .get(off.url("/api/info"))
        .send()
        .await
        .expect("info")
        .json()
        .await
        .expect("json");
    assert_eq!(info["trashDays"], 0);
}

/// What `--trash-days 0` does with entries trashed under an earlier run: they
/// stay, `/api/info` counts them (so the UI can show *Trash*), and they can
/// still be listed, restored and deleted. New deletes are still permanent.
#[tokio::test]
async fn trash_days_zero_keeps_existing_entries_reachable() {
    let s = start_with(Opts {
        trash_days: Some(0),
        ..Default::default()
    })
    .await;
    let trash_count = |s: &common::TestServer| {
        let req = s.client.get(s.url("/api/info")).send();
        async move {
            let info: Value = req.await.expect("info").json().await.expect("json");
            info["trashCount"].clone()
        }
    };
    assert_eq!(trash_count(&s).await, 0);

    // Entries as an earlier run with the default `--trash-days` left them.
    for (id, name) in [("1-0", "a.txt"), ("2-0", "b.txt")] {
        let dir = s.path(&format!(".lanshare-trash/{id}"));
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("item"), name.as_bytes()).expect("item");
        std::fs::write(
            dir.join("meta.json"),
            json!({ "path": name, "name": name, "isDir": false, "deletedAt": 1_700_000_000 })
                .to_string(),
        )
        .expect("meta");
    }
    // A move that never finished has no item and is not counted.
    std::fs::create_dir_all(s.path(".lanshare-trash/3-0")).expect("mkdir");
    assert_eq!(trash_count(&s).await, 2);
    assert_eq!(s.trash_entries().await.len(), 2);

    // New deletes under 0 are still permanent.
    std::fs::write(s.path("c.txt"), b"c").expect("w");
    let v: Value = s.delete("c.txt").await.json().await.expect("json");
    assert!(v["trash"].is_null());
    assert_eq!(trash_count(&s).await, 2);

    assert_eq!(s.restore("1-0").await.status(), 200);
    assert_eq!(std::fs::read(s.path("a.txt")).expect("r"), b"a.txt");
    assert_eq!(trash_count(&s).await, 1);
    assert_eq!(s.trash_remove("2-0").await.status(), 200);
    assert_eq!(trash_count(&s).await, 0);
}

#[tokio::test]
async fn info_reports_the_trash_days() {
    let s = start_with(Opts {
        trash_days: Some(7),
        ..Default::default()
    })
    .await;
    let info: Value = s
        .client
        .get(s.url("/api/info"))
        .send()
        .await
        .expect("info")
        .json()
        .await
        .expect("json");
    assert_eq!(info["trashDays"], 7);
    assert_eq!(info["trashCount"], 0);
}

/// The purge keeps what was deleted 29 days ago and removes what was deleted
/// 31, going by the time stored in the entry (a rename keeps the mtime).
#[tokio::test]
async fn purge_removes_only_entries_past_trash_days() {
    let s = start().await;
    std::fs::write(s.path("old.txt"), b"o").expect("w");
    std::fs::write(s.path("new.txt"), b"n").expect("w");
    let old = s.trash("old.txt").await;
    let new = s.trash("new.txt").await;
    let backdate = |id: &str, days: i64| {
        let meta = s.path(&format!(".lanshare-trash/{id}/meta.json"));
        let mut v: Value =
            serde_json::from_slice(&std::fs::read(&meta).expect("read")).expect("json");
        let now = v["deletedAt"].as_i64().expect("time");
        v["deletedAt"] = json!(now - days * 86_400);
        std::fs::write(&meta, v.to_string()).expect("write");
    };
    backdate(&old, 31);
    backdate(&new, 29);

    let removed = lanshare::trash::purge_now(&s.state.share, 30);
    assert_eq!(removed, 1);
    let ids: Vec<String> = s
        .trash_entries()
        .await
        .iter()
        .map(|e| e["id"].as_str().expect("id").to_string())
        .collect();
    assert_eq!(ids, std::slice::from_ref(&new));
    assert!(!s.path(&format!(".lanshare-trash/{old}")).exists());
    assert_eq!(s.restore(&new).await.status(), 200);
    assert_eq!(std::fs::read(s.path("new.txt")).expect("r"), b"n");
}

#[tokio::test]
async fn read_only_hides_and_refuses_the_trash() {
    let s = start().await;
    std::fs::write(s.path("a.txt"), b"a").expect("w");
    let id = s.trash("a.txt").await;
    // Read-only servers refuse the trash whatever the id.
    let ro = start_with(Opts {
        read_only: true,
        ..Default::default()
    })
    .await;
    let r = ro
        .client
        .get(ro.url("/api/trash"))
        .send()
        .await
        .expect("get");
    assert_eq!(r.status(), 403);
    assert_eq!(ro.restore(&id).await.status(), 403);
    assert_eq!(ro.trash_remove(&id).await.status(), 403);
    assert_eq!(ro.delete("a.txt").await.status(), 403);
}

#[tokio::test]
async fn trash_endpoints_need_the_csrf_header() {
    let s = start().await;
    std::fs::write(s.path("a.txt"), b"a").expect("w");
    let id = s.trash("a.txt").await;
    let r = s
        .client
        .post(s.url("/api/trash/restore"))
        .header("content-type", "application/json")
        .body(json!({ "id": id }).to_string())
        .send()
        .await
        .expect("post");
    assert_eq!(r.status(), 403);
    let r = s
        .client
        .delete(s.url(&format!("/api/trash/item?id={id}")))
        .send()
        .await
        .expect("delete");
    assert_eq!(r.status(), 403);
    assert_eq!(s.trash_entries().await.len(), 1);
}

#[tokio::test]
async fn deleting_and_restoring_tell_viewers() {
    let s = start().await;
    std::fs::write(s.path("a.txt"), b"a").expect("w");
    let mut r = open_sse(&s, "").await;
    let id = s.trash("a.txt").await;
    assert!(sse_sees(&mut r, "event: change", Duration::from_secs(2)).await);
    assert_eq!(s.restore(&id).await.status(), 200);
    assert!(sse_sees(&mut r, "event: change", Duration::from_secs(2)).await);
}

/// Moving items in and purging them is internal: it must not wake viewers.
#[tokio::test]
async fn sse_watcher_ignores_the_trash() {
    let s = start_watched().await;
    let mut r = open_sse(&s, "").await;
    let entry = s.path(".lanshare-trash/abc");
    std::fs::create_dir_all(&entry).expect("mkdir");
    std::fs::write(entry.join("item"), b"x").expect("write");
    std::fs::remove_dir_all(s.path(".lanshare-trash")).expect("remove");
    assert!(
        !sse_sees(&mut r, "event: change", Duration::from_secs(1)).await,
        "the trash produced a change event"
    );
    // The watcher is alive: a real file still gets through.
    std::fs::write(s.path("real.txt"), b"x").expect("write");
    assert!(
        sse_sees(&mut r, "event: change", Duration::from_secs(3)).await,
        "no change event for a real file after the trash"
    );
}

// ---- --passphrase -------------------------------------------------------

const PASS: &str = "family pass";

async fn locked() -> common::TestServer {
    start_with(Opts {
        passphrase: Some(PASS.to_string()),
        ..Default::default()
    })
    .await
}

/// One mutating request, with the CSRF header and, if given, a passphrase.
async fn send(
    s: &common::TestServer,
    method: reqwest::Method,
    target: &str,
    body: Option<Value>,
    pass: Option<&str>,
) -> reqwest::Response {
    let mut req = s
        .client
        .request(method, s.url(target))
        .header("X-LanShare", "1");
    if let Some(p) = pass {
        req = req.header("X-LanShare-Passphrase", p);
    }
    req = match body {
        Some(Value::String(raw)) => req.body(raw),
        Some(v) => req
            .header("content-type", "application/json")
            .body(v.to_string()),
        None => req,
    };
    req.send().await.expect("request")
}

#[tokio::test]
async fn passphrase_guards_every_mutating_route() {
    use reqwest::Method as M;
    let s = locked().await;
    std::fs::write(s.path("f.txt"), b"keep").expect("w");
    std::fs::write(s.path("g.txt"), b"keep").expect("w");
    std::fs::create_dir(s.path("d")).expect("mkdir");
    std::fs::write(s.path("k.txt"), b"keep").expect("w");
    // Two trash ids: one to restore, one to delete for good.
    let mut ids = Vec::new();
    for name in ["g.txt", "k.txt"] {
        let target = format!("/api/item?path={name}");
        let r = send(&s, M::DELETE, &target, None, Some(PASS)).await;
        assert_eq!(r.status(), 200);
        let v: Value = r.json().await.expect("json");
        ids.push(v["trash"].as_str().expect("trash id").to_string());
    }
    let (restore_id, remove_id) = (ids[0].clone(), ids[1].clone());
    let before = s.all_files();
    let trash_before = s.trash_entries().await.len();

    // (method, target, body)
    let cases: Vec<(M, String, Option<Value>)> = vec![
        (
            M::PUT,
            "/api/upload?path=new.txt&conflict=ask".into(),
            Some(Value::String("new".into())),
        ),
        (
            M::PUT,
            "/api/upload?path=f.txt&conflict=overwrite".into(),
            Some(Value::String("changed".into())),
        ),
        (M::POST, "/api/mkdir".into(), Some(json!({"path": "e"}))),
        (
            M::POST,
            "/api/rename".into(),
            Some(json!({"from": "f.txt", "to": "h.txt"})),
        ),
        (
            M::POST,
            "/api/exists".into(),
            Some(json!({"paths": ["f.txt"]})),
        ),
        (M::DELETE, "/api/item?path=d".into(), None),
        (
            M::POST,
            "/api/trash/restore".into(),
            Some(json!({ "id": restore_id })),
        ),
        (
            M::DELETE,
            format!("/api/trash/item?id={}", enc(&remove_id)),
            None,
        ),
    ];
    for (method, target, body) in &cases {
        for pass in [None, Some("wrong"), Some(""), Some("family pas")] {
            let r = send(&s, method.clone(), target, body.clone(), pass).await;
            assert_eq!(r.status(), 401, "{method} {target} with {pass:?}");
            let v: Value = r.json().await.expect("json error body");
            assert!(v["error"].is_string(), "{method} {target}: {v}");
        }
    }
    assert_eq!(s.all_files(), before, "a refused request changed files");
    assert_eq!(s.trash_entries().await.len(), trash_before, "trash changed");

    // The same requests go through with the passphrase.
    for (method, target, body) in &cases {
        let r = send(&s, method.clone(), target, body.clone(), Some(PASS)).await;
        assert!(
            r.status().is_success(),
            "{method} {target} with the passphrase: {}",
            r.status()
        );
    }
}

#[tokio::test]
async fn a_refused_upload_leaves_nothing_behind() {
    let s = locked().await;
    let r = send(
        &s,
        reqwest::Method::PUT,
        "/api/upload?path=a.bin&conflict=ask",
        Some(Value::String("x".repeat(100_000))),
        None,
    )
    .await;
    assert_eq!(r.status(), 401);
    assert!(s.all_files().is_empty(), "{:?}", s.all_files());
}

#[tokio::test]
async fn reads_need_no_passphrase() {
    let s = locked().await;
    std::fs::create_dir(s.path("d")).expect("mkdir");
    std::fs::write(s.path("d/f.txt"), b"hello").expect("w");
    for target in [
        "/",
        "/app.js",
        "/highlight.js",
        "/api/info",
        "/api/list?path=d",
        "/api/count?path=d",
        "/api/download?path=d/f.txt",
        "/api/zip?path=d",
        "/api/trash",
    ] {
        let r = s.client.get(s.url(target)).send().await.expect("get");
        assert_eq!(r.status(), 200, "GET {target}");
    }
    let r = s
        .client
        .get(s.url("/api/events"))
        .send()
        .await
        .expect("events");
    assert_eq!(r.status(), 200, "GET /api/events");
}

#[tokio::test]
async fn info_reports_whether_the_request_is_unlocked() {
    let s = locked().await;
    let info = |pass: Option<&'static str>| {
        let mut req = s.client.get(s.url("/api/info"));
        if let Some(p) = pass {
            req = req.header("X-LanShare-Passphrase", p);
        }
        async move {
            req.send()
                .await
                .expect("info")
                .json::<Value>()
                .await
                .expect("json")
        }
    };
    let v = info(None).await;
    assert_eq!(
        (v["passphrase"].clone(), v["unlocked"].clone()),
        (true.into(), false.into())
    );
    let v = info(Some("wrong")).await;
    assert_eq!(v["unlocked"], false);
    let v = info(Some(PASS)).await;
    assert_eq!(
        (v["passphrase"].clone(), v["unlocked"].clone()),
        (true.into(), true.into())
    );
    // The passphrase never appears in a response.
    assert!(!v.to_string().contains(PASS));

    // Without a passphrase configured, every client can write.
    let open = start().await;
    let v: Value = open
        .client
        .get(open.url("/api/info"))
        .send()
        .await
        .expect("info")
        .json()
        .await
        .expect("json");
    assert_eq!(
        (v["passphrase"].clone(), v["unlocked"].clone()),
        (false.into(), true.into())
    );
}

#[tokio::test]
async fn the_passphrase_does_not_replace_the_csrf_checks() {
    let s = locked().await;
    // Right passphrase, no X-LanShare header.
    let r = s
        .client
        .post(s.url("/api/mkdir"))
        .header("X-LanShare-Passphrase", PASS)
        .header("content-type", "application/json")
        .body(json!({"path": "d"}).to_string())
        .send()
        .await
        .expect("post");
    assert_eq!(r.status(), 403);
    // Right passphrase, foreign Origin.
    let r = s
        .client
        .post(s.url("/api/mkdir"))
        .header("X-LanShare", "1")
        .header("X-LanShare-Passphrase", PASS)
        .header("Origin", "http://evil.example")
        .header("content-type", "application/json")
        .body(json!({"path": "d"}).to_string())
        .send()
        .await
        .expect("post");
    assert_eq!(r.status(), 403);
    assert!(s.all_files().is_empty());
}

#[tokio::test]
async fn an_unknown_write_route_is_refused_before_routing() {
    let s = locked().await;
    let r = send(&s, reqwest::Method::POST, "/api/nope", None, None).await;
    assert_eq!(r.status(), 401);
}
