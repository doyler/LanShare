use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::process::ExitCode;

use clap::Parser;
use lanshare::config::{Args, resolve_ignore};
use lanshare::linger::LingerListener;
use lanshare::state::AppState;
use lanshare::{ServerConfig, build_app, trash, util};

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("error: {msg}");
    ExitCode::FAILURE
}

/// How many probe names to try before giving up on `AlreadyExists`.
const PROBE_ATTEMPTS: u32 = 8;

/// Verify we can create and remove a file in the share directory.
fn check_writable(dir: &Path) -> std::io::Result<()> {
    use std::hash::{BuildHasher, RandomState};
    let pid = std::process::id();
    probe_writable(dir, |attempt| {
        let random = RandomState::new().hash_one((pid, attempt));
        format!(".lanshare-write-test-{random:016x}")
    })
}

/// Create, then remove, a file named by `name_for_attempt` in `dir`.
///
/// The file is opened with `create_new` (`O_EXCL`), which fails on any
/// existing path and never follows a symlink at the final component. Someone
/// who can write into the share therefore can't plant a link at the probe name
/// to get an outside file truncated. A taken name is retried with the next one.
fn probe_writable(
    dir: &Path,
    mut name_for_attempt: impl FnMut(u32) -> String,
) -> std::io::Result<()> {
    let mut attempt = 0;
    loop {
        let probe = dir.join(name_for_attempt(attempt));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
        {
            Ok(file) => {
                drop(file);
                // `remove_file` doesn't follow links, so only the open mattered.
                return std::fs::remove_file(&probe);
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists && attempt + 1 < PROBE_ATTEMPTS => {
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Every non-loopback IPv4 address of this machine (no network access needed).
/// Purge the trash once now and then every hour, until shutdown.
fn spawn_trash_purge(state: &AppState, days: u32) {
    let state = state.clone();
    tokio::spawn(async move {
        let mut shutdown = state.shutdown_rx();
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                _ = shutdown.wait_for(|down| *down) => return,
            }
            let Ok(share) = state.share.try_clone() else {
                tracing::warn!("skipping the trash purge: cannot open the share");
                continue;
            };
            match tokio::task::spawn_blocking(move || trash::purge_now(&share, days)).await {
                Ok(0) => {}
                Ok(n) => tracing::info!("purged {n} item(s) from the trash"),
                Err(e) => tracing::warn!("the trash purge failed: {e}"),
            }
        }
    });
}

fn lan_ipv4s() -> Vec<Ipv4Addr> {
    let mut ips: Vec<Ipv4Addr> = local_ip_address::list_afinet_netifas()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(_, ip)| match ip {
            IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_unspecified() => Some(v4),
            _ => None,
        })
        .collect();
    ips.sort();
    ips.dedup();
    // Most likely home-LAN addresses first.
    ips.sort_by_key(|ip| {
        let o = ip.octets();
        match o {
            [192, 168, ..] => 0,
            [10, ..] => 1,
            [172, b, ..] if (16..=31).contains(&b) => 2,
            [169, 254, ..] => 4,
            _ => 3,
        }
    });
    ips
}

fn print_qr(url: &str) {
    use qrcode::render::unicode::Dense1x2;
    if let Ok(code) = qrcode::QrCode::new(url.as_bytes()) {
        let s = code
            .render::<Dense1x2>()
            .dark_color(Dense1x2::Light)
            .light_color(Dense1x2::Dark)
            .quiet_zone(true)
            .build();
        println!("{s}");
    }
}

/// How long open connections may delay exit after SIGINT / SIGTERM.
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// Resolves on Ctrl+C (SIGINT) or, on Unix, SIGTERM.
async fn wait_for_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();
    lanshare::logging::init(args.verbose);
    lanshare::fdlimit::raise_nofile_limit();

    if let Err(e) = std::fs::create_dir_all(&args.dir) {
        return fail(format!(
            "cannot create share directory {}: {e}",
            args.dir.display()
        ));
    }
    if !args.dir.is_dir() {
        return fail(format!("{} is not a directory", args.dir.display()));
    }
    if !args.read_only
        && let Err(e) = check_writable(&args.dir)
    {
        return fail(format!(
            "share directory {} is not writable: {e}\n       (use --read-only to share it without uploads)",
            args.dir.display()
        ));
    }

    let cfg = ServerConfig {
        root: args.dir.clone(),
        read_only: args.read_only,
        passphrase: args.passphrase.clone(),
        max_upload: args.max_upload,
        trash_days: args.trash_days,
        allow_hosts: args.allow_host.clone(),
        ignore_names: resolve_ignore(&args.ignore, args.no_default_ignore),
        watch: true,
    };
    let (app, state) = match build_app(cfg) {
        Ok(v) => v,
        Err(e) => return fail(format!("cannot open share directory: {e}")),
    };

    let addr = SocketAddr::new(args.bind, args.port);
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) if e.kind() == ErrorKind::AddrInUse => {
            return fail(format!(
                "port {} is already in use on {}. Stop the other program or pick another port, e.g. --port {}",
                args.port,
                args.bind,
                args.port.wrapping_add(1).max(1024)
            ));
        }
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            return fail(format!(
                "permission denied binding to {addr} (ports below 1024 usually need elevated privileges)"
            ));
        }
        Err(e) => return fail(format!("cannot listen on {addr}: {e}")),
    };

    // Clean up partial files left behind by a previous crash.
    if !args.read_only {
        let started = state.started;
        match state.share.try_clone() {
            Ok(share) => {
                tokio::task::spawn_blocking(move || {
                    let n = util::sweep_partials(&share, started);
                    if n > 0 {
                        tracing::info!("removed {n} stale partial upload(s)");
                    }
                });
            }
            Err(e) => tracing::warn!("skipping the stale partial sweep: {e}"),
        }
    }

    // Empty the trash of anything past its time: now, then every hour.
    if !args.read_only && args.trash_days > 0 {
        spawn_trash_purge(&state, args.trash_days);
    }

    println!();
    println!(
        "  LanShare v{} — sharing {}{}",
        env!("CARGO_PKG_VERSION"),
        state.root.display(),
        if args.read_only { " (read-only)" } else { "" }
    );
    if let Some(max) = args.max_upload {
        println!("  Upload limit: {max} bytes per file");
    }
    if state.passphrase.is_some() {
        println!("  Changes need the passphrase (browsing and downloads stay open)");
    }
    println!();
    let mut urls: Vec<String> = Vec::new();
    match args.bind {
        IpAddr::V4(v4) if v4.is_unspecified() => {
            for ip in lan_ipv4s() {
                urls.push(format!("http://{ip}:{}/", args.port));
            }
            println!("  Open on any device on your network:");
            for u in &urls {
                println!("    {u}");
            }
            println!("    http://localhost:{}/  (this computer)", args.port);
        }
        IpAddr::V6(v6) if v6.is_unspecified() => {
            for ip in lan_ipv4s() {
                urls.push(format!("http://{ip}:{}/", args.port));
            }
            println!("  Open on any device on your network:");
            for u in &urls {
                println!("    {u}");
            }
        }
        ip => {
            let u = match ip {
                IpAddr::V6(v6) => format!("http://[{v6}]:{}/", args.port),
                IpAddr::V4(v4) => format!("http://{v4}:{}/", args.port),
            };
            println!("  Open: {u}");
            urls.push(u);
        }
    }
    if urls.is_empty() {
        println!("  (no LAN network interface found — only reachable from this computer)");
    }
    println!();
    if !args.no_qr
        && let Some(primary) = urls.first()
    {
        println!("  Scan to open {primary}");
        print_qr(primary);
    }

    // On a signal: tell uploads and event streams to stop (they delete their
    // partial files), let axum finish the connections, and give up after
    // `SHUTDOWN_GRACE` so a stuck client can't keep the process alive.
    let (signalled_tx, signalled_rx) = tokio::sync::oneshot::channel::<()>();
    let shutdown_state = state.clone();
    let server = axum::serve(LingerListener::new(listener), app.into_make_service())
        .with_graceful_shutdown(async move {
            wait_for_signal().await;
            println!("\nShutting down.");
            shutdown_state.begin_shutdown();
            let _ = signalled_tx.send(());
        });
    tokio::select! {
        r = server => {
            if let Err(e) = r {
                return fail(format!("server error: {e}"));
            }
        }
        _ = async {
            let _ = signalled_rx.await;
            tokio::time::sleep(SHUTDOWN_GRACE).await;
        } => {
            tracing::warn!("some connections did not close in time; exiting anyway");
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe_files(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".lanshare-write-test-"))
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn probe_does_not_follow_planted_symlink() {
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("important.db");
        std::fs::write(&victim, b"precious").unwrap();

        let share = tempfile::tempdir().unwrap();
        let planted = share.path().join(".lanshare-write-test-planted");
        std::os::unix::fs::symlink(&victim, &planted).unwrap();

        let r = probe_writable(share.path(), |attempt| match attempt {
            0 => ".lanshare-write-test-planted".to_string(),
            n => format!(".lanshare-write-test-fresh{n}"),
        });

        assert!(r.is_ok(), "{r:?}");
        assert_eq!(std::fs::read(&victim).unwrap(), b"precious");
        assert!(planted.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(probe_files(share.path()), [".lanshare-write-test-planted"]);
    }

    #[test]
    fn probe_gives_up_when_every_name_is_taken() {
        let share = tempfile::tempdir().unwrap();
        let taken = share.path().join(".lanshare-write-test-taken");
        std::fs::write(&taken, b"keep").unwrap();

        let mut tries = 0;
        let r = probe_writable(share.path(), |_| {
            tries += 1;
            ".lanshare-write-test-taken".to_string()
        });

        assert_eq!(r.unwrap_err().kind(), ErrorKind::AlreadyExists);
        assert_eq!(tries, PROBE_ATTEMPTS);
        assert_eq!(std::fs::read(&taken).unwrap(), b"keep");
    }

    #[test]
    fn check_writable_leaves_no_probe_behind() {
        let share = tempfile::tempdir().unwrap();
        check_writable(share.path()).unwrap();
        assert!(probe_files(share.path()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn unwritable_dir_is_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let share = tempfile::tempdir().unwrap();
        std::fs::set_permissions(share.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let r = check_writable(share.path());
        // Restore so the temp dir can be cleaned up.
        std::fs::set_permissions(share.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        // Root ignores the mode bits.
        if r.is_ok() {
            return;
        }
        assert_eq!(r.unwrap_err().kind(), ErrorKind::PermissionDenied);
    }
}
