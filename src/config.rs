use std::net::IpAddr;
use std::path::PathBuf;

use clap::Parser;

/// LanShare — a fast, simple LAN file-sharing server.
#[derive(Debug, Clone, Parser)]
#[command(name = "lanshare", display_name = "LanShare", version = concat!("v", env!("CARGO_PKG_VERSION")), about)]
pub struct Args {
    /// Directory to share (created if missing).
    #[arg(long, default_value = "./shared")]
    pub dir: PathBuf,

    /// TCP port to listen on.
    #[arg(long, default_value_t = 8080)]
    pub port: u16,

    /// Address to bind to.
    #[arg(long, default_value = "0.0.0.0")]
    pub bind: IpAddr,

    /// Disable all modifying operations (upload, mkdir, rename, delete).
    #[arg(long)]
    pub read_only: bool,

    /// Require this passphrase for every change (upload, new folder, rename,
    /// delete, edit). Browsing and downloading stay open. A guard against
    /// mistakes, not security: it crosses the network in plain text. Prefer the
    /// environment variable, which keeps it out of the process list.
    #[arg(
        long,
        value_name = "TEXT",
        env = "LANSHARE_PASSPHRASE",
        hide_env_values = true,
        conflicts_with = "read_only",
        value_parser = parse_passphrase
    )]
    pub passphrase: Option<String>,

    /// Days a deleted item stays in the trash before it is purged. 0 turns the
    /// trash off: deletes are permanent, and nothing is purged. Items already
    /// in the trash stay until restored or deleted from the Trash view.
    #[arg(long, value_name = "DAYS", default_value_t = 30)]
    pub trash_days: u32,

    /// Maximum size of a single uploaded file, e.g. 500M, 10G (binary units).
    #[arg(long, value_parser = parse_size)]
    pub max_upload: Option<u64>,

    /// Additional Host header value to accept (repeatable), e.g. nas.lan
    #[arg(long = "allow-host", value_name = "NAME")]
    pub allow_host: Vec<String>,

    /// Folder name the web UI skips when a folder is dropped or picked
    /// (repeatable), e.g. dist. Adds to the defaults; API uploads are never
    /// filtered.
    #[arg(long = "ignore", value_name = "NAME", value_parser = parse_ignore_name)]
    pub ignore: Vec<String>,

    /// Don't skip the default folders (node_modules, .venv, __pycache__, .git)
    /// on a folder drop or pick; only the names given with --ignore apply.
    #[arg(long)]
    pub no_default_ignore: bool,

    /// Don't print a QR code of the primary URL on startup.
    #[arg(long)]
    pub no_qr: bool,

    /// Log every request-level event (uploads, deletes, …), not just warnings.
    /// Other crates (notify, hyper, …) stay at warnings and above.
    #[arg(short, long)]
    pub verbose: bool,
}

/// Folder names the web UI skips by default when a folder is dropped or picked.
pub const DEFAULT_IGNORE_NAMES: [&str; 4] = ["node_modules", ".venv", "__pycache__", ".git"];

/// Validate one `--ignore` value: an exact single path component, not a glob
/// or a path.
pub fn parse_ignore_name(s: &str) -> Result<String, String> {
    if s.is_empty() || s == "." || s == ".." {
        return Err(format!("'{s}' is not a folder name (example: dist)"));
    }
    if s.contains('/') || s.contains('\\') {
        return Err(format!(
            "'{s}' is not a folder name: use a single name such as 'dist', not a path"
        ));
    }
    Ok(s.to_string())
}

/// Validate `--passphrase`. It travels in an HTTP header, so it must be
/// printable ASCII, and an HTTP client trims the ends of a header value, so it
/// can't start or end with a space. The message never repeats the value.
pub fn parse_passphrase(s: &str) -> Result<String, String> {
    if s.is_empty() {
        return Err("the passphrase can't be empty".to_string());
    }
    if !s.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        return Err("the passphrase may only use printable ASCII characters".to_string());
    }
    if s.starts_with(' ') || s.ends_with(' ') {
        return Err("the passphrase can't start or end with a space".to_string());
    }
    Ok(s.to_string())
}

/// The ignore list the server serves: the defaults (unless disabled) followed
/// by the extra names, without duplicates.
pub fn resolve_ignore(extra: &[String], no_default: bool) -> Vec<String> {
    let defaults = if no_default {
        &[][..]
    } else {
        &DEFAULT_IGNORE_NAMES[..]
    };
    let mut out: Vec<String> = Vec::new();
    for name in defaults
        .iter()
        .copied()
        .chain(extra.iter().map(String::as_str))
    {
        if !out.iter().any(|n| n == name) {
            out.push(name.to_string());
        }
    }
    out
}

