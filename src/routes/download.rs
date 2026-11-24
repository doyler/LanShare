//! File download with Range support (via tower-http's ServeFile) and safe
//! inline previews.

use axum::body::Body;
use axum::extract::{RawQuery, Request, State};
use axum::http::{HeaderValue, header};
use axum::response::Response;
use mime_guess::Mime;
use tower::ServiceExt;
use tower_http::services::ServeFile;

use crate::error::{AppError, AppResult};
use crate::paths;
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

pub async fn download(
    State(st): State<AppState>,
    RawQuery(q): RawQuery,
    req: Request,
) -> AppResult<Response> {
    let pairs = parse_query(q.as_deref());
    let rel = query_get(&pairs, "path")
        .ok_or_else(|| AppError::bad_request("Missing 'path'"))?
        .to_string();
    let want_inline = matches!(query_get(&pairs, "inline"), Some("1" | "true"));
    let sp = paths::resolve_existing_async(st.root.clone(), rel).await?;
    let md = tokio::fs::metadata(&sp.abs).await?;
    if md.is_dir() {
        return Err(AppError::bad_request(
            "That is a folder; download it as a zip instead",
        ));
    }
    let name = sp.name().to_string();
    let guessed = mime_guess::from_path(&sp.abs).first_or_octet_stream();
    let presentation = present(&name, guessed, want_inline);
    let (mime, disposition, is_pdf) = match presentation {
        Presentation::Inline(m) => {
            let pdf = m.essence_str() == "application/pdf";
            (m, "inline", pdf)
        }
        Presentation::InlineText => (mime_guess::mime::TEXT_PLAIN_UTF_8, "inline", false),
        Presentation::Attachment(m) => (m, "attachment", false),
    };

    let svc = ServeFile::new_with_mime(&sp.abs, &mime).with_buf_chunk_size(1 << 20);
    let res = match svc.oneshot(req).await {
        Ok(r) => r,
        Err(never) => match never {},
    };
    let mut res = res.map(Body::new);
    let h = res.headers_mut();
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
