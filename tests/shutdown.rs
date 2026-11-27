//! Stopping the real binary with SIGINT / SIGTERM mid-upload must remove the
//! in-flight `.lanshare-partial` files before the process exits, and open SSE
//! streams must not hold shutdown open.

#![cfg(unix)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Server {
    child: Child,
    port: u16,
    _tmp: tempfile::TempDir,
    share: std::path::PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind");
    l.local_addr().expect("addr").port()
}

fn spawn_server() -> Server {
    let tmp = tempfile::tempdir().expect("tempdir");
    let share = tmp.path().join("share");
    let port = free_port();
    let child = Command::new(env!("CARGO_BIN_EXE_lanshare"))
        .args([
            "--bind",
            "127.0.0.1",
            "--no-qr",
            "--port",
            &port.to_string(),
        ])
        .arg("--dir")
        .arg(&share)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn lanshare");
    let server = Server {
        child,
        port,
        _tmp: tmp,
        share,
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < deadline, "server did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    server
}

fn partials(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.to_string_lossy().ends_with(".lanshare-partial") {
                out.push(p.to_string_lossy().into_owned());
            }
        }
    }
    out
}

/// Start an upload that sends half its body and then stalls.
fn start_stalled_upload(s: &Server, name: &str) -> TcpStream {
    let mut c = TcpStream::connect(("127.0.0.1", s.port)).expect("connect");
    let head = format!(
        "PUT /api/upload?path={name} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-LanShare: 1\r\n\
         Content-Length: 1000000\r\nConnection: close\r\n\r\n"
    );
    c.write_all(head.as_bytes()).expect("head");
    c.write_all(&[b'x'; 4096]).expect("body");
    c
}

fn wait_for_partials(s: &Server, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while partials(&s.share).len() < n {
        assert!(Instant::now() < deadline, "partial file never appeared");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Wait for the child to exit; returns how long it took.
fn wait_exit(s: &mut Server, limit: Duration) -> Duration {
    let start = Instant::now();
    loop {
        if let Some(status) = s.child.try_wait().expect("try_wait") {
            assert!(status.success(), "exited with {status}");
            return start.elapsed();
        }
        assert!(start.elapsed() < limit, "did not exit within {limit:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn upload_then_signal(sig: libc::c_int) {
    let mut s = spawn_server();
    let _a = start_stalled_upload(&s, "a.bin");
    let _b = start_stalled_upload(&s, "sub%2Fb.bin");
    wait_for_partials(&s, 2);
    // SAFETY: plain kill(2) on our own child process.
    assert_eq!(unsafe { libc::kill(s.child.id() as libc::pid_t, sig) }, 0);
    wait_exit(&mut s, Duration::from_secs(5));
    // Checked once, right after exit: no polling, no retry.
    assert_eq!(partials(&s.share), Vec::<String>::new());
}

#[test]
fn sigterm_mid_upload_removes_partials() {
    upload_then_signal(libc::SIGTERM);
}

#[test]
fn sigint_mid_upload_removes_partials() {
    upload_then_signal(libc::SIGINT);
}

#[test]
fn open_event_stream_does_not_block_shutdown() {
    let mut s = spawn_server();
    let mut sse = TcpStream::connect(("127.0.0.1", s.port)).expect("connect");
    sse.write_all(b"GET /api/events?path= HTTP/1.1\r\nHost: 127.0.0.1\r\nX-LanShare: 1\r\n\r\n")
        .expect("sse request");
    // Wait for the `ready` event so the stream is really open.
    sse.set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    let mut buf = [0u8; 512];
    let n = sse.read(&mut buf).expect("sse read");
    assert!(String::from_utf8_lossy(&buf[..n]).contains("200"));
    // SAFETY: plain kill(2) on our own child process.
    assert_eq!(
        unsafe { libc::kill(s.child.id() as libc::pid_t, libc::SIGTERM) },
        0
    );
    let took = wait_exit(&mut s, Duration::from_secs(5));
    assert!(took < Duration::from_secs(3), "took {took:?}");
}
