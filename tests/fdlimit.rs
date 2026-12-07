//! The real binary raises its open-file soft limit at startup (#118), so a
//! host that opens many idle connections needs far more of them to starve
//! `accept`. Logs go to stdout.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::fs::File;
use std::net::TcpListener;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

struct Server {
    child: Child,
    stdout: std::path::PathBuf,
    _tmp: tempfile::TempDir,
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

/// Start `lanshare -v` from a shell whose soft open-file limit is 256 (the
/// macOS default). Another process may take the port first, so retry.
fn spawn_with_low_limit() -> Server {
    for _ in 0..5 {
        let port = free_port();
        let tmp = tempfile::tempdir().expect("tempdir");
        let stdout = tmp.path().join("stdout.log");
        let child = Command::new("sh")
            .args(["-c", r#"ulimit -S -n 256 && exec "$0" "$@""#])
            .arg(env!("CARGO_BIN_EXE_lanshare"))
            .args(["-v", "--no-qr", "--bind", "127.0.0.1", "--port"])
            .arg(port.to_string())
            .arg("--dir")
            .arg(tmp.path().join("share"))
            .stdout(File::create(&stdout).expect("stdout log"))
            .spawn()
            .expect("spawn lanshare");
        let mut server = Server {
            child,
            stdout,
            _tmp: tmp,
        };
        // The banner is printed only after the port is bound.
        let banner = format!("Open: http://127.0.0.1:{port}/");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if server.child.try_wait().expect("try_wait").is_some() {
                break; // lost the port; try another
            }
            if std::fs::read_to_string(&server.stdout)
                .unwrap_or_default()
                .contains(&banner)
            {
                return server;
            }
            assert!(Instant::now() < deadline, "server did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    panic!("server did not start in 5 attempts");
}

#[test]
fn startup_raises_the_soft_fd_limit() {
    let server = spawn_with_low_limit();
    let log = std::fs::read_to_string(&server.stdout).unwrap_or_default();
    assert!(
        log.contains("open-file limit raised from 256 to "),
        "output was: {log:?}"
    );
}
