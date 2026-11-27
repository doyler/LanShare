use std::io;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequest, Request};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::de::DeserializeOwned;

use crate::paths::PathError;

/// Error returned by every API handler. Rendered as `{ "error": "<message>" }`.
/// Messages are human readable and never contain absolute server paths.
#[derive(Debug, Clone)]
pub struct AppError {
    pub status: StatusCode,
    pub message: String,
}

pub type AppResult<T> = Result<T, AppError>;

impl AppError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
    pub fn bad_request(m: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, m)
    }
    pub fn forbidden(m: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, m)
    }
    pub fn not_found(m: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, m)
    }
    pub fn conflict(m: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, m)
    }
    pub fn internal(m: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, m)
    }
}

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.status.as_u16(), self.message)
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        if self.status.is_server_error() {
            tracing::warn!(status = self.status.as_u16(), "{}", self.message);
        } else {
            tracing::debug!(status = self.status.as_u16(), "{}", self.message);
        }
        (
            self.status,
            Json(serde_json::json!({ "error": self.message })),
        )
            .into_response()
    }
}

impl From<io::Error> for AppError {
    fn from(e: io::Error) -> Self {
        // std::io::Error messages from std::fs never include the path, so the
        // kind-specific messages below are safe to show to clients.
        use io::ErrorKind as K;
        match e.kind() {
            K::NotFound => Self::not_found("Not found"),
            K::PermissionDenied => Self::forbidden("Permission denied by the server's filesystem"),
            K::AlreadyExists => Self::conflict("An item with that name already exists"),
            K::StorageFull => Self::new(StatusCode::INSUFFICIENT_STORAGE, "Server disk is full"),
            K::DirectoryNotEmpty => Self::conflict("Folder is not empty"),
            K::NotADirectory => Self::bad_request("A path component is not a folder"),
            K::IsADirectory => Self::bad_request("That path is a folder"),
            K::InvalidFilename => Self::bad_request("Invalid file name"),
            K::QuotaExceeded => Self::new(StatusCode::INSUFFICIENT_STORAGE, "Disk quota exceeded"),
            K::FileTooLarge => Self::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "File too large for the server's filesystem",
            ),
            K::CrossesDevices => Self::bad_request("Cannot move across devices"),
            _ => {
                tracing::warn!("I/O error: {e}");
                Self::internal(format!("Server I/O error ({})", e.kind()))
            }
        }
    }
}

impl From<PathError> for AppError {
    fn from(e: PathError) -> Self {
        match e {
            PathError::NotFound => Self::not_found("Not found"),
            PathError::Io(err) => err.into(),
            other => Self::bad_request(other.to_string()),
        }
    }
}

impl From<tokio::task::JoinError> for AppError {
    fn from(e: tokio::task::JoinError) -> Self {
        tracing::error!("background task failed: {e}");
        Self::internal("Internal server error")
    }
}

impl From<JsonRejection> for AppError {
    fn from(r: JsonRejection) -> Self {
        let status = r.status();
        if status == StatusCode::PAYLOAD_TOO_LARGE {
            return Self::new(status, "Request body too large");
        }
        // Serde's text names fields and line/column, never server paths.
        Self::new(status, r.body_text())
    }
}

/// `axum::Json` as a request extractor, but a bad body is rejected with the
/// usual `{ "error" }` response instead of axum's plain-text one.
pub struct ApiJson<T>(pub T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = AppError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(Json::<T>::from_request(req, state).await?.0))
    }
}
