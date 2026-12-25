//! Request handling for the keyed generic-event endpoints.

use std::error::Error;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, JsonRejection};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use kindling_service::{
    validate_key_request, validate_keyed_append, KeyedAppend, KeyedError, LookupFailure,
};
use kindling_types::{
    GenericEventForget, GenericEventLookup, GenericEventReceipt, GENERIC_EVENT_MAX_PAYLOAD_BYTES,
};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};

use crate::handlers::project_root;
use crate::json_object::ObjectOnly;
use crate::state::{wall_clock_ms, AppState, KeyedTaskError};

/// Base64 expansion plus room for the rest of the envelope and JSON framing.
const BODY_LIMIT: usize = 4 * (GENERIC_EVENT_MAX_PAYLOAD_BYTES as usize).div_ceil(3) + 16 * 1024;

pub(crate) fn routes() -> Router<AppState> {
    append_and_lookup().merge(
        Router::new()
            .route("/v1/generic-events/forget", post(forget))
            .layer(DefaultBodyLimit::max(BODY_LIMIT)),
    )
}

pub(crate) fn append_and_lookup() -> Router<AppState> {
    Router::new()
        .route("/v1/generic-events", post(append))
        .route("/v1/generic-events/lookup", post(lookup))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
}

/// The `generic-event@1` entry `GET /v1/health` advertises: the fixed limits
/// and the quota this daemon enforces.
pub(crate) fn capability_feature(state: &AppState) -> kindling_types::CapabilityFeature {
    use kindling_service::filter::GENERIC_EVENT_DETECTOR_VERSION;
    use kindling_types::{
        CapabilityFeature, GenericEventLimits, GENERIC_EVENT_FEATURE_NAME,
        GENERIC_EVENT_FEATURE_VERSION, GENERIC_EVENT_MAX_KEY_BYTES,
        GENERIC_EVENT_MAX_SCHEMA_NAME_BYTES,
    };

    CapabilityFeature {
        name: GENERIC_EVENT_FEATURE_NAME.to_string(),
        version: GENERIC_EVENT_FEATURE_VERSION,
        limits: Some(json!(GenericEventLimits {
            max_payload_bytes: GENERIC_EVENT_MAX_PAYLOAD_BYTES,
            max_key_bytes: GENERIC_EVENT_MAX_KEY_BYTES,
            max_schema_name_bytes: GENERIC_EVENT_MAX_SCHEMA_NAME_BYTES,
            project_quota_bytes: state.generic_event_quota(),
            secret_detector_version: GENERIC_EVENT_DETECTOR_VERSION,
        })),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeyRequest {
    schema_name: String,
    key: String,
}

async fn append(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<GenericEventReceipt>), WireError> {
    let (root, event) = extract_request(&state, &headers, body, validate_keyed_append).await?;
    let outcome = state
        .keyed_append(root, event)
        .await
        .map_err(|failure| write_task_error(&state, failure))?;
    let (status, receipt) = match outcome.map_err(|err| WireError::from_service(&err))? {
        KeyedAppend::Inserted(receipt) => (StatusCode::CREATED, receipt),
        KeyedAppend::Replayed(receipt) => (StatusCode::OK, receipt),
    };
    Ok((status, Json(receipt)))
}

async fn lookup(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<GenericEventLookup>, WireError> {
    let (root, request) = extract_request(&state, &headers, body, |request: &KeyRequest| {
        validate_key_request(&request.schema_name, &request.key)
    })
    .await?;
    let metrics = state.keyed_metrics.clone();
    let outcome = state
        .keyed(root, move |service, busy_limit| {
            let outcome = service.lookup_generic_event_with_busy_timeout(
                &request.schema_name,
                &request.key,
                busy_limit,
            );
            metrics.record_suspect(service.generic_events_suspect());
            if let Err(err) = &outcome {
                metrics.record_error(err);
            }
            outcome
        })
        .await
        .map_err(|_| {
            let error = KeyedError::LookupFailed {
                reason: LookupFailure::Storage,
                message: String::new(),
            };
            state.keyed_metrics.record_error(&error);
            WireError::from_service(&error)
        })?;
    outcome
        .map(Json)
        .map_err(|err| WireError::from_service(&err))
}

async fn forget(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<GenericEventForget>, WireError> {
    let (root, request) = extract_request(&state, &headers, body, |request: &KeyRequest| {
        validate_key_request(&request.schema_name, &request.key)
    })
    .await?;
    let metrics = state.keyed_metrics.clone();
    let outcome = state
        .keyed(root, move |service, busy_limit| {
            let outcome = service.forget_generic_event_with_busy_timeout(
                &request.schema_name,
                &request.key,
                wall_clock_ms(),
                busy_limit,
            );
            metrics.record_suspect(service.generic_events_suspect());
            if let Err(err) = &outcome {
                metrics.record_error(err);
            }
            outcome
        })
        .await
        .map_err(|failure| write_task_error(&state, failure))?;
    outcome
        .map(Json)
        .map_err(|err| WireError::from_service(&err))
}

/// Map a keyed append or forget task failure to its wire error.
fn write_task_error(state: &AppState, failure: KeyedTaskError) -> WireError {
    let error = match failure {
        KeyedTaskError::OpenBusy => KeyedError::StoreBusy,
        // The operation never ran, so nothing was written.
        KeyedTaskError::OpenProject | KeyedTaskError::PrepareFailed => KeyedError::CommitFailed {
            message: String::new(),
        },
        // A task may have finished the write before failing to return.
        KeyedTaskError::WorkerFailed => KeyedError::CommitIndeterminate {
            message: String::new(),
        },
    };
    state.keyed_metrics.record_error(&error);
    WireError::from_service(&error)
}

async fn extract_request<T: DeserializeOwned + Send + 'static>(
    state: &AppState,
    headers: &HeaderMap,
    body: Result<Bytes, BytesRejection>,
    validate: fn(&T) -> Result<(), KeyedError>,
) -> Result<(String, T), WireError> {
    let request = decode_request(headers, body, validate).await;
    if let Err(err) = &request {
        state.keyed_metrics.rejected.fetch_add(1, Relaxed);
        err.log();
    }
    request
}

async fn decode_request<T: DeserializeOwned + Send + 'static>(
    headers: &HeaderMap,
    body: Result<Bytes, BytesRejection>,
    validate: fn(&T) -> Result<(), KeyedError>,
) -> Result<(String, T), WireError> {
    let root = project_root(headers).map_err(|_| {
        WireError::new(
            StatusCode::BAD_REQUEST,
            "missing_project",
            "a project header is required",
            Value::Null,
        )
    })?;
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<mime::Mime>().ok());
    if !content_type.is_some_and(|value| {
        value.type_() == mime::APPLICATION
            && (value.subtype() == mime::JSON || value.suffix() == Some(mime::JSON))
    }) {
        return Err(WireError::invalid_body());
    }
    let bytes = body.map_err(|error| WireError::from_json(error.into()))?;
    let decoded = tokio::task::spawn_blocking(move || {
        // Object-only (GH-301): an array body maps to `invalid_envelope` on
        // `envelope` through `from_json`, like any other non-object body.
        let Json(ObjectOnly(decoded)) =
            Json::<ObjectOnly<T>>::from_bytes(&bytes).map_err(WireError::from_json)?;
        validate(&decoded).map_err(|error| WireError::from_service(&error))?;
        Ok::<T, WireError>(decoded)
    })
    .await
    .map_err(|_| WireError::invalid_body())??;
    Ok((root, decoded))
}

#[derive(Debug)]
struct WireError {
    status: StatusCode,
    code: &'static str,
    message: &'static str,
    details: Value,
}

impl WireError {
    fn new(status: StatusCode, code: &'static str, message: &'static str, details: Value) -> Self {
        Self {
            status,
            code,
            message,
            details,
        }
    }

    fn invalid_body() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "invalid_envelope",
            "invalid JSON request",
            json!({ "field": "envelope" }),
        )
    }

    fn from_json(error: JsonRejection) -> Self {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            // The body was cut off before we could measure its decoded size.
            return Self::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                "body exceeds the wire limit",
                Value::Null,
            );
        }

        let mut source = error.source();
        let mut field = "envelope";
        while let Some(err) = source {
            if let Some(err) = err.downcast_ref::<serde_path_to_error::Error<serde_json::Error>>() {
                field = match err.path().to_string().as_str() {
                    "envelopeVersion" => "envelopeVersion",
                    "schemaName" => "schemaName",
                    "schemaVersion" => "schemaVersion",
                    "key" => "key",
                    "scopeIds" => "scopeIds",
                    "scopeIds.sessionId" => "scopeIds.sessionId",
                    "scopeIds.repoId" => "scopeIds.repoId",
                    "scopeIds.agentId" => "scopeIds.agentId",
                    "scopeIds.userId" => "scopeIds.userId",
                    "scopeIds.taskId" => "scopeIds.taskId",
                    "payload" => "payload",
                    _ => "envelope",
                };
                break;
            }
            source = err.source();
        }
        Self::new(
            StatusCode::BAD_REQUEST,
            "invalid_envelope",
            "invalid JSON request",
            json!({ "field": field }),
        )
    }

    fn from_service(error: &KeyedError) -> Self {
        use KeyedError::*;

        let (status, code, message, details) = match error {
            InvalidEnvelope { field, .. } | InvalidRequest { field, .. } => (
                StatusCode::BAD_REQUEST,
                "invalid_envelope",
                "invalid request field",
                json!({ "field": field }),
            ),
            UnsupportedEnvelopeVersion { supported } => (
                StatusCode::BAD_REQUEST,
                "unsupported_envelope_version",
                "unsupported envelope version",
                json!({ "supported": supported }),
            ),
            TooLarge { limit, actual } => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                "decoded payload exceeds the limit",
                json!({ "limit": limit, "actual": actual }),
            ),
            SecretDetected {
                field,
                classes,
                count,
                detector_version,
            } => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "secret_detected",
                "secret detected in event",
                json!({
                    "field": field, "classes": classes, "count": count, "detectorVersion": detector_version,
                }),
            ),
            KeyConflict { existing } => (
                StatusCode::CONFLICT,
                "key_conflict",
                "key already holds another event",
                json!({ "existing": existing }),
            ),
            KeyRedacted {
                existing,
                redacted_at,
            } => (
                StatusCode::CONFLICT,
                "key_redacted",
                "key holds a redacted event",
                json!({ "existing": existing, "redactedAt": redacted_at }),
            ),
            Quota {
                limit_bytes,
                used_bytes,
            } => (
                StatusCode::INSUFFICIENT_STORAGE,
                "quota_exceeded",
                "project quota exceeded",
                json!({ "limitBytes": limit_bytes, "usedBytes": used_bytes }),
            ),
            LowDisk {
                free_bytes,
                floor_bytes,
            } => (
                StatusCode::INSUFFICIENT_STORAGE,
                "low_disk",
                "insufficient disk space",
                json!({ "freeBytes": free_bytes, "floorBytes": floor_bytes }),
            ),
            StoreBusy => (
                StatusCode::SERVICE_UNAVAILABLE,
                "store_busy",
                "store busy",
                Value::Null,
            ),
            CommitFailed { .. } => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "commit_failed",
                "event write failed before commit",
                Value::Null,
            ),
            CommitIndeterminate { .. } => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "commit_indeterminate",
                "event commit could not be confirmed",
                Value::Null,
            ),
            LookupFailed { reason, .. } => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "lookup_failed",
                "key lookup failed",
                json!({ "reason": reason.as_str() }),
            ),
        };
        Self::new(status, code, message, details)
    }

    fn log(&self) {
        eprintln!("[kindling] generic-event request failed: {}", self.code);
    }
}

