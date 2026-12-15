//! Typed daemon operations for keyed generic events.

use std::time::Duration;

use hyper::StatusCode;
use kindling_types::{
    GENERIC_EVENT_FEATURE_NAME, GENERIC_EVENT_FEATURE_VERSION, GENERIC_EVENT_MAX_PAYLOAD_BYTES,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::transport::{self, AttemptFailure, OutgoingRequest, RawResponse};
use crate::{
    Client, ClientError, CommitFailure, ConflictKind, DaemonObservation, GenericEvent,
    GenericEventForget, GenericEventLimits, GenericEventLookup, GenericEventReceipt, RejectReason,
};

const EVENTS: &str = "/v1/generic-events";
const LOOKUP: &str = "/v1/generic-events/lookup";
const FORGET: &str = "/v1/generic-events/forget";
/// The daemon's error code for a request without a usable project header.
const MISSING_PROJECT: &str = "missing_project";

/// Per-attempt deadline for keyed generic-event operations.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct GenericEventOptions {
    /// Total time allowed to connect, send, and receive one response.
    pub attempt_timeout: Duration,
}

impl Default for GenericEventOptions {
    fn default() -> Self {
        Self {
            attempt_timeout: Duration::from_secs(3),
        }
    }
}

impl GenericEventOptions {
    /// Override the deadline for each attempt, including a recovery attempt.
    #[must_use]
    pub fn with_attempt_timeout(mut self, timeout: Duration) -> Self {
        self.attempt_timeout = timeout;
        self
    }
}

/// Errors from appending a keyed generic event.
#[derive(Debug, Error, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum AppendEventError {
    /// The daemon does not support the route or envelope version.
    #[error("generic event append unsupported: {detail}")]
    Unsupported { detail: String },
    /// No request bytes were sent.
    #[error("generic event append unavailable: {message}")]
    Unavailable { message: String },
    /// The daemon rejected the request before committing.
    #[error("generic event rejected: {0:?}")]
    RejectedPayload(RejectReason),
    /// The key is already reserved.
    #[error("generic event key conflict: {0:?}")]
    Conflict(ConflictKind),
    /// The project has insufficient remaining quota.
    #[error("generic event quota exceeded ({used_bytes} of {limit_bytes} bytes used)")]
    Quota { limit_bytes: u64, used_bytes: u64 },
    /// Free disk space fell below the daemon's floor.
    #[error("generic event disk space too low ({free_bytes} free, {floor_bytes} required)")]
    LowDisk { free_bytes: u64, floor_bytes: u64 },
    /// The daemon explicitly confirmed the write did not commit.
    #[error("generic event commit failed ({kind:?}): {message}")]
    FailedCommit {
        kind: CommitFailure,
        message: String,
    },
    /// No terminal reply was obtained. Retrying with the same key is safe.
    #[error("generic event commit indeterminate: {message}")]
    Indeterminate { message: String },
}

/// Errors from looking up a keyed generic event.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum LookupEventError {
    /// The daemon does not support the route.
    #[error("generic event lookup unsupported: {detail}")]
    Unsupported { detail: String },
    /// No request bytes were sent.
    #[error("generic event lookup unavailable: {message}")]
    Unavailable { message: String },
    /// The daemon rejected the query.
    #[error("invalid generic event lookup ({code}): {message}")]
    InvalidRequest { code: String, message: String },
    /// The daemon could not confirm the row, or the exchange failed after send.
    #[error("generic event lookup failed ({reason}): {message}")]
    FailedLookup { reason: String, message: String },
}

/// Errors from forgetting a keyed generic event.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ForgetEventError {
    /// The daemon does not support the route.
    #[error("generic event forget unsupported: {detail}")]
    Unsupported { detail: String },
    /// No request bytes were sent.
    #[error("generic event forget unavailable: {message}")]
    Unavailable { message: String },
    /// The daemon rejected the request.
    #[error("invalid generic event forget ({code}): {message}")]
    InvalidRequest { code: String, message: String },
    /// The daemon explicitly confirmed no tombstone was written.
    #[error("generic event forget failed ({kind:?}): {message}")]
    FailedCommit {
        kind: CommitFailure,
        message: String,
    },
    /// No terminal reply was obtained. Forgetting the same key again is safe.
    #[error("generic event forget indeterminate: {message}")]
    Indeterminate { message: String },
}

