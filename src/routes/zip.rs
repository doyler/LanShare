//! `GET /api/zip?path=a&path=b…` — streamed zip of folders and/or files.

use std::collections::HashSet;

use axum::body::Body;
use axum::extract::{RawQuery, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};

use crate::confined;
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use crate::util::{content_disposition, now_secs, parse_query, query_all, timestamp_compact};
use crate::walk;
use crate::zip_stream::{ROOT_ZIP_DIR, archive_len, collect_entries, stream_archive};

const MAX_ITEMS: usize = 10_000;

pub async fn zip(State(st): State<AppState>, RawQuery(q): RawQuery) -> AppResult<Response> {
    let pairs = parse_query(q.as_deref());
    let rels: Vec<String> = query_all(&pairs, "path")
        .into_iter()
        .map(str::to_string)
        .collect();
    if rels.is_empty() {
        return Err(AppError::bad_request("Missing 'path'"));
    }
    if rels.len() > MAX_ITEMS {
        return Err(AppError::bad_request("Too many items selected"));
    }
    let share = st.clone();
    let (archive_name, entries) = walk::run(&st, move |cancel| -> AppResult<_> {
        // The same string always resolves to the same item. The archive name
        // below still follows the full list, so a repeat doesn't rename it.
        let mut distinct = HashSet::new();
        let mut items = Vec::with_capacity(rels.len());
        for r in &rels {
            cancel.check()?;
            if distinct.insert(r.as_str()) {
                items.push(confined::resolve(&share.share, r)?);
            }
        }
        let name = match (rels.len(), items.first()) {
            (1, Some(one)) if one.is_root() => format!("{ROOT_ZIP_DIR}.zip"),
            (1, Some(one)) => format!("{}.zip", one.name()),
            _ => format!("lanshare-{}.zip", timestamp_compact(now_secs())),
        };
        let entries = collect_entries(&share.share, &items, cancel)?;
        Ok((name, entries))
    })
    .await?;

    let len = archive_len(&entries);
    let body = Body::from_stream(stream_archive(st, entries));
    let mut res = body.into_response();
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(v) = HeaderValue::from_str(&content_disposition("attachment", &archive_name)) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(res)
}