impl IntoResponse for WireError {
    fn into_response(self) -> Response {
        if self.status == StatusCode::PAYLOAD_TOO_LARGE && self.details.is_null() {
            return self.status.into_response();
        }
        (
            self.status,
            Json(json!({ "error": self.message, "code": self.code, "details": self.details })),
        )
            .into_response()
    }
}

#[derive(Default)]
pub(crate) struct KeyedMetrics {
    inserted: AtomicU64,
    matched: AtomicU64,
    conflict: AtomicU64,
    redacted_conflict: AtomicU64,
    rejected: AtomicU64,
    busy: AtomicU64,
    low_disk: AtomicU64,
    commit_failed: AtomicU64,
    indeterminate: AtomicU64,
    keyed_suspect: AtomicU64,
    max_commit_us: AtomicU64,
    last_commit_us: AtomicU64,
}

impl KeyedMetrics {
    pub(crate) fn record_suspect(&self, suspect: bool) {
        if suspect {
            self.keyed_suspect.fetch_add(1, Relaxed);
        }
    }

    pub(crate) fn record_append(
        &self,
        result: &Result<KeyedAppend, KeyedError>,
        elapsed: Duration,
    ) {
        match result {
            Ok(KeyedAppend::Inserted(_)) => {
                let elapsed_us = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
                self.inserted.fetch_add(1, Relaxed);
                self.max_commit_us.fetch_max(elapsed_us, Relaxed);
                self.last_commit_us.store(elapsed_us, Relaxed);
                if elapsed > Duration::from_millis(100) {
                    eprintln!("[kindling] generic-event commit took {elapsed_us} us");
                }
            }
            Ok(KeyedAppend::Replayed(_)) => {
                self.matched.fetch_add(1, Relaxed);
            }
            Err(err) => self.record_error(err),
        }
    }