impl Client {
    /// Discover the typed `generic-event@1` limits advertised by the daemon.
    ///
    /// A missing feature or unrecognised limits shape yields `None`. Append
    /// and lookup do not call this method implicitly.
    pub async fn generic_event_support(&self) -> Result<Option<GenericEventLimits>, ClientError> {
        Ok(self.generic_event_support_observed().await?.0)
    }

    /// [`generic_event_support`](Self::generic_event_support), with the
    /// [`DaemonObservation`] recorded from the same health response
    /// (KINTEG-016).
    ///
    /// The observation names the daemon instance whose answer this is, and the
    /// tracker generation at that response, even if another request on a clone
    /// of this client records a newer one meanwhile. Use it to tie the answer
    /// to the daemon that gave it.
    pub async fn generic_event_support_observed(
        &self,
    ) -> Result<(Option<GenericEventLimits>, DaemonObservation), ClientError> {
        let (health, observation) = self.health_observed().await?;
        let limits = health
            .features
            .into_iter()
            .filter(|entry| {
                entry.name == GENERIC_EVENT_FEATURE_NAME
                    && entry.version == GENERIC_EVENT_FEATURE_VERSION
            })
            .filter_map(|entry| entry.limits)
            .find_map(|limits| serde_json::from_value(limits).ok());
        Ok((limits, observation))
    }

    /// Append a generic event, with one identical re-append after an ambiguous
    /// result. Returns the committed receipt on a new write or replay.
    ///
    /// This API never spools. If recovery is indeterminate, the caller may
    /// retry with the same key and identical event. A project root that can
    /// never be sent (empty, or containing NUL) is rejected locally as
    /// [`RejectReason::InvalidEnvelope`] with field `project`, without
    /// connecting.
    #[allow(clippy::result_large_err)] // Keep the typed conflict inline in the public error.
    pub async fn append_generic_event(
        &self,
        event: &GenericEvent,
        opts: &GenericEventOptions,
    ) -> Result<GenericEventReceipt, AppendEventError> {
        if let Some(message) = self.invalid_project() {
            return Err(AppendEventError::RejectedPayload(
                RejectReason::InvalidEnvelope {
                    field: "project".into(),
                    message,
                },
            ));
        }
        let body = serde_json::to_string(event).map_err(|_| {
            AppendEventError::RejectedPayload(RejectReason::InvalidEnvelope {
                field: "envelope".into(),
                message: "could not encode generic event".into(),
            })
        })?;
        let first = self.generic_request(EVENTS, body.clone(), opts).await;
        let result = match first {
            Ok(raw) => append_result(raw, event.payload.len() as u64),
            Err(failure) if !failure.sent => Err(AppendEventError::Unavailable {
                message: failure.message.into(),
            }),
            Err(failure) => Err(indeterminate(failure.message)),
        };
        if !matches!(result, Err(AppendEventError::Indeterminate { .. })) {
            return result;
        }

        // Only a valid receipt or a typed conflict settles an ambiguous write.
        // Any other result could have come from a different, restarted daemon.
        let raw = self
            .generic_request(EVENTS, body, opts)
            .await
            .map_err(|failure| indeterminate(format!("recovery {}", failure.message)))?;
        if matches!(raw.status, StatusCode::OK | StatusCode::CREATED) {
            return serde_json::from_slice(&raw.body)
                .map_err(|_| indeterminate("recovery returned an invalid receipt"));
        }
        let error = WireError::parse(&raw);
        if let Some(conflict) = error.conflict(raw.status) {
            return Err(AppendEventError::Conflict(conflict));
        }
        Err(indeterminate(format!(
            "recovery returned HTTP {}",
            raw.status.as_u16()
        )))
    }

