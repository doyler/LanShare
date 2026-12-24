pub mod assets;
pub mod download;
pub mod events;
pub mod list;
pub mod manage;
pub mod trash;
pub mod upload;
pub mod zip;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::http::StatusCode;
use axum::middleware::from_fn_with_state;
use axum::routing::{delete, get, post, put};
use tower_http::compression::CompressionLayer;

use crate::error::AppError;
use crate::security;
use crate::state::AppState;

pub fn router(state: AppState) -> Router {
    // Small text responses: compressed.
    let compressed = Router::new()
        .route("/", get(assets::index))
        .route("/index.html", get(assets::index))
        .route("/app.js", get(assets::app_js))
        .route("/highlight.js", get(assets::highlight_js))
        .route("/style.css", get(assets::style_css))
        .route("/favicon.svg", get(assets::favicon))
        .route("/api/info", get(list::info))
        .route("/api/list", get(list::list))
        .route("/api/count", get(list::count))
        .route("/api/exists", post(list::exists))
        .route("/api/mkdir", post(manage::mkdir))
        .route("/api/rename", post(manage::rename))
        .route("/api/item", delete(manage::delete_item))
        .route("/api/trash", get(trash::list))
        .route("/api/trash/restore", post(trash::restore))
        .route("/api/trash/item", delete(trash::remove))
        .layer(CompressionLayer::new());

    // Bulk data and streams: never compressed.
    let raw = Router::new()
        .route("/api/download", get(download::download))
        .route("/api/zip", get(zip::zip))
        .route(
            "/api/upload",
            put(upload::upload).layer(DefaultBodyLimit::disable()),
        )
        .route("/api/events", get(events::events));

    compressed
        .merge(raw)
        .fallback(|| async { AppError::not_found("No such endpoint") })
        .method_not_allowed_fallback(|| async {
            AppError::new(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed")
        })
        .layer(from_fn_with_state(state.clone(), security::guard))
        .with_state(state)
}
