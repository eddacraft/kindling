use serde::{Deserialize, Serialize};

#[cfg(feature = "ts-rs")]
use ts_rs::TS;

use crate::common::{Id, ScopeIds};
use crate::observation::Observation;
use crate::pin::Pin;
use crate::summary::Summary;

/// An entity returned from retrieval — either an observation or a summary.
/// Untagged so the wire format matches the TS structural union `Observation | Summary`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS), ts(export, export_to = "../bindings/"))]
#[serde(untagged)]
pub enum RetrievedEntity {
    Observation(Observation),
    Summary(Summary),
}

/// How a retrieval query string is interpreted.
///
/// `Literal` (the default when the field is absent) treats the input as plain
/// text: it is split on whitespace and every term must match, so file names,
/// paths and hyphenated words such as `src/cache.rs` or `kindling-server` work
/// as typed, and words such as `NOT` or `OR` are searched for, not applied.
/// `Advanced` passes the query to SQLite FTS5 unchanged, for prefix (`auth*`),
/// `OR`, `NOT`, phrase and column syntax; a malformed advanced query is an
/// error rather than an empty result.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS), ts(export, export_to = "../bindings/"))]
#[serde(rename_all = "lowercase")]
pub enum QueryMode {
    #[default]
    Literal,
    Advanced,
}

/// Options for a retrieval request.
// Rust-only advice: kept out of the ts-rs bindings, which copy doc comments.
#[cfg_attr(
    not(feature = "ts-rs"),
    doc = "\n\nWhen building it with a struct literal, end with `..Default::default()` \
           so new optional fields do not break your code."
)]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS), ts(export, export_to = "../bindings/"))]
#[serde(rename_all = "camelCase")]
pub struct RetrieveOptions {
    pub query: String,
    pub scope_ids: ScopeIds,
    /// Deprecated: token-budget assembly is a downstream-system responsibility.
    /// Prefer `max_candidates` for bounded result sets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-rs", ts(optional))]
    pub token_budget: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-rs", ts(optional))]
    pub max_candidates: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-rs", ts(optional))]
    pub include_redacted: Option<bool>,
    /// How `query` is interpreted. Absent means [`QueryMode::Literal`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-rs", ts(optional))]
    pub query_mode: Option<QueryMode>,
    /// Session ids whose observations and summaries are left out of the
    /// provider candidates (tier 3). Pins and the current summary ignore it.
    /// Rows with no session id are never excluded. Empty (or omitted) means
    /// no exclusion. Each id is one SQL parameter, so a list past SQLite's
    /// parameter limit fails the request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_session_ids: Vec<Id>,
}

/// Pin together with the observation or summary it points at.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS), ts(export, export_to = "../bindings/"))]
#[serde(rename_all = "camelCase")]
pub struct PinResult {
    pub pin: Pin,
    pub target: RetrievedEntity,
}

/// Candidate (observation or summary) ranked by score.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS), ts(export, export_to = "../bindings/"))]
#[serde(rename_all = "camelCase")]
pub struct CandidateResult {
    pub entity: RetrievedEntity,
    pub score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-rs", ts(optional))]
    pub match_context: Option<String>,
}

/// Provenance for a retrieval result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS), ts(export, export_to = "../bindings/"))]
#[serde(rename_all = "camelCase")]
pub struct RetrieveProvenance {
    pub query: String,
    pub scope_ids: ScopeIds,
    pub total_candidates: u32,
    pub returned_candidates: u32,
    pub truncated_due_to_token_budget: bool,
    pub provider_used: String,
}

/// Complete retrieval result: pins, optional current summary, ranked candidates, provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS), ts(export, export_to = "../bindings/"))]
#[serde(rename_all = "camelCase")]
pub struct RetrieveResult {
    pub pins: Vec<PinResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-rs", ts(optional))]
    pub current_summary: Option<Summary>,
    pub candidates: Vec<CandidateResult>,
    pub provenance: RetrieveProvenance,
}

/// Search options for a retrieval provider.
// Rust-only advice: kept out of the ts-rs bindings, which copy doc comments.
#[cfg_attr(
    not(feature = "ts-rs"),
    doc = "\n\nWhen building it with a struct literal, end with `..Default::default()` \
           so new optional fields do not break your code."
)]
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS), ts(export, export_to = "../bindings/"))]
#[serde(rename_all = "camelCase")]
pub struct ProviderSearchOptions {
    pub query: String,
    pub scope_ids: ScopeIds,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-rs", ts(optional))]
    pub max_results: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-rs", ts(optional))]
    pub exclude_ids: Option<Vec<Id>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-rs", ts(optional))]
    pub include_redacted: Option<bool>,
    /// How `query` is interpreted. Absent means [`QueryMode::Literal`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-rs", ts(optional))]
    pub query_mode: Option<QueryMode>,
    /// Session ids whose observations and summaries are left out of the
    /// results. Rows with no session id are never excluded. Empty (or
    /// omitted) means no exclusion.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_session_ids: Vec<Id>,
}

/// A single result from a retrieval provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS), ts(export, export_to = "../bindings/"))]
#[serde(rename_all = "camelCase")]
pub struct ProviderSearchResult {
    pub entity: RetrievedEntity,
    pub score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-rs", ts(optional))]
    pub match_context: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retrieve_options_builds_with_default_update() {
        let opts = RetrieveOptions {
            query: "auth".to_owned(),
            ..Default::default()
        };
        assert_eq!(opts.query, "auth");
        assert_eq!(opts.scope_ids, ScopeIds::default());
        assert_eq!(opts.token_budget, None);
        assert_eq!(opts.max_candidates, None);
        assert_eq!(opts.include_redacted, None);
        assert_eq!(opts.query_mode, None);
        assert!(opts.exclude_session_ids.is_empty());
    }

    #[test]
    fn provider_search_options_builds_with_default_update() {
        let opts = ProviderSearchOptions {
            query: "auth".to_owned(),
            ..Default::default()
        };
        assert_eq!(opts.query, "auth");
        assert_eq!(opts.scope_ids, ScopeIds::default());
        assert_eq!(opts.max_results, None);
        assert_eq!(opts.exclude_ids, None);
        assert_eq!(opts.include_redacted, None);
        assert_eq!(opts.query_mode, None);
        assert!(opts.exclude_session_ids.is_empty());
    }
}
