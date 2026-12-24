#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use lanshare::linger::LingerListener;
use lanshare::{ServerConfig, build_app};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub struct TestServer {
    pub base: String,
    pub addr: SocketAddr,
    /// Canonical share root.
    pub root: PathBuf,
    /// Parent of the share root (for "outside the root" checks).
    pub outside: PathBuf,
    pub client: reqwest::Client,
    pub state: lanshare::state::AppState,
    _tmp: tempfile::TempDir,
}

#[derive(Default)]
pub struct Opts {
    pub read_only: bool,
    /// `--passphrase`.
    pub passphrase: Option<String>,
    pub max_upload: Option<u64>,
    /// `--trash-days`; the server default (30) when `None`.
    pub trash_days: Option<u32>,
    /// Extra `--allow-host` values.
    pub allow_hosts: Vec<String>,
    /// Resolved ignore list served in `/api/info`.
    pub ignore_names: Vec<String>,
    /// Run the real filesystem watcher (off by default: it is slow to
    /// register and makes event timing depend on the OS).
    pub watch: bool,
}

pub async fn start() -> TestServer {
    start_with(Opts::default()).await
}

pub async fn start_with(opts: Opts) -> TestServer {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("share");
    std::fs::create_dir_all(&root).expect("mkdir");
    let (app, state) = build_app(ServerConfig {
        root,
        read_only: opts.read_only,
        passphrase: opts.passphrase,
        max_upload: opts.max_upload,
        trash_days: opts.trash_days.unwrap_or(30),
        allow_hosts: opts.allow_hosts,
        ignore_names: opts.ignore_names,
        watch: opts.watch,
    })
    .expect("build app");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(LingerListener::new(listener), app.into_make_service()).await;
    });
    let root = state.root.clone();
    let outside = root.parent().expect("parent").to_path_buf();
    TestServer {
        base: format!("http://{addr}"),
        addr,
        root,
        outside,
        client: reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("client"),
        state,
        _tmp: tmp,
    }
}

/// URL-encode a query value exactly once.
pub fn enc(s: &str) -> String {
    form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

impl TestServer {
    /// Filesystem path of a `/`-separated relative path under the share root.
    /// Joins component by component: on Windows the canonical root is a
    /// verbatim `\\?\` path, where `/` is not a separator.
    pub fn path(&self, rel: &str) -> PathBuf {
        rel.split('/')
            .filter(|c| !c.is_empty())
            .fold(self.root.clone(), |acc, c| acc.join(c))
    }

    pub fn url(&self, path_and_query: &str) -> String {
        format!("{}{}", self.base, path_and_query)
    }

    pub async fn upload(&self, path: &str, conflict: &str, data: Vec<u8>) -> reqwest::Response {
        self.client
            .put(self.url(&format!(
                "/api/upload?path={}&conflict={conflict}",
                enc(path)
            )))
            .header("X-LanShare", "1")
            .body(data)
            .send()
            .await
            .expect("upload request")
    }

    pub async fn download(&self, path: &str) -> reqwest::Response {
        self.client
            .get(self.url(&format!("/api/download?path={}", enc(path))))
            .send()
            .await
            .expect("download request")
    }

    pub async fn list(&self, path: &str) -> serde_json::Value {
        self.client
            .get(self.url(&format!("/api/list?path={}", enc(path))))
            .send()
            .await
            .expect("list")
            .json()
            .await
            .expect("json")
    }

    pub async fn post_json(&self, endpoint: &str, body: serde_json::Value) -> reqwest::Response {
        self.client
            .post(self.url(endpoint))
            .header("X-LanShare", "1")
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .expect("post")
    }

    pub async fn delete(&self, path: &str) -> reqwest::Response {
        self.client
            .delete(self.url(&format!("/api/item?path={}", enc(path))))
            .header("X-LanShare", "1")
            .send()
            .await
            .expect("delete")
    }

    /// The `entries` of `GET /api/trash`.
    pub async fn trash_entries(&self) -> Vec<serde_json::Value> {
        let r = self
            .client
            .get(self.url("/api/trash"))
            .send()
            .await
            .expect("trash list");
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = r.json().await.expect("json");
        v["entries"].as_array().expect("entries").clone()
    }

    /// `DELETE /api/item` that answers with the trash id (the delete must
    /// have been moved to the trash).
    pub async fn trash(&self, path: &str) -> String {
        let r = self.delete(path).await;
        assert_eq!(r.status(), 200);
        let v: serde_json::Value = r.json().await.expect("json");
        v["trash"].as_str().expect("trash id").to_string()
    }

    pub async fn restore(&self, id: &str) -> reqwest::Response {
        self.post_json("/api/trash/restore", serde_json::json!({ "id": id }))
            .await
    }

    pub async fn trash_remove(&self, id: &str) -> reqwest::Response {
        self.client
            .delete(self.url(&format!("/api/trash/item?id={}", enc(id))))
            .header("X-LanShare", "1")
            .send()
            .await
            .expect("trash remove")
    }

    /// Send a raw HTTP/1.1 request and return (status code, full response text).
    pub async fn raw(&self, request: &str) -> (u16, String) {
        let mut s = TcpStream::connect(self.addr).await.expect("connect");
        s.write_all(request.as_bytes()).await.expect("write");
        let mut buf = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut buf)).await;
        let text = String::from_utf8_lossy(&buf).to_string();
        let code = text
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        (code, text)
    }

    /// All file names (recursively) under the share root, including hidden ones,
    /// as `/`-separated relative paths on every platform. The trash folder is
    /// left out: what a delete moved there is not "in the share" any more.
    pub fn all_files(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![self.root.clone()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).expect("read_dir").flatten() {
                let p = e.path();
                if p == self.root.join(lanshare::paths::TRASH_DIR) {
                    continue;
                }
                if p.is_dir() {
                    stack.push(p);
                } else {
                    out.push(
                        p.strip_prefix(&self.root)
                            .expect("prefix")
                            .to_string_lossy()
                            .replace('\\', "/"),
                    );
                }
            }
        }
        out.sort();
        out
    }
}

/// Deterministic pseudo-random bytes.
pub fn random_bytes(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut v = Vec::with_capacity(len);
    while v.len() < len {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.extend_from_slice(&x.to_le_bytes());
    }
    v.truncate(len);
    v
}
