//! File download with Range support (via tower-http) and safe inline previews.
//!
//! The file is opened once, from the share handle and without following a
//! symlink ([`crate::confined`]), and tower-http serves that open file. It
//! never sees a path, so there is nothing for a swapped folder to redirect.

use axum::body::Body;
use axum::extract::{RawQuery, Request, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::Response;
use mime_guess::Mime;
use std::fs::Metadata;
use std::future::{Future, Ready, ready};
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::UNIX_EPOCH;
use tokio::io::{AsyncRead, AsyncSeek, ReadBuf};
use tower::ServiceExt;
use tower_http::services::ServeDir;
use tower_http::services::fs::{Backend, File as ServedFile};

use crate::confined;
use crate::error::{AppError, AppResult};
use crate::security::NoDefaultCsp;
use crate::state::AppState;
use crate::util::{content_disposition, parse_query, query_get};

/// Sandbox CSP for downloaded/previewed content: even if a browser decided to
/// render it, it can't run script with our origin.
const SANDBOX_CSP: &str =
    "sandbox; default-src 'none'; img-src 'self'; media-src 'self'; style-src 'unsafe-inline'";

const TEXT_EXTENSIONS: &[&str] = &[
    "txt",
    "md",
    "markdown",
    "log",
    "csv",
    "tsv",
    "json",
    "xml",
    "yaml",
    "yml",
    "toml",
    "ini",
    "cfg",
    "conf",
    "rs",
    "py",
    "js",
    "mjs",
    "ts",
    "tsx",
    "jsx",
    "go",
    "c",
    "h",
    "cpp",
    "hpp",
    "cc",
    "java",
    "kt",
    "swift",
    "rb",
    "php",
    "sh",
    "bash",
    "zsh",
    "ps1",
    "bat",
    "sql",
    "css",
    "scss",
    "html",
    "htm",
    "svg",
    "lua",
    "pl",
    "r",
    "cs",
    "vue",
    "env",
    "gitignore",
    "dockerfile",
];

enum Presentation {
    /// Render inline with the real type.
    Inline(Mime),
    /// Render inline as plain text (active content is downgraded).
    InlineText,
    /// Force a download.
    Attachment(Mime),
}

fn present(name: &str, mime: Mime, want_inline: bool) -> Presentation {
    if !want_inline {
        return Presentation::Attachment(mime);
    }
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    let ty = mime.type_().as_str();
    let essence = mime.essence_str();
    if essence == "image/svg+xml" {
        return Presentation::InlineText;
    }
    if ty == "image" || ty == "video" || ty == "audio" || essence == "application/pdf" {
        return Presentation::Inline(mime);
    }
    if ty == "text"
        || essence == "application/json"
        || essence == "application/xml"
        || essence == "application/javascript"
        || essence == "application/toml"
        || TEXT_EXTENSIONS.contains(&ext.as_str())
    {
        return Presentation::InlineText;
    }
    Presentation::Attachment(mime)
}

/// Whether a `Range` header (if any) may be honoured, given `If-Range`.
///
/// Only an HTTP-date equal to the file's `Last-Modified` (its mtime truncated
/// to whole seconds) matches. We emit no ETag, so an entity-tag never does, and
/// neither does a value we can't parse.
fn if_range_allows_range(headers: &HeaderMap, md: &Metadata) -> bool {
    let Some(validator) = headers.get(header::IF_RANGE) else {
        return true;
    };
    if !headers.contains_key(header::RANGE) {
        return true;
    }
    let Some(since) = validator
        .to_str()
        .ok()
        .and_then(|v| httpdate::parse_http_date(v.trim()).ok())
    else {
        return false;
    };
    let Some(mtime_secs) = md
        .modified()
        .ok()
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
    else {
        return false;
    };
    since
        .duration_since(UNIX_EPOCH)
        .is_ok_and(|d| d.as_secs() == mtime_secs)
}

/// The file for tower-http to serve: already open, whatever path it is asked for.
struct Opened(tokio::fs::File);

impl AsyncRead for Opened {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncSeek for Opened {
    fn start_seek(mut self: Pin<&mut Self>, position: io::SeekFrom) -> io::Result<()> {
        Pin::new(&mut self.0).start_seek(position)
    }

    fn poll_complete(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        Pin::new(&mut self.0).poll_complete(cx)
    }
}

impl ServedFile for Opened {
    type Metadata = Metadata;
    type MetadataFuture<'a> = Pin<Box<dyn Future<Output = io::Result<Metadata>> + Send + 'a>>;

    fn metadata(&self) -> Self::MetadataFuture<'_> {
        Box::pin(self.0.metadata())
    }
}

/// A backend with one file in it. `open` hands it out (once) and `metadata`
/// describes it from the `fstat` taken at open, whatever path is asked for.
#[derive(Clone)]
struct OneFile {
    file: Arc<Mutex<Option<tokio::fs::File>>>,
    md: Metadata,
}

impl Backend for OneFile {
    type File = Opened;
    type Metadata = Metadata;
    type OpenFuture = Ready<io::Result<Opened>>;
    type MetadataFuture = Ready<io::Result<Metadata>>;

    fn open(&self, _path: PathBuf) -> Self::OpenFuture {
        let taken = self.file.lock().ok().and_then(|mut f| f.take());
        ready(
            taken
                .map(Opened)
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound)),
        )
    }

    fn metadata(&self, _path: PathBuf) -> Self::MetadataFuture {
        ready(Ok(self.md.clone()))
    }
}

