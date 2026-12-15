//! The trash: list, restore and delete for good. Moving items in is
//! `DELETE /api/item` (see [`super::manage`]).
//!
//! Under `--read-only` the mutating routes are refused by the request guard
//! like every other write; the list is refused here, so the trash stays out of
//! sight too.

use axum::Json;
use axum::extract::{RawQuery, State};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ApiJson, AppError, AppResult};
use crate::state::AppState;
use crate::trash;
use crate::util::{parse_query, query_get};

fn parent_of(rel: &str) -> &str {
    rel.rfind('/').map(|i| &rel[..i]).unwrap_or("")
}

pub async fn list(State(st): State<AppState>) -> AppResult<Json<Value>> {
    if st.read_only {
        return Err(AppError::forbidden("The server is in read-only mode"));
    }
    let entries = tokio::task::spawn_blocking(move || trash::list(&st.share)).await??;
    Ok(Json(json!({ "entries": entries })))
}

#[derive(Deserialize)]
pub struct RestoreRequest {
    pub id: String,
}

pub async fn restore(
    State(st): State<AppState>,
    ApiJson(req): ApiJson<RestoreRequest>,
) -> AppResult<Json<Value>> {
    let st2 = st.clone();
    let restored =
        tokio::task::spawn_blocking(move || trash::restore(&st2.share, &req.id)).await??;
    for c in &restored.created {
        st.publish(parent_of(c));
    }
    st.publish(parent_of(&restored.path));
    Ok(Json(json!({ "path": restored.path })))
}

pub async fn remove(State(st): State<AppState>, RawQuery(q): RawQuery) -> AppResult<Json<Value>> {
    let pairs = parse_query(q.as_deref());
    let id = query_get(&pairs, "id")
        .ok_or_else(|| AppError::bad_request("Missing 'id'"))?
        .to_string();
    let id2 = id.clone();
    tokio::task::spawn_blocking(move || trash::remove(&st.share, &id2)).await??;
    Ok(Json(json!({ "deleted": id })))
}
