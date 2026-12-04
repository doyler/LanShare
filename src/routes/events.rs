//! `GET /api/events?path=<dir>` — Server-Sent Events telling the client that the
//! listing of `<dir>` changed (`change`), or that `<dir>` itself, or a folder
//! above it, was deleted or renamed (`gone`). Bursts are coalesced (~300 ms);
//! if a `gone` is among them, it is the one that is sent.

use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{RawQuery, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::{Stream, StreamExt};
use tokio::sync::broadcast::error::{RecvError, TryRecvError};

use crate::confined;
use crate::error::AppResult;
use crate::state::{AppState, FsEvent};
use crate::util::{parse_query, query_get};

const DEBOUNCE: Duration = Duration::from_millis(300);

/// Event payload. Never empty: browsers silently drop SSE events whose data
/// is empty, which would break live refresh for the root folder (`""`).
fn payload(path: &str) -> String {
    serde_json::json!({ "path": path }).to_string()
}

pub async fn events(
    State(st): State<AppState>,
    RawQuery(q): RawQuery,
) -> AppResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let pairs = parse_query(q.as_deref());
    let rel = query_get(&pairs, "path").unwrap_or("").to_string();
    let found = {
        let st = st.clone();
        tokio::task::spawn_blocking(move || confined::resolve(&st.share, &rel)).await??
    };
    let rx = st.events.subscribe();
    let mut shutdown = st.shutdown_rx();
    let path = found.rel;

    let stream =
        futures_util::stream::unfold((rx, path, true), |(mut rx, path, first)| async move {
            if first {
                let ev = Event::default().event("ready").data(payload(&path));
                return Some((Ok(ev), (rx, path, false)));
            }
            let mut gone = false;
            loop {
                match rx.recv().await {
                    Ok(ev) if ev.concerns(&path) => {
                        gone = matches!(ev, FsEvent::Removed(_));
                        break;
                    }
                    Ok(_) => continue,
                    Err(RecvError::Lagged(_)) => break, // missed some: refresh to be safe
                    Err(RecvError::Closed) => return None,
                }
            }
            tokio::time::sleep(DEBOUNCE).await;
            loop {
                match rx.try_recv() {
                    Ok(ev) => {
                        gone |= matches!(ev, FsEvent::Removed(_)) && ev.concerns(&path);
                        continue;
                    }
                    // A missed `gone` still shows up as a failed refresh.
                    Err(TryRecvError::Lagged(_)) => continue,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Closed) => return None,
                }
            }
            let name = if gone { "gone" } else { "change" };
            let ev = Event::default().event(name).data(payload(&path));
            Some((Ok(ev), (rx, path, false)))
        });

    // End the stream when the server shuts down, so open tabs don't hold it up.
    let stream = stream.take_until(async move {
        let _ = shutdown.wait_for(|down| *down).await;
    });

    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}