pub async fn download(
    State(st): State<AppState>,
    RawQuery(q): RawQuery,
    mut req: Request,
) -> AppResult<Response> {
    let pairs = parse_query(q.as_deref());
    let rel = query_get(&pairs, "path")
        .ok_or_else(|| AppError::bad_request("Missing 'path'"))?
        .to_string();
    let want_inline = matches!(query_get(&pairs, "inline"), Some("1" | "true"));
    let share = st.clone();
    let (name, file, md) = tokio::task::spawn_blocking(move || -> AppResult<_> {
        let (found, parent) = confined::resolve_with_parent(&share.share, &rel)?;
        if found.md.is_dir() {
            return Err(AppError::bad_request(
                "That is a folder; download it as a zip instead",
            ));
        }
        // Opening a FIFO or device could block forever.
        if !found.md.is_file() {
            return Err(AppError::bad_request("Not a regular file"));
        }
        let (file, md) = confined::open_file_in(&parent, found.name())?;
        // What was opened, not what the lookup saw a moment ago.
        if !md.is_file() {
            return Err(AppError::bad_request("Not a regular file"));
        }
        Ok((found.name().to_string(), file, md))
    })
    .await??;
    let guessed = mime_guess::from_path(&name).first_or_octet_stream();
    let presentation = present(&name, guessed, want_inline);
    let (mime, disposition, is_pdf) = match presentation {
        Presentation::Inline(m) => {
            let pdf = m.essence_str() == "application/pdf";
            (m, "inline", pdf)
        }
        Presentation::InlineText => (mime_guess::mime::TEXT_PLAIN_UTF_8, "inline", false),
        Presentation::Attachment(m) => (m, "attachment", false),
    };

    // `ServeDir` ignores `If-Range`. If the validator doesn't match the file
    // as it is now, drop `Range` so the client gets the whole file (RFC 9110
    // 13.1.5) instead of a slice of a different version.
    if !if_range_allows_range(req.headers(), &md) {
        req.headers_mut().remove(header::RANGE);
    }

    // A multi-range request (`bytes=0-1,5-6`) is ignored, so the client gets the
    // whole file with 200. RFC 9110 14.2 lets a server ignore `Range`, and 416
    // is for ranges that miss the file. Multipart/byteranges would need a
    // hand-written streaming body and a cap on overlapping ranges, and
    // browsers send single ranges for resume and seeking.
    let backend = OneFile {
        file: Arc::new(Mutex::new(Some(tokio::fs::File::from_std(file)))),
        md,
    };
    let svc = ServeDir::with_backend(".", backend)
        .append_index_html_on_directories(false)
        .redirect_to_trailing_slash(false)
        .with_buf_chunk_size(1 << 20)
        .ignore_multi_range_requests(true);
    // The request's own URI is the API call, not a file name; the backend
    // ignores the name anyway.
    let mut served = Request::new(Body::empty());
    *served.method_mut() = req.method().clone();
    *served.headers_mut() = req.headers().clone();
    *served.uri_mut() = "/file".parse().expect("static uri");
    let res = match svc.oneshot(served).await {
        Ok(r) => r,
        Err(never) => match never {},
    };
    let mut res = res.map(Body::new);
    let status = res.status();
    let h = res.headers_mut();
    if status.is_success()
        && let Ok(v) = HeaderValue::from_str(mime.as_ref())
    {
        h.insert(header::CONTENT_TYPE, v);
    }
    if let Ok(v) = HeaderValue::from_str(&content_disposition(disposition, &name)) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    if is_pdf {
        // Browser PDF viewers refuse to render under a sandbox CSP.
        res.extensions_mut().insert(NoDefaultCsp);
    } else {
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(SANDBOX_CSP),
        );
    }
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    /// Metadata of a temp file whose mtime is `secs` + `nanos` after the epoch.
    fn md_with_mtime(secs: u64, nanos: u32) -> (tempfile::TempDir, Metadata) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("f");
        let f = std::fs::File::create(&path).expect("create");
        f.set_modified(UNIX_EPOCH + Duration::new(secs, nanos))
            .expect("set mtime");
        drop(f);
        let md = std::fs::metadata(&path).expect("metadata");
        (dir, md)
    }

    fn headers(range: bool, if_range: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        if range {
            h.insert(header::RANGE, HeaderValue::from_static("bytes=0-9"));
        }
        if let Some(v) = if_range {
            h.insert(header::IF_RANGE, HeaderValue::from_str(v).expect("value"));
        }
        h
    }

    fn date(secs: u64) -> String {
        httpdate::fmt_http_date(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
    }

    #[test]
    fn if_range_validators() {
        let (_d, md) = md_with_mtime(1_700_000_000, 0);
        let now = date(1_700_000_000);
        // No If-Range, or no Range: nothing to decide.
        assert!(if_range_allows_range(&headers(true, None), &md));
        assert!(if_range_allows_range(&headers(false, Some("\"x\"")), &md));
        // Exact Last-Modified keeps the range.
        assert!(if_range_allows_range(&headers(true, Some(&now)), &md));
        // Older, newer, garbage and entity-tags drop it.
        assert!(!if_range_allows_range(
            &headers(true, Some(&date(1_699_999_999))),
            &md
        ));
        assert!(!if_range_allows_range(
            &headers(true, Some(&date(1_700_000_001))),
            &md
        ));
        assert!(!if_range_allows_range(&headers(true, Some("nope")), &md));
        assert!(!if_range_allows_range(
            &headers(true, Some("\"nope\"")),
            &md
        ));
        assert!(!if_range_allows_range(
            &headers(true, Some("W/\"nope\"")),
            &md
        ));
    }

    #[test]
    fn if_range_ignores_subsecond_mtime() {
        let (_d, md) = md_with_mtime(1_700_000_000, 987_654_321);
        let h = headers(true, Some(&date(1_700_000_000)));
        assert!(if_range_allows_range(&h, &md));
    }

    fn kind(name: &str) -> &'static str {
        let m = mime_guess::from_path(name).first_or_octet_stream();
        match present(name, m, true) {
            Presentation::Inline(_) => "inline",
            Presentation::InlineText => "text",
            Presentation::Attachment(_) => "attachment",
        }
    }

    #[test]
    fn inline_rules() {
        assert_eq!(kind("a.png"), "inline");
        assert_eq!(kind("a.mp4"), "inline");
        assert_eq!(kind("a.mp3"), "inline");
        assert_eq!(kind("a.pdf"), "inline");
        assert_eq!(kind("evil.html"), "text");
        assert_eq!(kind("evil.svg"), "text");
        assert_eq!(kind("evil.xhtml"), "attachment");
        assert_eq!(kind("a.js"), "text");
        assert_eq!(kind("a.rs"), "text");
        assert_eq!(kind("a.zip"), "attachment");
        assert_eq!(kind("a.exe"), "attachment");
    }
}
