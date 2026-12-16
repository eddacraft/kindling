//! Daemon error types and HTTP error mapping.

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use kindling_service::{ProviderError, ServiceError};
use serde_json::json;

/// Top-level daemon error.
///
/// Returned by [`serve`](crate::serve) for lifecycle failures (binding the
/// socket, PID acquisition, IO). Per-request failures use
/// [`ApiError`] instead so they can map to HTTP status codes.
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    /// Another daemon holds the ownership lock. The PID is `None` when the
    /// owner's PID file can't be read (for example while it is being written).
    #[error("a kindling daemon is already running (pid {})", display_pid(.0))]
    AlreadyRunning(Option<i32>),

    /// Failed to read/parse/write the PID file.
    #[error("pid file error: {0}")]
    Pid(String),

    /// Socket bind / IO failure.
    #[error(transparent)]
    Io(#[from] std::io::Error),

    /// A service/store failure surfaced during startup.
    #[error(transparent)]
    Service(#[from] ServiceError),
}

fn display_pid(pid: &Option<i32>) -> String {
    pid.map_or_else(|| "unknown".to_owned(), |pid| pid.to_string())
}

/// Per-request error mapped to an HTTP status + JSON body `{ "error": "…" }`.
///
/// `#[non_exhaustive]`: a `match` outside this crate needs a `_ =>` arm.
#[derive(Debug)]
#[non_exhaustive]
pub enum ApiError {
    /// An axum extractor rejected the request before the handler ran: a
    /// non-JSON content type (415), an unreadable or malformed body or query
    /// (400), a body of the wrong shape (422) or one over the size limit
    /// (413). Carries the rejection's own status and message (GH-677). Only
    /// this crate can build one.
    Rejection(Rejection),
    /// 400 — malformed request, missing project header, validation failure,
    /// or an advanced search query that is not valid FTS5 syntax.
    BadRequest(String),
    /// 404 — referenced entity does not exist.
    NotFound(String),
    /// 409 — lifecycle conflict (duplicate open / already closed).
    Conflict(String),
    /// 500 — store or other internal failure.
    Internal(String),
}

/// The status and message of an extractor rejection ([`ApiError::Rejection`]).
/// Its fields are private, so only this crate can build one.
#[derive(Debug)]
pub struct Rejection {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn parts(&self) -> (StatusCode, &str) {
        match self {
            ApiError::Rejection(r) => (r.status, &r.message),
            ApiError::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
            ApiError::NotFound(m) => (StatusCode::NOT_FOUND, m),
            ApiError::Conflict(m) => (StatusCode::CONFLICT, m),
            ApiError::Internal(m) => (StatusCode::INTERNAL_SERVER_ERROR, m),
        }
    }
}

impl ApiError {
    /// An extractor rejection with its own status and message (GH-677).
    /// Crate-private so axum's rejection types stay out of the public API.
    pub(crate) fn from_json_rejection(rejection: JsonRejection) -> Self {
        ApiError::Rejection(Rejection {
            status: rejection.status(),
            message: rejection.body_text(),
        })
    }

    /// The query-string counterpart of [`ApiError::from_json_rejection`].
    pub(crate) fn from_query_rejection(rejection: QueryRejection) -> Self {
        ApiError::Rejection(Rejection {
            status: rejection.status(),
            message: rejection.body_text(),
        })
    }
}

impl From<ServiceError> for ApiError {
    fn from(err: ServiceError) -> Self {
        match err {
            ServiceError::Validation(_)
            | ServiceError::Provider(ProviderError::InvalidQuery(_)) => {
                ApiError::BadRequest(err.to_string())
            }
            ServiceError::NotFound(_) => ApiError::NotFound(err.to_string()),
            ServiceError::Conflict(_) | ServiceError::AlreadyClosed(_) => {
                ApiError::Conflict(err.to_string())
            }
            ServiceError::Store(_) | ServiceError::Provider(_) | ServiceError::Json(_) => {
                ApiError::Internal(err.to_string())
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, message) = self.parts();
        (status, Json(json!({ "error": message }))).into_response()
    }
}