    pub(crate) fn record_error(&self, error: &KeyedError) {
        use KeyedError::*;

        let counter = match error {
            KeyConflict { .. } => &self.conflict,
            KeyRedacted { .. } => &self.redacted_conflict,
            StoreBusy => &self.busy,
            LowDisk { .. } => &self.low_disk,
            CommitFailed { .. } => &self.commit_failed,
            CommitIndeterminate { .. } => &self.indeterminate,
            InvalidEnvelope { .. }
            | InvalidRequest { .. }
            | UnsupportedEnvelopeVersion { .. }
            | TooLarge { .. }
            | SecretDetected { .. }
            | Quota { .. } => &self.rejected,
            LookupFailed { .. } => {
                eprintln!("[kindling] generic-event request failed: lookup_failed");
                return;
            }
        };
        counter.fetch_add(1, Relaxed);
        WireError::from_service(error).log();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn wire_indeterminate_and_lookup_failures_never_expose_storage_details() {
        let private = "internal storage detail".to_string();
        let responses = [
            (
                KeyedError::CommitIndeterminate {
                    message: private.clone(),
                },
                "commit_indeterminate",
                Value::Null,
            ),
            (
                KeyedError::LookupFailed {
                    reason: LookupFailure::DurabilityUnconfirmed,
                    message: private.clone(),
                },
                "lookup_failed",
                json!({ "reason": "durability_unconfirmed" }),
            ),
            (
                KeyedError::LookupFailed {
                    reason: LookupFailure::Storage,
                    message: private,
                },
                "lookup_failed",
                json!({ "reason": "storage" }),
            ),
        ];
        for (error, code, details) in responses {
            let response = WireError::from_service(&error).into_response();
            assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
            let bytes = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["code"], code);
            assert_eq!(body["details"], details);
            assert!(!body["error"]
                .as_str()
                .unwrap()
                .contains("internal storage detail"));
        }
    }
}
