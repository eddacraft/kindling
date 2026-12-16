//! Object-only JSON request bodies (GH-301).
//!
//! serde's derived `Deserialize` for a struct also accepts a JSON array and
//! binds its elements to fields by position, so `["needle", {...}]` would be
//! read as a `RetrieveOptions`. Field order is not part of the v1 wire format:
//! every request body is a JSON object.
//!
//! [`ObjectOnly`] wraps a body type and accepts only a map, the same pattern
//! as the hand-written `ScopeIds` impl in `kindling-types` (GH-216).
//! [`JsonObject`] is the extractor handlers use in place of `axum::Json`. It
//! delegates to `Json<ObjectOnly<T>>`, so axum's rejection order and statuses
//! are unchanged: 415 for a non-JSON content type, 413/400 for body read
//! failures, 400 for a syntax error and 422 for a data error. An array body is
//! a data error, so it is a 422 like any other non-object body.
//!
//! The rejection is mapped to [`ApiError::Rejection`], so it keeps its status
//! but renders as the v1 JSON error body `{ "error": "…" }` rather than axum's
//! plain text (GH-677).

use std::fmt;
use std::marker::PhantomData;

use axum::extract::{FromRequest, OptionalFromRequest, Request};
use axum::Json;
use serde::de::value::MapAccessDeserializer;
use serde::de::{DeserializeOwned, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};

use crate::error::ApiError;

/// A value that deserializes only from a map, never from a sequence.
#[derive(Debug)]
pub(crate) struct ObjectOnly<T>(pub(crate) T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for ObjectOnly<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MapOnly<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for MapOnly<T> {
            type Value = ObjectOnly<T>;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(ObjectOnly)
            }
        }

        deserializer.deserialize_any(MapOnly(PhantomData))
    }
}

/// `axum::Json` for request bodies that must be a JSON object.
#[derive(Debug)]
pub(crate) struct JsonObject<T>(pub(crate) T);

impl<T, S> FromRequest<S> for JsonObject<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let Json(ObjectOnly(value)) =
            <Json<ObjectOnly<T>> as FromRequest<S>>::from_request(req, state)
                .await
                .map_err(ApiError::from_json_rejection)?;
        Ok(Self(value))
    }
}

impl<T, S> OptionalFromRequest<S> for JsonObject<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Option<Self>, Self::Rejection> {
        let body = <Json<ObjectOnly<T>> as OptionalFromRequest<S>>::from_request(req, state)
            .await
            .map_err(ApiError::from_json_rejection)?;
        Ok(body.map(|Json(ObjectOnly(value))| Self(value)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use serde_json::json;

    #[derive(Debug, Deserialize, PartialEq)]
    struct Pair {
        a: String,
        b: u32,
    }

    #[test]
    fn accepts_an_object() {
        let ObjectOnly(pair) =
            serde_json::from_value::<ObjectOnly<Pair>>(json!({ "a": "x", "b": 1 })).unwrap();
        assert_eq!(
            pair,
            Pair {
                a: "x".into(),
                b: 1
            }
        );
    }

    #[test]
    fn rejects_a_positional_array_as_a_data_error() {
        for body in [&b"[\"x\", 1]"[..], b"[]", b" \t\r\n[\"x\", 1]"] {
            let error = Json::<ObjectOnly<Pair>>::from_bytes(body).unwrap_err();
            assert_eq!(error.status(), StatusCode::UNPROCESSABLE_ENTITY, "{error}");
        }
        // The plain derived impl takes the same array by position.
        assert!(Json::<Pair>::from_bytes(b"[\"x\", 1]").is_ok());
    }

    #[test]
    fn syntax_errors_stay_400() {
        let error = Json::<ObjectOnly<Pair>>::from_bytes(b"{").unwrap_err();
        assert_eq!(error.status(), StatusCode::BAD_REQUEST);
    }
}