    /// Look up a keyed generic event in the current project. Lookup never retries.
    /// A project root that can never be sent (empty, or containing NUL) is
    /// rejected locally as `InvalidRequest` with code `missing_project`.
    pub async fn lookup_generic_event(
        &self,
        schema_name: &str,
        key: &str,
        opts: &GenericEventOptions,
    ) -> Result<GenericEventLookup, LookupEventError> {
        if let Some(message) = self.invalid_project() {
            return Err(LookupEventError::InvalidRequest {
                code: MISSING_PROJECT.into(),
                message,
            });
        }
        let body =
            key_request_body(schema_name, key).map_err(|_| LookupEventError::InvalidRequest {
                code: "invalid_envelope".into(),
                message: "could not encode lookup request".into(),
            })?;
        let raw = self
            .generic_request(LOOKUP, body, opts)
            .await
            .map_err(|failure| {
                if failure.sent {
                    lookup_failed("transport", failure.message)
                } else {
                    LookupEventError::Unavailable {
                        message: failure.message.into(),
                    }
                }
            })?;
        if raw.status == StatusCode::OK {
            return serde_json::from_slice(&raw.body)
                .map_err(|_| lookup_failed("transport", "daemon returned an invalid lookup"));
        }
        let error = WireError::parse(&raw);
        let message = http_message(raw.status);
        if absent_route(raw.status, &error) {
            Err(LookupEventError::Unsupported { detail: message })
        } else if raw.status.is_client_error() {
            Err(LookupEventError::InvalidRequest {
                code: error.reportable_code().into(),
                message,
            })
        } else if raw.status == StatusCode::INTERNAL_SERVER_ERROR && error.code == "lookup_failed" {
            let reason = error
                .details
                .get("reason")
                .and_then(Value::as_str)
                .filter(|reason| {
                    matches!(
                        *reason,
                        "digest_mismatch" | "durability_unconfirmed" | "storage"
                    )
                })
                .unwrap_or("transport");
            Err(lookup_failed(reason, message))
        } else {
            Err(lookup_failed("transport", message))
        }
    }

    /// Forget a keyed generic event in the current project, keeping its key
    /// reserved. Forget is idempotent: a repeat returns the original
    /// `redactedAt`. After an ambiguous result it re-sends once, and only
    /// `redacted` or `notFound` settles it. A project root that can never be
    /// sent (empty, or containing NUL) is rejected locally as `InvalidRequest`
    /// with code `missing_project`, without connecting.
    pub async fn forget_generic_event(
        &self,
        schema_name: &str,
        key: &str,
        opts: &GenericEventOptions,
    ) -> Result<GenericEventForget, ForgetEventError> {
        if let Some(message) = self.invalid_project() {
            return Err(ForgetEventError::InvalidRequest {
                code: MISSING_PROJECT.into(),
                message,
            });
        }
        let body =
            key_request_body(schema_name, key).map_err(|_| ForgetEventError::InvalidRequest {
                code: "invalid_envelope".into(),
                message: "could not encode forget request".into(),
            })?;
        let result = match self.generic_request(FORGET, body.clone(), opts).await {
            Ok(raw) => forget_result(raw),
            Err(failure) if !failure.sent => Err(ForgetEventError::Unavailable {
                message: failure.message.into(),
            }),
            Err(failure) => Err(forget_indeterminate(failure.message)),
        };
        if !matches!(result, Err(ForgetEventError::Indeterminate { .. })) {
            return result;
        }

        // Only a valid forget answer settles an ambiguous forget. Any other
        // result could have come from a different, restarted daemon.
        let raw = self
            .generic_request(FORGET, body, opts)
            .await
            .map_err(|failure| forget_indeterminate(format!("re-send {}", failure.message)))?;
        if raw.status == StatusCode::OK {
            if let Ok(answer) = serde_json::from_slice(&raw.body) {
                return Ok(answer);
            }
        }
        Err(forget_indeterminate(format!(
            "re-send returned HTTP {}",
            raw.status.as_u16()
        )))
    }

