use std::io;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequest, Request};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::de::DeserializeOwned;

use crate::paths::PathError;
use crate::walk::TooDeep;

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
    pub fn unauthorized(m: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, m)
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
        if e.get_ref().is_some_and(|inner| inner.is::<TooDeep>()) {
            return TooDeep.into();
        }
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

#[cfg(test)]
mod tests {
    use std::io::{self, ErrorKind as K};

    use axum::body::to_bytes;
    use axum::http::header::CONTENT_TYPE;

    use super::*;

    /// Render `err` and return its status, content type and parsed JSON body.
    async fn render(err: impl Into<AppError>) -> (StatusCode, String, serde_json::Value) {
        let resp = err.into().into_response();
        let status = resp.status();
        let content_type = resp
            .headers()
            .get(CONTENT_TYPE)
            .expect("content-type header")
            .to_str()
            .unwrap()
            .to_owned();
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let json = serde_json::from_slice(&bytes).expect("body is JSON");
        (status, content_type, json)
    }

    #[tokio::test]
    async fn a_too_deep_walk_in_an_io_error_is_a_400() {
        let (status, ct, json) = render(io::Error::from(TooDeep)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(message(&ct, &json).contains("1024"), "{json}");
        // Other `Other` errors stay a 500.
        let (status, _, _) = render(io::Error::other("boom")).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    }

    /// Assert the shape every error response shares and return the message.
    fn message(content_type: &str, json: &serde_json::Value) -> String {
        assert_eq!(content_type, "application/json");
        let obj = json.as_object().expect("body is an object");
        assert_eq!(obj.len(), 1, "only an `error` key: {json}");
        let msg = obj["error"].as_str().expect("`error` is a string");
        assert!(!msg.is_empty(), "`error` is empty");
        msg.to_owned()
    }

    #[tokio::test]
    async fn io_error_kinds_map_to_status_and_message() {
        let table = [
            (K::NotFound, StatusCode::NOT_FOUND, "Not found"),
            (
                K::PermissionDenied,
                StatusCode::FORBIDDEN,
                "Permission denied by the server's filesystem",
            ),
            (
                K::AlreadyExists,
                StatusCode::CONFLICT,
                "An item with that name already exists",
            ),
            (
                K::StorageFull,
                StatusCode::INSUFFICIENT_STORAGE,
                "Server disk is full",
            ),
            (
                K::DirectoryNotEmpty,
                StatusCode::CONFLICT,
                "Folder is not empty",
            ),
            (
                K::NotADirectory,
                StatusCode::BAD_REQUEST,
                "A path component is not a folder",
            ),
            (
                K::IsADirectory,
                StatusCode::BAD_REQUEST,
                "That path is a folder",
            ),
            (
                K::InvalidFilename,
                StatusCode::BAD_REQUEST,
                "Invalid file name",
            ),
            (
                K::QuotaExceeded,
                StatusCode::INSUFFICIENT_STORAGE,
                "Disk quota exceeded",
            ),
            (
                K::FileTooLarge,
                StatusCode::PAYLOAD_TOO_LARGE,
                "File too large for the server's filesystem",
            ),
            (
                K::CrossesDevices,
                StatusCode::BAD_REQUEST,
                "Cannot move across devices",
            ),
        ];
        for (kind, status, expected) in table {
            let (got_status, ct, json) = render(io::Error::from(kind)).await;
            assert_eq!(got_status, status, "{kind:?}");
            assert_eq!(message(&ct, &json), expected, "{kind:?}");
        }
    }

    #[tokio::test]
    async fn explicit_arms_ignore_the_error_text() {
        // The message comes from the kind alone, so a path in the error's own
        // text must not reach the client even for kinds with their own arm.
        let path = "/srv/share/secret/x";
        for kind in [K::NotFound, K::PermissionDenied, K::AlreadyExists] {
            let (_, ct, json) = render(io::Error::new(kind, path)).await;
            let msg = message(&ct, &json);
            assert!(
                !msg.contains(path) && !msg.contains("/srv"),
                "{kind:?}: {msg}"
            );
        }
    }

    #[tokio::test]
    async fn catch_all_io_error_hides_the_server_path() {
        let path = "/srv/share/x";
        let err = io::Error::other(path);
        // Guard the test itself: the error's Display must carry the path,
        // or the assertions below prove nothing.
        assert!(err.to_string().contains(path));

        let (status, ct, json) = render(err).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        let msg = message(&ct, &json);
        assert_eq!(msg, format!("Server I/O error ({})", K::Other));
        assert!(!json.to_string().contains(path), "path leaked: {json}");
        assert!(!json.to_string().contains("/srv"), "path leaked: {json}");
    }

    #[tokio::test]
    async fn catch_all_io_error_names_the_kind() {
        let (status, ct, json) = render(io::Error::new(K::TimedOut, "/srv/share/y")).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(message(&ct, &json), "Server I/O error (timed out)");
    }

    #[tokio::test]
    async fn path_error_variants_map_to_status() {
        let (status, ct, json) = render(PathError::Io(io::Error::from(K::PermissionDenied))).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            message(&ct, &json),
            "Permission denied by the server's filesystem"
        );

        let (status, ct, json) = render(PathError::NotFound).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(message(&ct, &json), "Not found");

        let (status, ct, json) = render(PathError::Escape).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(message(&ct, &json), PathError::Escape.to_string());
    }

    #[tokio::test]
    async fn path_error_io_catch_all_hides_the_server_path() {
        let path = "/srv/share/z";
        let (status, ct, json) = render(PathError::Io(io::Error::other(path))).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            message(&ct, &json),
            format!("Server I/O error ({})", K::Other)
        );
        assert!(!json.to_string().contains(path));
    }

    #[tokio::test]
    async fn aborted_task_maps_to_internal_server_error() {
        let handle = tokio::spawn(std::future::pending::<()>());
        handle.abort();
        let join_err = handle.await.expect_err("aborted task yields a JoinError");
        assert!(join_err.is_cancelled());

        let (status, ct, json) = render(join_err).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(message(&ct, &json), "Internal server error");
    }
}
