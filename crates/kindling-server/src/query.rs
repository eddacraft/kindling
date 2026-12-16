//! Query-string extraction with v1 JSON error bodies (GH-677).
//!
//! [`ApiQuery`] is the extractor handlers use in place of `axum::extract::Query`.
//! It delegates to `Query<T>`, so the rejection status is unchanged (400 for a
//! query that does not deserialize), and maps the rejection to
//! [`ApiError::Rejection`] so it renders as `{ "error": "…" }` rather than
//! axum's plain text.

use axum::extract::{FromRequestParts, Query};
use axum::http::request::Parts;
use serde::de::DeserializeOwned;

use crate::error::ApiError;

/// `axum::extract::Query` whose rejection is a v1 JSON error body.
#[derive(Debug)]
pub(crate) struct ApiQuery<T>(pub(crate) T);

impl<T, S> FromRequestParts<S> for ApiQuery<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let Query(value) = Query::<T>::from_request_parts(parts, state)
            .await
            .map_err(ApiError::from_query_rejection)?;
        Ok(Self(value))
    }
}
