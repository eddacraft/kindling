//! Request DTOs for the v1 HTTP API.
//!
//! The service option structs (`OpenCapsuleOptions`, `CloseCapsuleOptions`,
//! …) are deliberately NOT `Deserialize`, so this crate owns the wire-facing
//! request shapes and converts them into the service options. All bodies are
//! camelCase JSON. Most response bodies serialize the domain types the service
//! returns (already camelCase) directly; the one exception is
//! [`AppendObservationResponse`], which flattens the stored observation and
//! adds the `deduplicated` marker.

use kindling_service::{AppendOutcome, CloseCapsuleOptions, CreatePinOptions, OpenCapsuleOptions};
use kindling_types::{
    CapsuleType, Id, Observation, ObservationInput, PinTargetType, RedactionEvidence, ScopeIds,
};
use serde::{Deserialize, Serialize};

/// `POST /v1/capsules` body — open a capsule.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCapsuleRequest {
    pub kind: CapsuleType,
    pub intent: String,
    #[serde(default)]
    pub scope_ids: ScopeIds,
    #[serde(default)]
    pub id: Option<Id>,
}

impl From<OpenCapsuleRequest> for OpenCapsuleOptions {
    fn from(r: OpenCapsuleRequest) -> Self {
        OpenCapsuleOptions {
            kind: r.kind,
            intent: r.intent,
            scope_ids: r.scope_ids,
            id: r.id,
        }
    }
}

/// `PATCH /v1/capsules/:id/close` body — close a capsule. All fields optional.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloseCapsuleRequest {
    #[serde(default)]
    pub generate_summary: Option<bool>,
    #[serde(default)]
    pub summary_content: Option<String>,
    #[serde(default)]
    pub confidence: Option<f64>,
}

impl From<CloseCapsuleRequest> for CloseCapsuleOptions {
    fn from(r: CloseCapsuleRequest) -> Self {
        CloseCapsuleOptions {
            generate_summary: r.generate_summary.unwrap_or(false),
            summary_content: r.summary_content,
            confidence: r.confidence,
        }
    }
}

/// `GET /v1/capsules/open` query — the session id whose open capsule to
/// resolve. Optional on the wire so the session id may instead arrive in the
/// `X-Kindling-Session` header; the handler rejects the request with `400`
/// when neither carries a non-empty value.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenCapsuleQuery {
    #[serde(default)]
    pub session_id: Option<String>,
}

/// `POST /v1/observations` body — append an observation.
///
/// The wire shape is the `ObservationInput` fields (flattened) plus two
/// top-level routing/append options:
///   - `capsuleId` (optional): attach the new observation to this capsule.
///   - `validate` (optional, default true): run service validation.
///
/// Example:
/// ```json
/// {
///   "kind": "message",
///   "content": "hello",
///   "scopeIds": { "sessionId": "s1" },
///   "capsuleId": "cap-1",
///   "validate": true
/// }
/// ```
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppendObservationRequest {
    #[serde(flatten)]
    pub input: ObservationInput,
    #[serde(default)]
    pub capsule_id: Option<Id>,
    #[serde(default)]
    pub validate: Option<bool>,
}

/// `POST /v1/observations` response — the stored observation plus a dedup
/// marker.
///
/// The observation fields are flattened so existing clients that read
/// `id`/`content`/… off the top level keep working; the new top-level
/// `deduplicated` flag is `true` when the write collided with an already-stored
/// id (the returned observation is then the pre-existing stored row, unchanged)
/// and `false` when a new row was written. This makes spool replay observably
/// exactly-once-ish on id.
///
/// The nested `redaction` block (KINTEG-006) reports the secret masking applied
/// to the request's incoming content — a count and the matched classes, never
/// the matched values — so callers can prove sensitive data was handled. It is
/// a nested object (not flattened) so it cannot collide with observation
/// fields, and it is always present (`{ count: 0, classes: [] }` when nothing
/// matched).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppendObservationResponse {
    #[serde(flatten)]
    pub observation: Observation,
    pub deduplicated: bool,
    pub redaction: RedactionEvidence,
}

impl From<AppendOutcome> for AppendObservationResponse {
    fn from(outcome: AppendOutcome) -> Self {
        Self {
            observation: outcome.observation,
            deduplicated: outcome.deduplicated,
            redaction: outcome.redaction,
        }
    }
}

/// `POST /v1/pins` body — create a pin.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatePinRequest {
    pub target_type: PinTargetType,
    pub target_id: Id,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub ttl_ms: Option<i64>,
    #[serde(default)]
    pub scope_ids: Option<ScopeIds>,
}

impl From<CreatePinRequest> for CreatePinOptions {
    fn from(r: CreatePinRequest) -> Self {
        CreatePinOptions {
            target_type: r.target_type,
            target_id: r.target_id,
            note: r.note,
            ttl_ms: r.ttl_ms,
            scope_ids: r.scope_ids,
        }
    }
}

/// `POST /v1/context/session-start` body. Every field is optional.
///
/// - `maxResults` (default 10): cap on recent observations. Mirrors the Node
///   hook's `KINDLING_MAX_CONTEXT`.
/// - `scopeIds` (default empty): scope to assemble context for. The hook passes
///   `{ repoId: <project root> }`; the daemon already routes the *database* by
///   the `X-Kindling-Project` header, so this narrows *within* that DB.
/// - `source` (default absent): the Claude Code SessionStart `source`. Exactly
///   `"compact"` or `"resume"` adds the latest session summary to the block
///   (see [`crate::inject::format_session_start_with_summary`]). Any other
///   value, including unknown ones, `null` or a different case, is treated as
///   absent, so a newer caller never gets a 4xx from it.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStartContextRequest {
    #[serde(default)]
    pub max_results: Option<u32>,
    #[serde(default)]
    pub scope_ids: ScopeIds,
    #[serde(default)]
    pub source: Option<String>,
}

impl SessionStartContextRequest {
    /// Whether `source` asks for the latest session summary (`compact` or
    /// `resume`, matched exactly).
    pub fn includes_latest_summary(&self) -> bool {
        matches!(self.source.as_deref(), Some("compact" | "resume"))
    }
}

/// Default `maxResults` for SessionStart context — matches the Node hook's
/// `parseInt(KINDLING_MAX_CONTEXT || '10')`.
pub const DEFAULT_MAX_RESULTS: u32 = 10;

/// `POST /v1/context/pre-compact` body. The only field is the scope; an empty
/// body is valid.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreCompactContextRequest {
    #[serde(default)]
    pub scope_ids: ScopeIds,
}