    /// The configured project root, if it can never be sent as a project
    /// header. Each keyed operation checks it before its first attempt, so the
    /// mistake is reported as the daemon's `missing_project` answer would be,
    /// rather than as an outage, and is never retried (#538).
    fn invalid_project(&self) -> Option<String> {
        transport::invalid_project(&self.config().project_root)
    }

    async fn generic_request(
        &self,
        path: &str,
        body: String,
        opts: &GenericEventOptions,
    ) -> Result<RawResponse, AttemptFailure> {
        transport::request_attempt(
            self.config(),
            &self.tracker,
            opts.attempt_timeout,
            OutgoingRequest {
                method: "POST",
                path,
                project: Some(&self.config().project_root),
                body,
            },
        )
        .await
    }
}

// The public contract carries the existing receipt by value on a conflict.
#[allow(clippy::result_large_err)]
fn append_result(raw: RawResponse, actual: u64) -> Result<GenericEventReceipt, AppendEventError> {
    use AppendEventError as Error;

    let status = raw.status;
    if matches!(status, StatusCode::OK | StatusCode::CREATED) {
        return serde_json::from_slice(&raw.body)
            .map_err(|_| indeterminate("daemon returned an invalid receipt"));
    }

    let error = WireError::parse(&raw);
    let message = http_message(status);
    if let Some(conflict) = error.conflict(status) {
        return Err(Error::Conflict(conflict));
    }
    let mapped = match (status, error.code.as_str()) {
        (StatusCode::BAD_REQUEST, "invalid_envelope" | "missing_project") => {
            let field = error
                .details
                .get("field")
                .and_then(Value::as_str)
                .unwrap_or(if error.code == "missing_project" {
                    "project"
                } else {
                    "envelope"
                });
            Some(Error::RejectedPayload(RejectReason::InvalidEnvelope {
                field: field.into(),
                message: "daemon rejected the generic-event envelope".into(),
            }))
        }
        (StatusCode::BAD_REQUEST, "unsupported_envelope_version") => Some(Error::Unsupported {
            detail: "unsupported generic-event envelope version".into(),
        }),
        (StatusCode::PAYLOAD_TOO_LARGE, _) => {
            let limit = error
                .details
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(GENERIC_EVENT_MAX_PAYLOAD_BYTES);
            Some(Error::RejectedPayload(RejectReason::TooLarge {
                limit,
                actual,
            }))
        }
        (StatusCode::UNPROCESSABLE_ENTITY, "secret_detected") => {
            error.decode_details().map(|details: SecretDetails| {
                Error::RejectedPayload(RejectReason::SecretDetected {
                    field: details.field,
                    classes: details.classes,
                    count: details.count,
                    detector_version: details.detector_version,
                })
            })
        }
        (StatusCode::INSUFFICIENT_STORAGE, "quota_exceeded") => {
            error
                .decode_details()
                .map(|details: QuotaDetails| Error::Quota {
                    limit_bytes: details.limit_bytes,
                    used_bytes: details.used_bytes,
                })
        }
        (StatusCode::INSUFFICIENT_STORAGE, "low_disk") => {
            error
                .decode_details()
                .map(|details: LowDiskDetails| Error::LowDisk {
                    free_bytes: details.free_bytes,
                    floor_bytes: details.floor_bytes,
                })
        }
        (StatusCode::SERVICE_UNAVAILABLE, "store_busy") => Some(Error::FailedCommit {
            kind: CommitFailure::Busy,
            message: "daemon store is busy".into(),
        }),
        (StatusCode::INTERNAL_SERVER_ERROR, "commit_failed") => Some(Error::FailedCommit {
            kind: CommitFailure::Storage,
            message: "daemon storage rejected the commit".into(),
        }),
        (status, _) if absent_route(status, &error) => Some(Error::Unsupported {
            detail: message.clone(),
        }),
        _ => None,
    };
    Err(mapped.unwrap_or_else(|| {
        if status.is_client_error() || status == StatusCode::INSUFFICIENT_STORAGE {
            Error::RejectedPayload(RejectReason::Unrecognized {
                code: error.reportable_code().into(),
                message,
            })
        } else {
            indeterminate(message)
        }
    }))
}