/// Parse a human size such as `1024`, `500K`, `10M`, `1.5G`, `2T`, `10GiB`, `10GB`.
/// Units are binary (1K = 1024).
pub fn parse_size(s: &str) -> Result<u64, String> {
    let t = s.trim();
    let split = t
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(t.len());
    let (num, unit) = t.split_at(split);
    let num: f64 = num
        .parse()
        .map_err(|_| format!("invalid size '{s}' (examples: 500M, 10G)"))?;
    let unit = unit.trim().to_ascii_uppercase();
    let unit = unit
        .strip_suffix("IB")
        .or_else(|| unit.strip_suffix('B'))
        .unwrap_or(&unit);
    let mult: u64 = match unit {
        "" => 1,
        "K" => 1 << 10,
        "M" => 1 << 20,
        "G" => 1 << 30,
        "T" => 1 << 40,
        _ => return Err(format!("unknown size unit in '{s}' (use K, M, G or T)")),
    };
    let v = num * mult as f64;
    if !v.is_finite() || v < 1.0 || v > u64::MAX as f64 {
        return Err(format!("size out of range: '{s}'"));
    }
    Ok(v as u64)
}

#[cfg(test)]
mod tests {
    use super::{Args, parse_ignore_name, parse_passphrase, parse_size, resolve_ignore};
    use clap::Parser;

    #[test]
    fn sizes() {
        assert_eq!(parse_size("1024"), Ok(1024));
        assert_eq!(parse_size("1K"), Ok(1024));
        assert_eq!(parse_size("10M"), Ok(10 << 20));
        assert_eq!(parse_size("10mb"), Ok(10 << 20));
        assert_eq!(parse_size("2GiB"), Ok(2 << 30));
        assert_eq!(parse_size("1.5G"), Ok(3 << 29));
        assert!(parse_size("abc").is_err());
        assert!(parse_size("10X").is_err());
        assert!(parse_size("0").is_err());
    }

    #[test]
    fn ignore_names_are_single_components() {
        assert_eq!(parse_ignore_name("dist"), Ok("dist".to_string()));
        assert_eq!(parse_ignore_name(".cache"), Ok(".cache".to_string()));
        for bad in ["", ".", "..", "a/b", "a\\b", "/dist", "dist/"] {
            assert!(
                parse_ignore_name(bad).is_err(),
                "{bad:?} should be rejected"
            );
        }
        let err = Args::try_parse_from(["lanshare", "--ignore", "a/b"]).unwrap_err();
        assert!(err.to_string().contains("not a folder name"), "{err}");
    }

    #[test]
    fn ignore_list_resolution() {
        let defaults = ["node_modules", ".venv", "__pycache__", ".git"];
        assert_eq!(resolve_ignore(&[], false), defaults);
        let args =
            Args::try_parse_from(["lanshare", "--ignore", "dist", "--ignore", "build"]).unwrap();
        let mut want = defaults.to_vec();
        want.extend(["dist", "build"]);
        assert_eq!(resolve_ignore(&args.ignore, args.no_default_ignore), want);
        // a default repeated by --ignore is not listed twice
        let dup = vec![".git".to_string(), "dist".to_string()];
        assert_eq!(resolve_ignore(&dup, false).len(), 5);
        // --no-default-ignore leaves only the named folders
        let args =
            Args::try_parse_from(["lanshare", "--no-default-ignore", "--ignore", "dist"]).unwrap();
        assert!(args.no_default_ignore);
        assert_eq!(
            resolve_ignore(&args.ignore, args.no_default_ignore),
            ["dist"]
        );
        assert!(resolve_ignore(&[], true).is_empty());
    }

    #[test]
    fn passphrase_must_be_header_safe() {
        assert_eq!(
            parse_passphrase("correct horse"),
            Ok("correct horse".into())
        );
        assert_eq!(parse_passphrase("p@ss~word!"), Ok("p@ss~word!".into()));
        for bad in [
            "",
            " lead",
            "trail ",
            "tab\there",
            "caf\u{e9}",
            "line\nbreak",
        ] {
            assert!(parse_passphrase(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn passphrase_flag_conflicts_with_read_only() {
        let ok = Args::try_parse_from(["lanshare", "--passphrase", "family"]).unwrap();
        assert_eq!(ok.passphrase.as_deref(), Some("family"));
        let err = Args::try_parse_from(["lanshare", "--passphrase", "family", "--read-only"])
            .unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
        let err = Args::try_parse_from(["lanshare", "--passphrase", "caf\u{e9}"]).unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::ValueValidation);
    }
}
