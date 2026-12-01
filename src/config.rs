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

    /// Maximum size of a single uploaded file, e.g. 500M, 10G (binary units).
    #[arg(long, value_parser = parse_size)]
    pub max_upload: Option<u64>,

    /// Additional Host header value to accept (repeatable), e.g. nas.lan
    #[arg(long = "allow-host", value_name = "NAME")]
    pub allow_host: Vec<String>,

    /// Don't print a QR code of the primary URL on startup.
    #[arg(long)]
    pub no_qr: bool,

    /// Log every request-level event (uploads, deletes, …), not just warnings.
    /// Other crates (notify, hyper, …) stay at warnings and above.
    #[arg(short, long)]
    pub verbose: bool,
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
    use super::parse_size;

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
}