/// The `{schemaName, key}` body shared by lookup and forget.
fn key_request_body(schema_name: &str, key: &str) -> serde_json::Result<String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct KeyRequest<'a> {
        schema_name: &'a str,
        key: &'a str,
    }

    serde_json::to_string(&KeyRequest { schema_name, key })
}

fn forget_result(raw: RawResponse) -> Result<GenericEventForget, ForgetEventError> {
    let status = raw.status;
    if status == StatusCode::OK {
        // A success without a valid answer may still have written the tombstone.
        return serde_json::from_slice(&raw.body)
            .map_err(|_| forget_indeterminate("daemon returned an invalid forget answer"));
    }
    let error = WireError::parse(&raw);
    let message = http_message(status);
    Err(match (status, error.code.as_str()) {
        (StatusCode::SERVICE_UNAVAILABLE, "store_busy") => ForgetEventError::FailedCommit {
            kind: CommitFailure::Busy,
            message: "daemon store is busy".into(),
        },
        (StatusCode::INTERNAL_SERVER_ERROR, "commit_failed") => ForgetEventError::FailedCommit {
            kind: CommitFailure::Storage,
            message: "daemon storage rejected the tombstone".into(),
        },
        (status, _) if absent_route(status, &error) => {
            ForgetEventError::Unsupported { detail: message }
        }
        (status, _) if status.is_client_error() => ForgetEventError::InvalidRequest {
            code: error.reportable_code().into(),
            message,
        },
        // `commit_indeterminate` and any other 5xx: the outcome is unknown.
        _ => forget_indeterminate(message),
    })
}

fn forget_indeterminate(message: impl Into<String>) -> ForgetEventError {
    ForgetEventError::Indeterminate {
        message: message.into(),
    }
}

fn absent_route(status: StatusCode, error: &WireError) -> bool {
    matches!(
        status,
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
    ) && error.code.is_empty()
}

fn http_message(status: StatusCode) -> String {
    format!("daemon returned HTTP {}", status.as_u16())
}

fn indeterminate(message: impl Into<String>) -> AppendEventError {
    AppendEventError::Indeterminate {
        message: message.into(),
    }
}

fn lookup_failed(reason: &str, message: impl Into<String>) -> LookupEventError {
    LookupEventError::FailedLookup {
        reason: reason.into(),
        message: message.into(),
    }
}

/// Deliberately ignore the server's free-form `error` string. In particular
/// a proxy's response body must never appear in diagnostics.
#[derive(Default, Deserialize)]
struct WireError {
    #[serde(default)]
    code: String,
    #[serde(default)]
    details: Value,
}

impl WireError {
    fn parse(raw: &RawResponse) -> Self {
        serde_json::from_slice(&raw.body).unwrap_or_default()
    }

    fn reportable_code(&self) -> &str {
        if self.code.is_empty()
            || self.code.len() > 64
            || !self
                .code
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            return "unrecognized";
        }
        &self.code
    }

    fn decode_details<T: DeserializeOwned>(&self) -> Option<T> {
        T::deserialize(&self.details).ok()
    }

    fn conflict(&self, status: StatusCode) -> Option<ConflictKind> {
        if status != StatusCode::CONFLICT {
            return None;
        }
        match self.code.as_str() {
            "key_conflict" => {
                self.decode_details()
                    .map(|details: ConflictDetails| ConflictKind::Mismatch {
                        existing: details.existing,
                    })
            }
            "key_redacted" => {
                self.decode_details()
                    .map(|details: RedactedDetails| ConflictKind::Redacted {
                        existing: details.existing,
                        redacted_at: details.redacted_at,
                    })
            }
            _ => None,
        }
    }
}

#[derive(Deserialize)]
struct ConflictDetails {
    existing: GenericEventReceipt,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedactedDetails {
    existing: GenericEventReceipt,
    redacted_at: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SecretDetails {
    field: String,
    classes: Vec<String>,
    count: u32,
    detector_version: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuotaDetails {
    limit_bytes: u64,
    used_bytes: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LowDiskDetails {
    free_bytes: u64,
    floor_bytes: u64,
}
