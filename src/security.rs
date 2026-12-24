//! Request guard middleware for the LAN threat model:
//! * `Host` allowlist (defeats DNS rebinding),
//! * `X-LanShare: 1` required on mutating methods (defeats cross-site requests:
//!   browsers can't add custom headers cross-origin without a CORS preflight,
//!   and we never answer preflights or send CORS headers),
//! * `Origin`, when present on a mutating request, must match `Host`,
//! * read-only mode,
//! * the optional passphrase (`--passphrase`) for mutating requests,
//! * baseline security headers on every response.

use std::collections::HashSet;
use std::net::{Ipv4Addr, Ipv6Addr};

use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::error::AppError;
use crate::state::AppState;

pub const CSRF_HEADER: &str = "x-lanshare";
pub const PASSPHRASE_HEADER: &str = "x-lanshare-passphrase";

/// Marker placed in response extensions by handlers that must not receive the
/// default restrictive CSP (e.g. inline PDF previews).
#[derive(Clone, Copy)]
pub struct NoDefaultCsp;

const DEFAULT_CSP: &str = "default-src 'none'; frame-ancestors 'none'; sandbox";

/// Build the set of accepted host names (lowercase, no port, no trailing dot).
pub fn build_allowed_hosts(hostname: &str, extra: &[String]) -> HashSet<String> {
    let mut set = HashSet::new();
    set.insert("localhost".to_string());
    let h = normalize_name(hostname);
    if !h.is_empty() {
        let base = h.strip_suffix(".local").unwrap_or(&h).to_string();
        set.insert(format!("{base}.local"));
        set.insert(base);
        set.insert(h);
    }
    for e in extra {
        let n = normalize_name(strip_port(e));
        if !n.is_empty() {
            set.insert(n);
        }
    }
    set
}

fn normalize_name(s: &str) -> String {
    s.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// Strip an optional `:port` from a non-bracketed host.
fn strip_port(host: &str) -> &str {
    match host.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') && p.chars().all(|c| c.is_ascii_digit()) => h,
        _ => host,
    }
}

/// Is this `Host` header value acceptable?
pub fn host_allowed(host: &str, allowed: &HashSet<String>) -> bool {
    let host = host.trim();
    if host.is_empty() {
        return false;
    }
    if let Some(rest) = host.strip_prefix('[') {
        // [v6] or [v6]:port
        let Some((inside, after)) = rest.split_once(']') else {
            return false;
        };
        let port_ok = after.is_empty()
            || after
                .strip_prefix(':')
                .is_some_and(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
        return port_ok && inside.parse::<Ipv6Addr>().is_ok();
    }
    let name = strip_port(host);
    if name.contains(':') {
        return false; // unbracketed IPv6 or garbage
    }
    if name.parse::<Ipv4Addr>().is_ok() {
        return true;
    }
    allowed.contains(&normalize_name(name))
}

fn is_mutating(m: &Method) -> bool {
    matches!(
        *m,
        Method::PUT | Method::POST | Method::DELETE | Method::PATCH
    )
}

/// Does `Origin` (scheme://host[:port]) refer to the same authority as `Host`?
fn origin_matches(origin: &str, host: &str) -> bool {
    let authority = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"));
    match authority {
        Some(a) => a.trim_end_matches('/').eq_ignore_ascii_case(host.trim()),
        None => false,
    }
}

/// Compare two byte strings without stopping at the first difference, so the
/// time taken doesn't reveal how much of a guess was right.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(x ^ y);
    }
    diff == 0
}

/// Does this request carry the server's passphrase? True when none is set.
pub fn unlocked(headers: &axum::http::HeaderMap, st: &AppState) -> bool {
    match &st.passphrase {
        None => true,
        Some(want) => headers
            .get(PASSPHRASE_HEADER)
            .is_some_and(|got| constant_time_eq(got.as_bytes(), want.as_bytes())),
    }
}

/// The early rejections: bad Host, read-only, missing `X-LanShare`, bad Origin,
/// missing passphrase.
fn reject(req: &Request, st: &AppState) -> Option<AppError> {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !host_allowed(host, &st.allowed_hosts) {
        return Some(AppError::forbidden(
            "Host not allowed. Open LanShare by IP address or start it with --allow-host <name>.",
        ));
    }

    if is_mutating(req.method()) {
        if st.read_only {
            return Some(AppError::forbidden("The server is in read-only mode"));
        }
        let csrf_ok = req
            .headers()
            .get(CSRF_HEADER)
            .is_some_and(|v| v.as_bytes() == b"1");
        if !csrf_ok {
            return Some(AppError::forbidden("Missing X-LanShare header"));
        }
        if let Some(origin) = req.headers().get(header::ORIGIN) {
            let ok = origin.to_str().is_ok_and(|o| origin_matches(o, host));
            if !ok {
                return Some(AppError::forbidden("Cross-origin request rejected"));
            }
        }
        if !unlocked(req.headers(), st) {
            return Some(AppError::unauthorized(
                "A passphrase is needed to change files",
            ));
        }
    }
    None
}

fn add_security_headers(res: &mut Response) {
    let skip_csp = res.extensions().get::<NoDefaultCsp>().is_some();
    let h = res.headers_mut();
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    if !skip_csp && !h.contains_key(header::CONTENT_SECURITY_POLICY) {
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(DEFAULT_CSP),
        );
    }
}

pub async fn guard(State(st): State<AppState>, req: Request, next: Next) -> Response {
    // Rejections take the same header path as handler responses.
    let mut res = match reject(&req, &st) {
        Some(err) => err.into_response(),
        None => next.run(req).await,
    };
    add_security_headers(&mut res);
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        let allowed = build_allowed_hosts("My-Mac.local", &["nas.lan".into(), "Box:8080".into()]);
        for ok in [
            "192.168.1.5:8080",
            "10.0.0.1",
            "127.0.0.1:8080",
            "[::1]:8080",
            "[fe80::1]",
            "localhost:8080",
            "LOCALHOST",
            "my-mac.local:8080",
            "my-mac:8080",
            "My-Mac.local.",
            "nas.lan",
            "box",
        ] {
            assert!(host_allowed(ok, &allowed), "{ok}");
        }
        for bad in [
            "",
            "evil.example",
            "evil.example:8080",
            "192.168.1.5.evil.com",
            "my-mac.local.evil.com",
            "localhost.evil.com",
            "::1",
            "[::1",
            "[::1]x",
            "[not-ip]:80",
            "1.2.3.4:80:80",
        ] {
            assert!(!host_allowed(bad, &allowed), "{bad}");
        }
    }

    #[test]
    fn constant_time_eq_compares_whole_values() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"family pass", b"family pass"));
        assert!(!constant_time_eq(b"family pass", b"family pasS"));
        assert!(!constant_time_eq(b"family pass", b"family pas"));
        assert!(!constant_time_eq(b"family pas", b"family pass"));
        assert!(!constant_time_eq(b"", b"x"));
    }

    #[test]
    fn origins() {
        assert!(origin_matches(
            "http://192.168.1.5:8080",
            "192.168.1.5:8080"
        ));
        assert!(origin_matches("http://LOCALHOST:8080", "localhost:8080"));
        assert!(!origin_matches("http://evil.com", "192.168.1.5:8080"));
        assert!(!origin_matches("null", "192.168.1.5:8080"));
        assert!(!origin_matches(
            "http://192.168.1.5:8081",
            "192.168.1.5:8080"
        ));
    }
}
