//! Export / import bundle coordination.
//!
//! Ports the TS export pipeline that lived in
//! `packages/kindling-core/src/export/{bundle.ts,restore.ts}` plus the
//! store-level primitives in
//! `packages/kindling-store-sqlite/src/store/export.ts`. The JSON shape of
//! [`ExportBundle`] is byte-compatible with the TS `ExportBundle` so a bundle
//! produced here round-trips through the TS importer and vice versa.
//!
//! Deferred from PORT-006 (the service deliberately shipped without
//! export/import); owned here by PORT-012 because the CLI is the only consumer.
//!
//! # Key-ordering parity
//!
//! `serde_json` is built with `preserve_order` (enabled in this crate's
//! `Cargo.toml`), so struct fields serialize in declaration order. The field
//! order below mirrors the object-literal construction order in the TS source:
//!
//! * dataset: `version, exportedAt, scope, observations, capsules, summaries,
//!   pins` (the `exportDatabase` return literal).
//! * bundle: `bundleVersion, exportedAt, dataset` with `metadata` appended
//!   **after** `dataset` (TS sets `bundle.metadata` only when present, after the
//!   literal is built).
//!
//! `scope` and `metadata` are omitted entirely when absent — matching TS, which
//! never serializes them as `null` (an undefined property is dropped by
//! `JSON.stringify`).

use std::time::Duration;

use serde::{Deserialize, Serialize};

use kindling_store::generic::{
    insert_generic_event, list_generic_events, select_generic_event, tombstone_generic_event,
    StoredGenericEvent,
};
use kindling_store::{Durable, DurableWriteError, StoreError};
use kindling_types::{
    validate_event_key, validate_schema_name, validate_scope_value, Capsule, GenericEventReceipt,
    GenericEventScope, Observation, Pin, ScopeIds, Summary, Timestamp, ValidationError,
    GENERIC_EVENT_ENVELOPE_VERSION, GENERIC_EVENT_MAX_PAYLOAD_BYTES,
};

use crate::error::{ServiceError, ServiceResult};
use crate::filter::rules::GENERIC_EVENT_DETECTOR_VERSION;
use crate::generic_event::compute_generic_event_digest;
use crate::service::now_ms;
use crate::validation::validate_imported_summary;
use crate::KindlingService;

/// Bundle format version. Mirrors the TS `bundleVersion`/`version` literals.
/// A bundle with no generic events keeps this version and is byte-identical
/// to a 0.4 bundle.
pub const BUNDLE_VERSION: &str = "1.0";

/// Bundle version for a bundle carrying generic events or tombstones
/// (KINTEG-015b). 0.4 readers reject it loudly.
pub const BUNDLE_VERSION_GENERIC: &str = "2.0";

/// Busy timeout for an import that writes generic events (today's 5 s).
const IMPORT_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Options for [`KindlingService::export`].
///
/// Mirrors the union of TS `ExportBundleOptions` (`scope`, `metadata`) and the
/// store-level `ExportOptions` (`includeRedacted`, `limit`). `exported_at` is
/// injected explicitly (rather than read from a clock) so exports are
/// deterministic and testable — the CLI passes the timestamp it stamps into the
/// default output filename.
#[derive(Debug, Clone, Default)]
pub struct ExportBundleOptions {
    /// Optional scope filter applied to every entity.
    pub scope: Option<ScopeIds>,
    /// Include redacted observations (TS default: false).
    pub include_redacted: bool,
    /// Maximum observations to export.
    pub limit: Option<u32>,
    /// Optional bundle metadata (serialized verbatim as a JSON object).
    pub metadata: Option<serde_json::Map<String, serde_json::Value>>,
    /// Export timestamp stamped into both the bundle and the dataset.
    pub exported_at: Timestamp,
    /// Leave generic events out (the bundle then stays `"1.0"`). For viewers
    /// such as `kindling browse`, which never touch generic events; a portable
    /// export keeps the default, `false`.
    pub omit_generic_events: bool,
}

/// The entity dataset inside an [`ExportBundle`]. Mirrors the TS `ExportDataset`
/// shape returned by `exportDatabase`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportDataset {
    /// Schema version for forward compatibility (`"1.0"`).
    pub version: String,
    /// Export timestamp (epoch ms).
    pub exported_at: Timestamp,
    /// Scope filter applied, when any. Omitted from JSON when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ScopeIds>,
    /// Observations ordered `ts ASC, id ASC`.
    pub observations: Vec<Observation>,
    /// Capsules ordered `opened_at ASC, id ASC`.
    pub capsules: Vec<Capsule>,
    /// Summaries ordered `created_at ASC, id ASC`.
    pub summaries: Vec<Summary>,
    /// Pins ordered `created_at ASC, id ASC`.
    pub pins: Vec<Pin>,
    /// Generic events, live and tombstoned, ordered `committed_at ASC,
    /// event_id ASC`. Omitted when there are none; present only in `"2.0"`
    /// bundles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generic_events: Option<Vec<ExportedGenericEvent>>,
}

/// A generic-event payload in a bundle: padded strict base64.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GenericPayload(
    #[serde(with = "kindling_types::generic_event::base64_bytes")] pub Vec<u8>,
);

/// One generic event in a `"2.0"` bundle.
///
/// A live row is `{eventId, envelopeVersion, schemaName, schemaVersion, key,
/// scope, digest, committedAt, detectorVersion, payload}`. A tombstone is
/// `{…, committedAt, redacted: true, redactedAt, detectorVersion}` with no
/// payload. Field order here produces both shapes.
///
/// Unknown fields are accepted and dropped, not rejected, so a bundle from a
/// later 0.x that adds optional row fields (for example a tombstone's
/// `redactedBy`) still imports here. The shape check in
/// [`ExportBundle::validate`] still requires exactly one of the two shapes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedGenericEvent {
    pub event_id: String,
    pub envelope_version: u32,
    pub schema_name: String,
    pub schema_version: u32,
    pub key: String,
    pub scope: GenericEventScope,
    pub digest: String,
    pub committed_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redacted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redacted_at: Option<Timestamp>,
    pub detector_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<GenericPayload>,
}

impl ExportedGenericEvent {
    fn from_stored(row: StoredGenericEvent) -> Self {
        let r = row.receipt;
        Self {
            event_id: r.event_id,
            envelope_version: r.envelope_version,
            schema_name: r.schema_name,
            schema_version: r.schema_version,
            key: r.key,
            scope: r.scope,
            digest: r.digest,
            committed_at: r.committed_at,
            redacted: row.redacted_at.map(|_| true),
            redacted_at: row.redacted_at,
            detector_version: row.detector_version,
            payload: row.payload.map(GenericPayload),
        }
    }

    fn to_stored(&self) -> StoredGenericEvent {
        StoredGenericEvent {
            receipt: GenericEventReceipt {
                event_id: self.event_id.clone(),
                envelope_version: self.envelope_version,
                schema_name: self.schema_name.clone(),
                schema_version: self.schema_version,
                key: self.key.clone(),
                scope: self.scope.clone(),
                digest: self.digest.clone(),
                committed_at: self.committed_at,
            },
            payload: self.payload.as_ref().map(|p| p.0.clone()),
            redacted_at: self.redacted_at,
            detector_version: self.detector_version,
        }
    }

    fn is_tombstone(&self) -> bool {
        self.redacted_at.is_some()
    }

    /// Exactly one of the two shapes: live (payload, no redaction fields) or
    /// tombstone (`redacted: true`, `redactedAt`, no payload).
    fn well_formed(&self) -> bool {
        matches!(
            (self.redacted, self.redacted_at, &self.payload),
            (None, None, Some(_)) | (Some(true), Some(_), None)
        )
    }

    /// For a live row: whether the digest matches the payload it carries.
    fn digest_matches(&self) -> bool {
        match &self.payload {
            Some(payload) => {
                compute_generic_event_digest(
                    &self.schema_name,
                    self.schema_version,
                    &self.scope,
                    &payload.0,
                ) == self.digest
            }
            None => true,
        }
    }

    /// Why this row could never have been created by a keyed append, if it
    /// could not: the same grammar and limits, so an imported row stays
    /// reachable by lookup, forget and append.
    fn violation(&self) -> Option<String> {
        // Receipt fields a later lookup, forget or 409 hands back verbatim.
        // A tombstone's digest cannot be recomputed, so check its shape too.
        let id = &self.event_id;
        if id.is_empty() || id.len() > 64 || !id.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
            return Some("eventId must be 1..=64 visible ASCII characters".to_string());
        }
        let hex = self.digest.strip_prefix("sha256:").unwrap_or("");
        if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Some(
                "digest must be sha256: followed by 64 lowercase hex characters".to_string(),
            );
        }
        if self.committed_at < 0 || self.redacted_at.is_some_and(|at| at < 0) {
            return Some("committedAt and redactedAt must not be negative".to_string());
        }
        if self.envelope_version != GENERIC_EVENT_ENVELOPE_VERSION {
            return Some(format!(
                "unsupported envelopeVersion {}",
                self.envelope_version
            ));
        }
        if let Err(e) = validate_schema_name(&self.schema_name) {
            return Some(e.message);
        }
        if self.schema_version < 1 {
            return Some("schemaVersion must be >= 1".to_string());
        }
        if let Err(e) = validate_event_key(&self.key) {
            return Some(e.message);
        }
        let project = &self.scope.project_id;
        if project.len() != 12
            || !project
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Some("scope.projectId must be 12 lowercase hex characters".to_string());
        }
        for (field, value) in [
            ("scope.sessionId", &self.scope.session_id),
            ("scope.repoId", &self.scope.repo_id),
            ("scope.agentId", &self.scope.agent_id),
            ("scope.userId", &self.scope.user_id),
            ("scope.taskId", &self.scope.task_id),
        ] {
            if let Some(value) = value {
                if let Err(e) = validate_scope_value(field, value) {
                    return Some(e.message);
                }
            }
        }
        if let Some(payload) = &self.payload {
            let len = payload.0.len() as u64;
            if len == 0 || len > GENERIC_EVENT_MAX_PAYLOAD_BYTES {
                return Some(format!(
                    "payload is {len} bytes; allowed 1..={GENERIC_EVENT_MAX_PAYLOAD_BYTES}"
                ));
            }
        }
        None
    }

    fn describe(&self) -> String {
        format!(
            "generic event key {:?} (schema {:?})",
            self.key, self.schema_name
        )
    }
}

fn generic_error(message: String) -> ServiceError {
    ServiceError::Validation(vec![ValidationError {
        field: "dataset.genericEvents".to_string(),
        message,
        value: None,
    }])
}

fn in_scope(scope: &GenericEventScope, filter: &ScopeIds) -> bool {
    // Same columns as the entity export filters (task is provenance only).
    [
        (&filter.session_id, &scope.session_id),
        (&filter.repo_id, &scope.repo_id),
        (&filter.agent_id, &scope.agent_id),
        (&filter.user_id, &scope.user_id),
    ]
    .into_iter()
    .all(|(want, have)| want.is_none() || want == have)
}

/// A portable export bundle. JSON-compatible with the TS `ExportBundle`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportBundle {
    /// Bundle format version (`"1.0"`).
    pub bundle_version: String,
    /// Export timestamp (epoch ms).
    pub exported_at: Timestamp,
    /// The entity dataset.
    pub dataset: ExportDataset,
    /// Optional metadata. Declared **after** `dataset` to match the TS field
    /// order; omitted from JSON when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Map<String, serde_json::Value>>,
}

/// Summary statistics for an [`ExportBundle`]. Mirrors the TS `ExportStats`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportStats {
    pub observations: usize,
    pub capsules: usize,
    pub summaries: usize,
    pub pins: usize,
    /// Length of the compact JSON serialization (`JSON.stringify(bundle).length`
    /// in TS — UTF-16 code units there, bytes here; equal for ASCII-only data).
    pub total_size: usize,
}

/// Options for [`KindlingService::import`]. Mirrors the TS `ImportOptions`.
#[derive(Debug, Clone, Default)]
pub struct ImportOptions {
    /// Validate only; do not write. Mirrors the TS `dryRun`.
    pub dry_run: bool,
}

/// Result of an import. Mirrors the TS `ImportResult`, including the `dryRun`
/// flag echoed back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub observations: usize,
    pub capsules: usize,
    pub summaries: usize,
    pub pins: usize,
    pub errors: Vec<String>,
    pub dry_run: bool,
    /// Generic-event rows written (live rows and tombstones). On a dry run,
    /// the rows in the bundle. Omitted from JSON when zero.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub generic_events: usize,
    /// Rows written as tombstones (inserted, or a live row redacted by an
    /// incoming tombstone). On a dry run, the tombstones in the bundle.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub generic_events_redacted: usize,
    /// Bundle rows screened by an older detector version than this binary's.
    /// Imports are not re-screened.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub generic_events_older_detector: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl ExportBundle {
    /// Serialize to JSON. `pretty` switches between compact (single line, TS
    /// `JSON.stringify(bundle, null, 0)`) and 2-space pretty printing.
    pub fn to_json(&self, pretty: bool) -> ServiceResult<String> {
        let json = if pretty {
            serde_json::to_string_pretty(self)?
        } else {
            serde_json::to_string(self)?
        };
        Ok(json)
    }

    /// Parse a bundle from JSON, validating its structure (version + required
    /// arrays). Mirrors `deserializeBundle` + `validateBundle`.
    pub fn from_json(json: &str) -> ServiceResult<Self> {
        let bundle: ExportBundle = serde_json::from_str(json)?;
        bundle.validate()?;
        Ok(bundle)
    }

    /// Structural validation. Errors mirror the messages produced by the TS
    /// `validateBundle` for the version checks (the array/required-field checks
    /// are enforced statically by the typed deserialization above).
    pub fn validate(&self) -> ServiceResult<()> {
        if self.bundle_version != BUNDLE_VERSION && self.bundle_version != BUNDLE_VERSION_GENERIC {
            return Err(crate::ServiceError::Validation(vec![
                kindling_types::ValidationError {
                    field: "bundleVersion".to_string(),
                    message: format!("Unsupported bundle version: {}", self.bundle_version),
                    value: None,
                },
            ]));
        }
        if self.dataset.version != self.bundle_version {
            return Err(crate::ServiceError::Validation(vec![
                kindling_types::ValidationError {
                    field: "dataset.version".to_string(),
                    message: format!("Unsupported schema version: {}", self.dataset.version),
                    value: None,
                },
            ]));
        }
        if let Some(rows) = &self.dataset.generic_events {
            if self.bundle_version == BUNDLE_VERSION {
                return Err(generic_error(
                    "a \"1.0\" bundle cannot carry genericEvents".to_string(),
                ));
            }
            if let Some(bad) = rows.iter().find(|r| !r.well_formed()) {
                return Err(generic_error(format!(
                    "{} is neither a live row nor a tombstone",
                    bad.describe()
                )));
            }
        }
        Ok(())
    }

    /// Bundle statistics (entity counts + serialized size). Mirrors
    /// `getBundleStats`.
    pub fn stats(&self) -> ServiceResult<ExportStats> {
        let total_size = serde_json::to_string(self)?.len();
        Ok(ExportStats {
            observations: self.dataset.observations.len(),
            capsules: self.dataset.capsules.len(),
            summaries: self.dataset.summaries.len(),
            pins: self.dataset.pins.len(),
            total_size,
        })
    }
}

impl KindlingService {
    /// Build an export bundle from the store. Ports `createExportBundle`:
    /// reads each entity table in deterministic order, applies the optional
    /// scope/redaction/limit filters, and wraps the dataset with bundle
    /// metadata.
    pub fn export(&self, options: ExportBundleOptions) -> ServiceResult<ExportBundle> {
        let scope = options.scope.as_ref();
        let observations =
            self.store()
                .export_observations(scope, options.include_redacted, options.limit)?;
        let capsules = self.store().export_capsules(scope)?;
        // Redacted summaries (GH-365) follow redacted observations: left out
        // unless `include_redacted`.
        let summaries = self
            .store()
            .export_summaries(scope, options.include_redacted)?;
        let pins = self.store().export_pins(scope)?;
        // Tombstones are always exported, whatever `include_redacted` says,
        // and `limit` never truncates generic events.
        let stored = if options.omit_generic_events {
            Vec::new()
        } else {
            list_generic_events(self.store().connection())?
        };
        let generic: Vec<ExportedGenericEvent> = stored
            .into_iter()
            .filter(|row| scope.is_none_or(|s| in_scope(&row.receipt.scope, s)))
            .map(ExportedGenericEvent::from_stored)
            .collect();
        let (version, generic_events) = if generic.is_empty() {
            (BUNDLE_VERSION, None)
        } else {
            (BUNDLE_VERSION_GENERIC, Some(generic))
        };

        let dataset = ExportDataset {
            version: version.to_string(),
            exported_at: options.exported_at,
            scope: options.scope,
            observations,
            capsules,
            summaries,
            pins,
            generic_events,
        };

        Ok(ExportBundle {
            bundle_version: version.to_string(),
            exported_at: options.exported_at,
            dataset,
            metadata: options.metadata,
        })
    }

    /// Restore a bundle into the store. Ports `restoreFromBundle` +
    /// `importDatabase`: validates structure, short-circuits on `dry_run`, and
    /// otherwise imports every entity in a single transaction with
    /// `INSERT OR IGNORE` semantics (existing ids are skipped, not overwritten).
    /// This is a partial import, not an all-or-nothing restore: successful
    /// entities commit even when other entities fail. Each capsule and its
    /// ordered observation links are atomic. Failed entities are collected in
    /// `errors` and excluded from the counts; fix their dependencies and retry
    /// the bundle to import them without overwriting successful entities.
    ///
    /// Each summary is checked against the write-path summary rules (non-blank
    /// `capsuleId` and `content`, confidence in `[0, 1]`, non-negative
    /// `createdAt`), and a summary whose `createdAt` is more than 5 minutes
    /// after the import time is rejected rather than clamped. A rejected
    /// summary is skipped and reported in `errors`; the rest of the bundle
    /// still imports. A dry run applies the same summary checks. Observations,
    /// capsules and pins are not validated beyond the store's own constraints.
    ///
    /// A bundle carrying generic events (`"2.0"`) is different for those rows:
    /// every live row's digest is recomputed, and every generic-event check
    /// runs before any entity write, inside one fully synced transaction. A
    /// mismatch, or a row that conflicts with a stored one, fails the whole
    /// import naming the key, and nothing is written. The precedence rules:
    /// an incoming live row matching a stored live row or tombstone is
    /// skipped (never resurrected); an incoming tombstone redacts a matching
    /// live row (the one way an import changes a stored row) and is skipped
    /// over a matching tombstone. Imports are not re-screened by the detector.
    ///
    /// Summary validation is a per-entity check, like the store's own
    /// constraints, and keeps the partial-import rule even in a `"2.0"`
    /// bundle: a rejected summary is skipped and reported in `errors`, and
    /// never fails the generic-event transaction.
    pub fn import(
        &self,
        bundle: &ExportBundle,
        options: ImportOptions,
    ) -> ServiceResult<ImportResult> {
        self.import_at(bundle, options, now_ms())
    }

    /// [`Self::import`] with an explicit import time `now` (epoch
    /// milliseconds), against which summary `createdAt` values are checked.
    pub fn import_at(
        &self,
        bundle: &ExportBundle,
        options: ImportOptions,
        now: Timestamp,
    ) -> ServiceResult<ImportResult> {
        // Validate structure first (matches restoreFromBundle's pre-check). On
        // a bad version, TS returns the validation errors with zero counts
        // rather than throwing.
        if let Err(crate::ServiceError::Validation(errors)) = bundle.validate() {
            return Ok(ImportResult {
                errors: errors.into_iter().map(|e| e.message).collect(),
                ..ImportResult::empty(options.dry_run)
            });
        }

        // Summaries are checked up front (no store access needed), so a dry
        // run reports the same summary rejections a real import would.
        let mut errors: Vec<String> = Vec::new();
        let valid_summaries: Vec<&Summary> = bundle
            .dataset
            .summaries
            .iter()
            .filter(|summary| match validate_imported_summary(summary, now) {
                Ok(()) => true,
                Err(problems) => {
                    let messages: Vec<String> = problems.into_iter().map(|e| e.message).collect();
                    errors.push(format!(
                        "Failed to import summary {}: {}",
                        summary.id,
                        messages.join("; ")
                    ));
                    false
                }
            })
            .collect();

        let generic = bundle.dataset.generic_events.as_deref().unwrap_or(&[]);
        let older_detector = generic
            .iter()
            .filter(|row| row.detector_version < GENERIC_EVENT_DETECTOR_VERSION)
            .count();
        // Row grammar and limits first, then digests: either fails the whole
        // import naming the key, before anything is written.
        let invalid = generic
            .iter()
            .find_map(|row| {
                row.violation()
                    .map(|why| format!("{} is invalid: {why}", row.describe()))
            })
            .or_else(|| {
                let mut seen = std::collections::HashSet::new();
                generic
                    .iter()
                    .find(|row| !seen.insert(&row.event_id))
                    .map(|row| {
                        format!(
                            "{} reuses eventId {:?} from another row",
                            row.describe(),
                            row.event_id
                        )
                    })
            })
            .or_else(|| {
                generic
                    .iter()
                    .find(|row| !row.digest_matches())
                    .map(|row| format!("{} does not match its digest", row.describe()))
            });

        if options.dry_run {
            return Ok(ImportResult {
                observations: bundle.dataset.observations.len(),
                capsules: bundle.dataset.capsules.len(),
                summaries: valid_summaries.len(),
                pins: bundle.dataset.pins.len(),
                errors: errors.into_iter().chain(invalid).collect(),
                generic_events: generic.len(),
                generic_events_redacted: generic.iter().filter(|r| r.is_tombstone()).count(),
                generic_events_older_detector: older_detector,
                ..ImportResult::empty(true)
            });
        }

        if generic.is_empty() {
            // Today's path, unchanged: partial apply, 5 s busy timeout.
            let counts = self
                .store()
                .transaction(|_| self.import_entities(bundle, &valid_summaries, &mut errors))?;
            return Ok(ImportResult::from_counts(counts, errors));
        }

        if let Some(why) = invalid {
            return Err(generic_error(format!("{why}; nothing was imported")));
        }

        let outcome = self.store().durable_write(IMPORT_BUSY_TIMEOUT, |tx| {
            let mut written = 0usize;
            let mut redacted = 0usize;
            for row in generic {
                let incoming = row.to_stored();
                let existing = select_generic_event(tx, &row.schema_name, &row.key)?;
                match existing {
                    None => {
                        let id_taken: bool = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM generic_events WHERE event_id = ?1)",
                            [&row.event_id],
                            |r| r.get(0),
                        )?;
                        if id_taken {
                            return Ok(Durable::Rollback(Err(format!(
                                "{} reuses eventId {:?} of a stored row under another key; \
                                 nothing was imported",
                                row.describe(),
                                row.event_id
                            ))));
                        }
                        insert_generic_event(tx, &incoming)?;
                        written += 1;
                        if row.is_tombstone() {
                            redacted += 1;
                        }
                    }
                    Some(stored)
                        if stored.receipt.scope == row.scope
                            && stored.receipt.digest == row.digest =>
                    {
                        if let (Some(at), None) = (row.redacted_at, stored.redacted_at) {
                            tombstone_generic_event(tx, &stored.receipt.event_id, at)?;
                            redacted += 1;
                        }
                    }
                    Some(_) => {
                        return Ok(Durable::Rollback(Err(format!(
                            "{} conflicts with a stored row (different scope or digest); \
                             nothing was imported",
                            row.describe()
                        ))));
                    }
                }
            }
            let counts = self.import_entities(bundle, &valid_summaries, &mut errors)?;
            Ok(Durable::Commit(Ok((counts, written, redacted))))
        });

        let (counts, written, redacted) = match outcome {
            Ok(Ok(done)) => done,
            Ok(Err(conflict)) => return Err(generic_error(conflict)),
            Err(err) => return Err(import_write_error(err)),
        };
        Ok(ImportResult {
            generic_events: written,
            generic_events_redacted: redacted,
            generic_events_older_detector: older_detector,
            ..ImportResult::from_counts(counts, errors)
        })
    }

    /// Import every entity with `INSERT OR IGNORE` semantics, collecting
    /// per-entity failures. Only `summaries_to_import` (the summaries that
    /// passed validation) are written. Runs inside the caller's transaction.
    fn import_entities(
        &self,
        bundle: &ExportBundle,
        summaries_to_import: &[&Summary],
        errors: &mut Vec<String>,
    ) -> Result<(usize, usize, usize, usize), StoreError> {
        let store = self.store();
        let mut observations = 0usize;
        let mut capsules = 0usize;
        let mut summaries = 0usize;
        let mut pins = 0usize;

        for obs in &bundle.dataset.observations {
            match store.import_observation(obs) {
                Ok(true) => observations += 1,
                Ok(false) => {}
                Err(err) => errors.push(format!("Failed to import observation {}: {err}", obs.id)),
            }
        }
        for capsule in &bundle.dataset.capsules {
            match store.import_capsule(capsule) {
                Ok(true) => capsules += 1,
                Ok(false) => {}
                Err(err) => errors.push(format!("Failed to import capsule {}: {err}", capsule.id)),
            }
        }
        for summary in summaries_to_import {
            match store.import_summary(summary) {
                Ok(true) => summaries += 1,
                Ok(false) => {}
                Err(err) => errors.push(format!("Failed to import summary {}: {err}", summary.id)),
            }
        }
        for pin in &bundle.dataset.pins {
            match store.import_pin(pin) {
                Ok(true) => pins += 1,
                Ok(false) => {}
                Err(err) => errors.push(format!("Failed to import pin {}: {err}", pin.id)),
            }
        }

        Ok((observations, capsules, summaries, pins))
    }
}

impl ImportResult {
    fn empty(dry_run: bool) -> Self {
        Self {
            observations: 0,
            capsules: 0,
            summaries: 0,
            pins: 0,
            errors: Vec::new(),
            dry_run,
            generic_events: 0,
            generic_events_redacted: 0,
            generic_events_older_detector: 0,
        }
    }

    fn from_counts(counts: (usize, usize, usize, usize), errors: Vec<String>) -> Self {
        let (observations, capsules, summaries, pins) = counts;
        Self {
            observations,
            capsules,
            summaries,
            pins,
            errors,
            ..Self::empty(false)
        }
    }
}

/// Map a failed fully synced import to a service error. Everything before
/// COMMIT wrote nothing; a COMMIT-step error or panic leaves it unknown.
fn import_write_error(err: DurableWriteError) -> ServiceError {
    let store_err = match err {
        DurableWriteError::Busy(e) | DurableWriteError::Full(e) => StoreError::Sqlite(e),
        DurableWriteError::BeforeCommit(e) => e,
        DurableWriteError::NotDurable => StoreError::Io(std::io::Error::other(
            "synchronous=FULL could not be confirmed; nothing was imported",
        )),
        DurableWriteError::Commit(e) => StoreError::Io(std::io::Error::other(format!(
            "commit failed, so whether the import was applied is unknown: {e}"
        ))),
        DurableWriteError::Panicked => StoreError::Io(std::io::Error::other(
            "the import panicked; whether it was applied is unknown",
        )),
    };
    ServiceError::Store(store_err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kindling_types::{
        Capsule, CapsuleStatus, CapsuleType, Observation, ObservationKind, Pin, PinTargetType,
        Summary,
    };

    fn seeded() -> KindlingService {
        let service = KindlingService::open_in_memory().unwrap();
        let store = service.store();
        store
            .insert_observation(&Observation {
                id: "o1".into(),
                kind: ObservationKind::Message,
                content: "hi".into(),
                provenance: serde_json::Map::new(),
                ts: 10,
                scope_ids: ScopeIds::default(),
                redacted: false,
            })
            .unwrap();
        store
            .create_capsule(&Capsule {
                id: "c1".into(),
                kind: CapsuleType::Session,
                intent: "i".into(),
                status: CapsuleStatus::Closed,
                opened_at: 5,
                closed_at: Some(20),
                scope_ids: ScopeIds::default(),
                observation_ids: vec![],
                summary_id: None,
            })
            .unwrap();
        store
            .insert_summary(&Summary {
                id: "s1".into(),
                capsule_id: "c1".into(),
                content: "sum".into(),
                confidence: 0.5,
                created_at: 15,
                evidence_refs: vec![],
            })
            .unwrap();
        store
            .insert_pin(&Pin {
                id: "p1".into(),
                target_type: PinTargetType::Observation,
                target_id: "o1".into(),
                reason: None,
                created_at: 12,
                expires_at: None,
                scope_ids: ScopeIds::default(),
            })
            .unwrap();
        service
    }

    fn export_opts() -> ExportBundleOptions {
        ExportBundleOptions {
            scope: None,
            include_redacted: false,
            limit: None,
            metadata: None,
            exported_at: 100,
            omit_generic_events: false,
        }
    }

    #[test]
    fn export_then_import_into_fresh_store_round_trips() {
        let bundle = seeded().export(export_opts()).unwrap();

        let dest = KindlingService::open_in_memory().unwrap();
        let result = dest.import(&bundle, ImportOptions::default()).unwrap();
        assert_eq!(result.observations, 1);
        assert_eq!(result.capsules, 1);
        assert_eq!(result.summaries, 1);
        assert_eq!(result.pins, 1);
        assert!(result.errors.is_empty());
        assert!(!result.dry_run);

        // Re-exporting the destination yields the same dataset.
        let re = dest.export(export_opts()).unwrap();
        assert_eq!(re.dataset.observations, bundle.dataset.observations);
        assert_eq!(re.dataset.capsules, bundle.dataset.capsules);
        assert_eq!(re.dataset.summaries, bundle.dataset.summaries);
        assert_eq!(re.dataset.pins, bundle.dataset.pins);
    }

    #[test]
    fn import_is_idempotent() {
        let bundle = seeded().export(export_opts()).unwrap();
        let dest = KindlingService::open_in_memory().unwrap();
        dest.import(&bundle, ImportOptions::default()).unwrap();
        let again = dest.import(&bundle, ImportOptions::default()).unwrap();
        assert_eq!(again.observations, 0);
        assert_eq!(again.capsules, 0);
        assert_eq!(again.summaries, 0);
        assert_eq!(again.pins, 0);
    }

    #[test]
    fn import_repairs_links_for_existing_capsule() {
        let mut bundle = seeded().export(export_opts()).unwrap();
        bundle.dataset.capsules[0].observation_ids = vec!["o1".into()];
        let dest = KindlingService::open_in_memory().unwrap();
        dest.store()
            .create_capsule(&bundle.dataset.capsules[0])
            .unwrap();

        let repaired = dest.import(&bundle, ImportOptions::default()).unwrap();
        assert_eq!(repaired.observations, 1);
        assert_eq!(repaired.capsules, 1);
        assert!(repaired.errors.is_empty());

        let restored = dest.export(export_opts()).unwrap();
        assert_eq!(
            restored.dataset.capsules[0].observation_ids,
            bundle.dataset.capsules[0].observation_ids
        );

        let again = dest.import(&bundle, ImportOptions::default()).unwrap();
        assert_eq!((again.observations, again.capsules), (0, 0));
        assert!(again.errors.is_empty());
    }

    #[test]
    fn partial_import_rolls_back_failed_capsule_and_can_retry() {
        let mut bundle = seeded().export(export_opts()).unwrap();
        bundle.dataset.capsules[0].observation_ids = vec!["o1".into(), "missing".into()];
        let dest = KindlingService::open_in_memory().unwrap();
        let result = dest.import(&bundle, ImportOptions::default()).unwrap();
        assert_eq!(result.observations, 1);
        assert_eq!(result.capsules, 0);
        assert_eq!(result.summaries, 0);
        assert_eq!(result.pins, 1);
        assert_eq!(result.errors.len(), 2);
        let partial = dest.export(export_opts()).unwrap();
        assert_eq!(partial.dataset.observations.len(), 1);
        assert!(partial.dataset.capsules.is_empty());
        assert!(partial.dataset.summaries.is_empty());

        // Repair the missing dependency and retry the same capsule. Existing
        // successful entities are skipped; the complete ordered links survive.
        let mut missing = bundle.dataset.observations[0].clone();
        missing.id = "missing".into();
        missing.content = "second observation".into();
        bundle.dataset.observations.push(missing);
        let retry = dest.import(&bundle, ImportOptions::default()).unwrap();
        assert_eq!(retry.observations, 1);
        assert_eq!(retry.capsules, 1);
        assert_eq!(retry.summaries, 1);
        assert_eq!(retry.pins, 0);
        assert!(retry.errors.is_empty());
        let restored = dest.export(export_opts()).unwrap();
        assert_eq!(
            restored.dataset.capsules[0].observation_ids,
            vec!["o1", "missing"]
        );
        let again = dest.import(&bundle, ImportOptions::default()).unwrap();
        assert_eq!(
            (
                again.observations,
                again.capsules,
                again.summaries,
                again.pins
            ),
            (0, 0, 0, 0)
        );
        assert!(again.errors.is_empty());
    }

    #[test]
    fn dry_run_counts_without_writing() {
        let bundle = seeded().export(export_opts()).unwrap();
        let dest = KindlingService::open_in_memory().unwrap();
        let result = dest
            .import(&bundle, ImportOptions { dry_run: true })
            .unwrap();
        assert!(result.dry_run);
        assert_eq!(result.observations, 1);
        // Nothing persisted.
        assert_eq!(dest.store().database_stats().unwrap().observations, 0);
    }

    #[test]
    fn bad_version_returns_errors_not_panic() {
        let mut bundle = seeded().export(export_opts()).unwrap();
        bundle.dataset.version = "9.9".into();
        let dest = KindlingService::open_in_memory().unwrap();
        let result = dest.import(&bundle, ImportOptions::default()).unwrap();
        assert_eq!(result.observations, 0);
        assert!(result.errors.iter().any(|e| e.contains("9.9")));
    }

    #[test]
    fn import_rejects_far_future_summary_but_imports_the_rest() {
        let mut bundle = seeded().export(export_opts()).unwrap();
        bundle.dataset.summaries[0].created_at = i64::MAX / 2;
        let dest = KindlingService::open_in_memory().unwrap();
        let result = dest.import(&bundle, ImportOptions::default()).unwrap();
        assert_eq!(result.summaries, 0);
        assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
        assert!(result.errors[0].contains("s1"), "{:?}", result.errors);
        assert!(
            result.errors[0].contains("5 minutes"),
            "{:?}",
            result.errors
        );
        assert_eq!(
            (result.observations, result.capsules, result.pins),
            (1, 1, 1)
        );
        assert!(dest
            .export(export_opts())
            .unwrap()
            .dataset
            .summaries
            .is_empty());
    }

    /// Fixed import time for the summary-validation tests.
    const NOW: Timestamp = 1_000_000;
    const FIVE_MINUTES: Timestamp = 5 * 60 * 1000;

    fn import_now(bundle: &ExportBundle, dry_run: bool) -> (KindlingService, ImportResult) {
        let dest = KindlingService::open_in_memory().unwrap();
        let result = dest
            .import_at(bundle, ImportOptions { dry_run }, NOW)
            .unwrap();
        (dest, result)
    }

    #[test]
    fn import_rejects_summary_just_past_the_skew_tolerance() {
        let mut bundle = seeded().export(export_opts()).unwrap();
        bundle.dataset.summaries[0].created_at = NOW + FIVE_MINUTES + 1;
        let (dest, result) = import_now(&bundle, false);
        assert_eq!(result.summaries, 0);
        assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
        assert!(result.errors[0].starts_with("Failed to import summary s1: "));
        assert!(result.errors[0].contains("more than 5 minutes after the import time"));
        assert_eq!(
            (result.observations, result.capsules, result.pins),
            (1, 1, 1)
        );
        assert!(dest
            .export(export_opts())
            .unwrap()
            .dataset
            .summaries
            .is_empty());
    }

    #[test]
    fn import_accepts_summary_exactly_at_the_skew_tolerance() {
        let mut bundle = seeded().export(export_opts()).unwrap();
        bundle.dataset.summaries[0].created_at = NOW + FIVE_MINUTES;
        let (_, result) = import_now(&bundle, false);
        assert_eq!(result.summaries, 1);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
    }

    /// An expected error fragment and the mutation that triggers it.
    type SummaryCase = (&'static str, fn(&mut Summary));

    /// Summaries the write path would refuse, beyond the future-time rule.
    fn write_path_summary_cases() -> [SummaryCase; 4] {
        [
            ("content cannot be empty", |s| s.content = "  ".into()),
            ("capsuleId cannot be empty", |s| s.capsule_id = "".into()),
            ("createdAt must be non-negative", |s| s.created_at = -1),
            ("confidence must be between 0.0 and 1.0", |s| {
                s.confidence = 1.5
            }),
        ]
    }

    #[test]
    fn import_rejects_summaries_that_fail_write_path_validation() {
        for (message, mutate) in write_path_summary_cases() {
            let mut bundle = seeded().export(export_opts()).unwrap();
            mutate(&mut bundle.dataset.summaries[0]);
            let (_, result) = import_now(&bundle, false);
            assert_eq!(result.summaries, 0, "{message}");
            assert_eq!(
                result.errors,
                vec![format!("Failed to import summary s1: {message}")]
            );
        }
    }

    #[test]
    fn import_keeps_valid_summaries_when_another_is_rejected() {
        let mut bundle = seeded().export(export_opts()).unwrap();
        let mut future = bundle.dataset.summaries[0].clone();
        future.id = "s-future".into();
        future.created_at = NOW + FIVE_MINUTES + 1;
        bundle.dataset.summaries.push(future);
        let (dest, result) = import_now(&bundle, false);
        assert_eq!(result.summaries, 1);
        assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
        assert!(result.errors[0].contains("s-future"));
        let restored = dest.export(export_opts()).unwrap().dataset.summaries;
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].id, "s1");
    }

    #[test]
    fn dry_run_reports_the_same_summary_rejections_without_writing() {
        let mut bundle = seeded().export(export_opts()).unwrap();
        let mut future = bundle.dataset.summaries[0].clone();
        future.id = "s-future".into();
        future.created_at = NOW + FIVE_MINUTES + 1;
        bundle.dataset.summaries.push(future);
        let (dest, dry) = import_now(&bundle, true);
        assert!(dry.dry_run);
        assert_eq!(
            (dry.observations, dry.capsules, dry.summaries, dry.pins),
            (1, 1, 1, 1)
        );
        assert_eq!(dry.errors.len(), 1, "{:?}", dry.errors);
        assert!(dry.errors[0].contains("s-future"));
        let stats = dest.store().database_stats().unwrap();
        assert_eq!(stats.observations, 0);
        assert!(dest
            .export(export_opts())
            .unwrap()
            .dataset
            .summaries
            .is_empty());

        let (_, real) = import_now(&bundle, false);
        assert_eq!(real.summaries, dry.summaries);
        assert_eq!(real.errors, dry.errors);
    }

    #[test]
    fn rejected_future_summary_cannot_become_the_current_summary() {
        let mut bundle = seeded().export(export_opts()).unwrap();
        let mut capsule = bundle.dataset.capsules[0].clone();
        capsule.id = "c2".into();
        bundle.dataset.capsules.push(capsule);
        let mut future = bundle.dataset.summaries[0].clone();
        future.id = "s-future".into();
        future.capsule_id = "c2".into();
        future.content = "stale future summary".into();
        future.created_at = NOW + 365 * 24 * 60 * 60 * 1000;
        bundle.dataset.summaries.push(future);

        let (dest, result) = import_now(&bundle, false);
        assert_eq!((result.capsules, result.summaries), (2, 1));
        let retrieved = dest
            .retrieve_at(
                kindling_types::RetrieveOptions {
                    query: "anything".into(),
                    scope_ids: ScopeIds::default(),
                    token_budget: None,
                    max_candidates: None,
                    include_redacted: None,
                    query_mode: None,
                    ..Default::default()
                },
                NOW,
            )
            .unwrap();
        assert_eq!(
            retrieved.current_summary.map(|s| s.id).as_deref(),
            Some("s1")
        );
    }

    #[test]
    fn export_respects_scope_filter() {
        let service = KindlingService::open_in_memory().unwrap();
        let scoped = ScopeIds {
            session_id: Some("keep".into()),
            ..Default::default()
        };
        let other = ScopeIds {
            session_id: Some("drop".into()),
            ..Default::default()
        };
        for (id, scope) in [("a", &scoped), ("b", &other)] {
            service
                .store()
                .insert_observation(&Observation {
                    id: id.into(),
                    kind: ObservationKind::Message,
                    content: id.into(),
                    provenance: serde_json::Map::new(),
                    ts: 1,
                    scope_ids: scope.clone(),
                    redacted: false,
                })
                .unwrap();
        }
        let bundle = service
            .export(ExportBundleOptions {
                scope: Some(scoped),
                ..export_opts()
            })
            .unwrap();
        assert_eq!(bundle.dataset.observations.len(), 1);
        assert_eq!(bundle.dataset.observations[0].id, "a");
    }

    // ===== generic events (KINTEG-015b) =====

    const PID: &str = "0123456789ab";

    fn ge(key: &str, payload: &[u8]) -> kindling_types::GenericEvent {
        kindling_types::GenericEvent {
            envelope_version: 1,
            schema_name: "example.audit".into(),
            schema_version: 3,
            key: key.into(),
            scope_ids: ScopeIds::default(),
            payload: payload.to_vec(),
        }
    }

    fn append(
        svc: &mut KindlingService,
        key: &str,
        payload: &[u8],
    ) -> kindling_types::GenericEventReceipt {
        match svc
            .append_generic_event(PID, &ge(key, payload), 100)
            .unwrap()
        {
            crate::KeyedAppend::Inserted(r) => r,
            other => panic!("expected Inserted, got {other:?}"),
        }
    }

    fn lookup(svc: &mut KindlingService, key: &str) -> kindling_types::GenericEventLookup {
        svc.lookup_generic_event("example.audit", key).unwrap()
    }

    /// `seeded()` plus a live row `a` and a tombstone `b`.
    fn seeded_with_generic() -> (KindlingService, kindling_types::GenericEventReceipt) {
        let mut svc = seeded();
        let a = append(&mut svc, "a", br#"{"k":"v"}"#);
        append(&mut svc, "b", b"gone");
        svc.forget_generic_event("example.audit", "b", 200).unwrap();
        (svc, a)
    }

    fn keys(value: &serde_json::Value) -> Vec<&str> {
        value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect()
    }

    #[test]
    fn without_generic_events_the_bundle_stays_1_0_and_omits_the_field() {
        let bundle = seeded().export(export_opts()).unwrap();
        assert_eq!(bundle.bundle_version, "1.0");
        assert_eq!(bundle.dataset.version, "1.0");
        assert!(bundle.dataset.generic_events.is_none());
        assert!(!bundle.to_json(false).unwrap().contains("genericEvents"));
    }

    #[test]
    fn generic_events_make_a_2_0_bundle_with_tombstones_in_spec_key_order() {
        let (svc, _) = seeded_with_generic();
        let mut opts = export_opts();
        opts.include_redacted = false;
        opts.limit = Some(0);
        let bundle = svc.export(opts).unwrap();
        assert_eq!(bundle.bundle_version, "2.0");
        assert_eq!(bundle.dataset.version, "2.0");
        let json: serde_json::Value =
            serde_json::from_str(&bundle.to_json(false).unwrap()).unwrap();
        let rows = json["dataset"]["genericEvents"].as_array().unwrap();
        assert_eq!(
            rows.len(),
            2,
            "tombstones and live rows, never truncated by limit"
        );
        let by_key = |k: &str| rows.iter().find(|r| r["key"] == k).unwrap();
        let live = by_key("a");
        assert_eq!(
            keys(live),
            [
                "eventId",
                "envelopeVersion",
                "schemaName",
                "schemaVersion",
                "key",
                "scope",
                "digest",
                "committedAt",
                "detectorVersion",
                "payload"
            ]
        );
        assert_eq!(live["payload"], "eyJrIjoidiJ9");
        let tomb = by_key("b");
        assert_eq!(
            keys(tomb),
            [
                "eventId",
                "envelopeVersion",
                "schemaName",
                "schemaVersion",
                "key",
                "scope",
                "digest",
                "committedAt",
                "redacted",
                "redactedAt",
                "detectorVersion"
            ]
        );
        assert_eq!(tomb["redacted"], true);
        assert_eq!(tomb["redactedAt"], 200);
        assert_eq!(keys(&json["dataset"]).last(), Some(&"genericEvents"));
    }

    #[test]
    fn a_scope_filtered_export_filters_generic_events_too() {
        let (svc, _) = seeded_with_generic();
        let mut opts = export_opts();
        opts.scope = Some(ScopeIds {
            session_id: Some("elsewhere".into()),
            ..Default::default()
        });
        let bundle = svc.export(opts).unwrap();
        assert!(bundle.dataset.generic_events.is_none());
        assert_eq!(bundle.bundle_version, "1.0");
    }

    #[test]
    fn a_1_0_bundle_carrying_generic_events_is_rejected() {
        let (svc, _) = seeded_with_generic();
        let json = svc.export(export_opts()).unwrap().to_json(false).unwrap();
        let downgraded = json.replace("\"2.0\"", "\"1.0\"");
        assert!(ExportBundle::from_json(&downgraded).is_err());
        assert!(ExportBundle::from_json(&json).is_ok());
    }

    #[test]
    fn a_malformed_generic_row_is_rejected() {
        let (svc, _) = seeded_with_generic();
        let json = svc.export(export_opts()).unwrap().to_json(false).unwrap();
        // A tombstone that still carries a payload.
        let bad = json.replace(
            "\"redactedAt\":200,",
            "\"redactedAt\":200,\"payload\":\"AA==\",",
        );
        assert_ne!(bad, json);
        assert!(ExportBundle::from_json(&bad).is_err());
    }

    #[test]
    fn import_round_trips_generic_events_and_keeps_the_original_project_id() {
        let (svc, a) = seeded_with_generic();
        let bundle = svc.export(export_opts()).unwrap();
        let mut target = KindlingService::open_in_memory().unwrap();
        let result = target.import(&bundle, ImportOptions::default()).unwrap();
        assert_eq!(result.generic_events, 2);
        assert_eq!(result.generic_events_redacted, 1);
        assert_eq!(result.observations, 1);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        match lookup(&mut target, "a") {
            kindling_types::GenericEventLookup::Found { receipt, payload } => {
                assert_eq!(receipt, a);
                assert_eq!(payload, br#"{"k":"v"}"#);
            }
            other => panic!("expected Found, got {other:?}"),
        }
        assert!(matches!(
            lookup(&mut target, "b"),
            kindling_types::GenericEventLookup::Redacted {
                redacted_at: 200,
                ..
            }
        ));
        let again = target.import(&bundle, ImportOptions::default()).unwrap();
        assert_eq!(
            (again.generic_events, again.generic_events_redacted),
            (0, 0)
        );
    }

    #[test]
    fn a_digest_mismatch_on_the_last_row_writes_nothing() {
        let mut svc = seeded();
        append(&mut svc, "first", b"1");
        append(&mut svc, "last", b"2");
        let mut bundle = svc.export(export_opts()).unwrap();
        let rows = bundle.dataset.generic_events.as_mut().unwrap();
        // Commit order puts "last" after "first" whatever the random event ids.
        let last = rows.iter_mut().find(|r| r.key == "last").unwrap();
        last.committed_at = 999;
        last.payload = Some(GenericPayload(b"tampered".to_vec()));
        rows.sort_by_key(|r| r.committed_at);
        let mut target = KindlingService::open_in_memory().unwrap();
        let err = target
            .import(&bundle, ImportOptions::default())
            .unwrap_err();
        assert!(err.to_string().contains("last"), "names the key: {err}");
        assert_eq!(target.store().database_stats().unwrap().observations, 0);
        assert_eq!(
            lookup(&mut target, "first"),
            kindling_types::GenericEventLookup::NotFound
        );
    }

    #[test]
    fn the_import_precedence_table_holds() {
        let mut source = KindlingService::open_in_memory().unwrap();
        for key in ["l1", "l2", "t1", "t2"] {
            append(&mut source, key, key.as_bytes());
        }
        let all_live = source.export(export_opts()).unwrap();
        source
            .forget_generic_event("example.audit", "l2", 300)
            .unwrap();
        source
            .forget_generic_event("example.audit", "t2", 300)
            .unwrap();
        let after = source.export(export_opts()).unwrap();

        let mut target = KindlingService::open_in_memory().unwrap();
        target.import(&all_live, ImportOptions::default()).unwrap();
        target
            .forget_generic_event("example.audit", "t1", 400)
            .unwrap();
        target
            .forget_generic_event("example.audit", "t2", 400)
            .unwrap();

        // Incoming: l1 live, l2 tombstone, t1 live, t2 tombstone.
        let result = target.import(&after, ImportOptions::default()).unwrap();
        assert_eq!(
            (result.generic_events, result.generic_events_redacted),
            (0, 1)
        );
        use kindling_types::GenericEventLookup as L;
        assert!(
            matches!(lookup(&mut target, "l1"), L::Found { .. }),
            "live vs live: skip"
        );
        assert!(
            matches!(
                lookup(&mut target, "l2"),
                L::Redacted {
                    redacted_at: 300,
                    ..
                }
            ),
            "tombstone redacts live"
        );
        assert!(
            matches!(
                lookup(&mut target, "t1"),
                L::Redacted {
                    redacted_at: 400,
                    ..
                }
            ),
            "never resurrect"
        );
        assert!(
            matches!(
                lookup(&mut target, "t2"),
                L::Redacted {
                    redacted_at: 400,
                    ..
                }
            ),
            "tombstone vs tombstone: skip"
        );

        // A different digest under an existing key fails the whole import.
        append(&mut target, "c", b"x");
        let mut other = KindlingService::open_in_memory().unwrap();
        append(&mut other, "c", b"y");
        append(&mut other, "d", b"new");
        let mut conflicting = other.export(export_opts()).unwrap();
        // Put the conflict after the new row, so a partial write would show.
        let rows = conflicting.dataset.generic_events.as_mut().unwrap();
        rows.iter_mut().find(|r| r.key == "c").unwrap().committed_at = 999;
        rows.sort_by_key(|r| r.committed_at);
        assert_eq!(rows[0].key, "d");
        let err = target
            .import(&conflicting, ImportOptions::default())
            .unwrap_err();
        assert!(err.to_string().contains("\"c\""), "names the key: {err}");
        assert_eq!(lookup(&mut target, "d"), L::NotFound, "all or nothing");
    }

    #[test]
    fn dry_run_reports_generic_counts_and_writes_nothing() {
        let (svc, _) = seeded_with_generic();
        let bundle = svc.export(export_opts()).unwrap();
        let mut target = KindlingService::open_in_memory().unwrap();
        let result = target
            .import(&bundle, ImportOptions { dry_run: true })
            .unwrap();
        assert!(result.dry_run);
        assert_eq!(
            (result.generic_events, result.generic_events_redacted),
            (2, 1)
        );
        assert_eq!(
            lookup(&mut target, "a"),
            kindling_types::GenericEventLookup::NotFound
        );
    }

    #[test]
    fn rows_from_an_older_detector_are_reported() {
        let (svc, _) = seeded_with_generic();
        let mut bundle = svc.export(export_opts()).unwrap();
        bundle.dataset.generic_events.as_mut().unwrap()[0].detector_version = 0;
        let target = KindlingService::open_in_memory().unwrap();
        let result = target.import(&bundle, ImportOptions::default()).unwrap();
        assert_eq!(result.generic_events_older_detector, 1);
    }

    #[test]
    fn import_result_json_omits_zero_generic_counters() {
        let bundle = seeded().export(export_opts()).unwrap();
        let result = KindlingService::open_in_memory()
            .unwrap()
            .import(&bundle, ImportOptions::default())
            .unwrap();
        let json = serde_json::to_string(&result).unwrap();
        assert!(!json.contains("generic"), "{json}");
    }

    #[test]
    fn a_tombstone_whose_scope_differs_fails_even_with_a_matching_digest() {
        // A tombstone's digest cannot be recomputed, so scope is checked too.
        let mut source = KindlingService::open_in_memory().unwrap();
        append(&mut source, "k", b"x");
        let mut target = KindlingService::open_in_memory().unwrap();
        target
            .import(
                &source.export(export_opts()).unwrap(),
                ImportOptions::default(),
            )
            .unwrap();
        source
            .forget_generic_event("example.audit", "k", 500)
            .unwrap();
        let mut bundle = source.export(export_opts()).unwrap();
        bundle.dataset.generic_events.as_mut().unwrap()[0]
            .scope
            .session_id = Some("moved".into());
        let err = target
            .import(&bundle, ImportOptions::default())
            .unwrap_err();
        assert!(err.to_string().contains("\"k\""), "{err}");
        assert!(matches!(
            lookup(&mut target, "k"),
            kindling_types::GenericEventLookup::Found { .. }
        ));
    }

    #[test]
    fn rows_with_fields_from_a_later_version_still_import() {
        let (svc, _) = seeded_with_generic();
        let json = svc.export(export_opts()).unwrap().to_json(false).unwrap();
        let later = json.replace(
            "\"redacted\":true,",
            "\"redacted\":true,\"redactedBy\":\"anvil\",",
        );
        assert_ne!(later, json);
        let bundle = ExportBundle::from_json(&later).unwrap();
        let target = KindlingService::open_in_memory().unwrap();
        let result = target.import(&bundle, ImportOptions::default()).unwrap();
        assert_eq!(
            (result.generic_events, result.generic_events_redacted),
            (2, 1)
        );
    }

    #[test]
    fn omit_generic_events_keeps_a_1_0_bundle_for_viewers() {
        let (svc, _) = seeded_with_generic();
        let mut opts = export_opts();
        opts.omit_generic_events = true;
        let bundle = svc.export(opts).unwrap();
        assert_eq!(bundle.bundle_version, "1.0");
        assert!(bundle.dataset.generic_events.is_none());
        assert_eq!(bundle.dataset.observations.len(), 1);
    }

    #[test]
    fn import_rejects_rows_the_append_path_could_never_create() {
        let (svc, _) = seeded_with_generic();
        let good = svc.export(export_opts()).unwrap();
        type Mutate = fn(&mut ExportedGenericEvent);
        let cases: [(&str, Mutate); 7] = [
            ("bad key", |r| r.key = "has space".into()),
            ("bad schema name", |r| r.schema_name = "Bad Name".into()),
            ("envelope version", |r| r.envelope_version = 99),
            ("schema version 0", |r| r.schema_version = 0),
            ("empty scope id", |r| {
                r.scope.session_id = Some(String::new())
            }),
            ("project id", |r| r.scope.project_id = "not-hex".into()),
            ("payload too large", |r| {
                r.payload = Some(GenericPayload(vec![b'x'; 262_145]));
            }),
        ];
        for (name, mutate) in cases {
            let mut bundle = good.clone();
            let row = bundle
                .dataset
                .generic_events
                .as_mut()
                .unwrap()
                .iter_mut()
                .find(|r| r.key == "a")
                .unwrap();
            mutate(row);
            let mut target = KindlingService::open_in_memory().unwrap();
            assert!(
                target.import(&bundle, ImportOptions::default()).is_err(),
                "{name} must fail the import"
            );
            assert_eq!(
                lookup(&mut target, "b"),
                kindling_types::GenericEventLookup::NotFound,
                "{name}: nothing written"
            );
        }
    }

    #[test]
    fn import_rejects_malformed_receipt_fields_on_any_row() {
        let (svc, _) = seeded_with_generic();
        let good = svc.export(export_opts()).unwrap();
        type Mutate = fn(&mut ExportedGenericEvent);
        // "b" is the tombstone: its digest cannot be recomputed.
        let cases: [(&str, &str, Mutate); 6] = [
            ("huge eventId", "b", |r| r.event_id = "x".repeat(5_000)),
            ("control char in eventId", "b", |r| {
                r.event_id = "id\u{1b}[31m".into()
            }),
            ("empty eventId", "a", |r| r.event_id = String::new()),
            ("malformed digest", "b", |r| {
                r.digest = "not-a-digest".into()
            }),
            ("negative committedAt", "b", |r| r.committed_at = -5),
            ("negative redactedAt", "b", |r| r.redacted_at = Some(-9)),
        ];
        for (name, key, mutate) in cases {
            let mut bundle = good.clone();
            let row = bundle
                .dataset
                .generic_events
                .as_mut()
                .unwrap()
                .iter_mut()
                .find(|r| r.key == key)
                .unwrap();
            mutate(row);
            let mut target = KindlingService::open_in_memory().unwrap();
            let err = target
                .import(&bundle, ImportOptions::default())
                .expect_err(name);
            assert!(
                err.to_string().contains(&format!("{key:?}")),
                "{name}: names the key: {err}"
            );
            assert_eq!(
                lookup(&mut target, "a"),
                kindling_types::GenericEventLookup::NotFound,
                "{name}: nothing written"
            );
        }
    }

    #[test]
    fn duplicate_event_ids_fail_naming_the_key() {
        let (svc, _) = seeded_with_generic();
        // Within the bundle.
        let mut bundle = svc.export(export_opts()).unwrap();
        let rows = bundle.dataset.generic_events.as_mut().unwrap();
        let a_id = rows.iter().find(|r| r.key == "a").unwrap().event_id.clone();
        rows.iter_mut().find(|r| r.key == "b").unwrap().event_id = a_id.clone();
        let target = KindlingService::open_in_memory().unwrap();
        let err = target
            .import(&bundle, ImportOptions::default())
            .unwrap_err();
        assert!(err.to_string().contains("eventId"), "{err}");

        // Against a stored row under another key.
        let target = KindlingService::open_in_memory().unwrap();
        target
            .import(
                &svc.export(export_opts()).unwrap(),
                ImportOptions::default(),
            )
            .unwrap();
        let mut other = KindlingService::open_in_memory().unwrap();
        append(&mut other, "z", b"zz");
        let mut clash = other.export(export_opts()).unwrap();
        clash.dataset.generic_events.as_mut().unwrap()[0].event_id = a_id;
        let err = target.import(&clash, ImportOptions::default()).unwrap_err();
        assert!(err.to_string().contains("\"z\""), "names the key: {err}");
    }

    // ===== summary validation in "2.0" bundles (#366) =====

    fn future_summary(s: &mut Summary) {
        s.created_at = NOW + FIVE_MINUTES + 1;
    }

    /// Every summary rejection, the future-time rule first.
    fn invalid_summary_cases() -> impl Iterator<Item = SummaryCase> {
        let future: SummaryCase = ("more than 5 minutes after the import time", future_summary);
        std::iter::once(future).chain(write_path_summary_cases())
    }

    /// A "2.0" bundle (live row `a`, tombstone `b`, the seeded entities) plus
    /// one extra summary `s-bad` changed by `mutate`.
    fn v2_bundle_with_bad_summary(mutate: fn(&mut Summary)) -> ExportBundle {
        let (svc, _) = seeded_with_generic();
        let mut bundle = svc.export(export_opts()).unwrap();
        assert_eq!(bundle.bundle_version, "2.0");
        let mut extra = bundle.dataset.summaries[0].clone();
        extra.id = "s-bad".into();
        mutate(&mut extra);
        bundle.dataset.summaries.push(extra);
        bundle
    }

    fn assert_nothing_written(target: &mut KindlingService, what: &str) {
        let stats = target.store().database_stats().unwrap();
        assert_eq!(
            (
                stats.observations,
                stats.capsules,
                stats.summaries,
                stats.pins
            ),
            (0, 0, 0, 0),
            "{what}: entities written"
        );
        for key in ["a", "b"] {
            assert_eq!(
                lookup(target, key),
                kindling_types::GenericEventLookup::NotFound,
                "{what}: {key} written"
            );
        }
    }

    #[test]
    fn v2_import_skips_an_invalid_summary_and_commits_everything_else() {
        for (message, mutate) in invalid_summary_cases() {
            let bundle = v2_bundle_with_bad_summary(mutate);
            let mut target = KindlingService::open_in_memory().unwrap();
            let result = target
                .import_at(&bundle, ImportOptions::default(), NOW)
                .unwrap();
            assert_eq!(result.errors.len(), 1, "{message}: {:?}", result.errors);
            assert!(
                result.errors[0].starts_with("Failed to import summary s-bad: "),
                "{message}: {:?}",
                result.errors
            );
            assert!(
                result.errors[0].contains(message),
                "{message}: {:?}",
                result.errors
            );
            assert_eq!(
                (
                    result.observations,
                    result.capsules,
                    result.summaries,
                    result.pins
                ),
                (1, 1, 1, 1),
                "{message}"
            );
            assert_eq!(
                (result.generic_events, result.generic_events_redacted),
                (2, 1),
                "{message}"
            );
            let ids: Vec<String> = target
                .export(export_opts())
                .unwrap()
                .dataset
                .summaries
                .into_iter()
                .map(|s| s.id)
                .collect();
            assert_eq!(ids, vec!["s1".to_string()], "{message}");
            assert!(matches!(
                lookup(&mut target, "a"),
                kindling_types::GenericEventLookup::Found { .. }
            ));
            assert!(matches!(
                lookup(&mut target, "b"),
                kindling_types::GenericEventLookup::Redacted { .. }
            ));
            // Re-import is idempotent and still reports the rejection.
            let again = target
                .import_at(&bundle, ImportOptions::default(), NOW)
                .unwrap();
            assert_eq!(
                (again.summaries, again.generic_events, again.errors.len()),
                (0, 0, 1),
                "{message}: re-import"
            );
        }
    }

    #[test]
    fn v2_invalid_generic_row_fails_the_whole_import_despite_an_invalid_summary() {
        for variant in 0..4 {
            let mut bundle = v2_bundle_with_bad_summary(future_summary);
            let mut target = KindlingService::open_in_memory().unwrap();
            let rows = bundle.dataset.generic_events.as_mut().unwrap();
            let expect = match variant {
                0 => {
                    let a = rows.iter_mut().find(|r| r.key == "a").unwrap();
                    a.payload = Some(GenericPayload(b"tampered".to_vec()));
                    "digest"
                }
                1 => {
                    rows.iter_mut().find(|r| r.key == "a").unwrap().key = "has space".into();
                    "invalid"
                }
                2 => {
                    let a_id = rows.iter().find(|r| r.key == "a").unwrap().event_id.clone();
                    rows.iter_mut().find(|r| r.key == "b").unwrap().event_id = a_id;
                    "eventId"
                }
                _ => {
                    // Found inside the transaction, against a stored row.
                    append(&mut target, "a", b"different payload");
                    "conflicts with a stored row"
                }
            };
            let err = target
                .import_at(&bundle, ImportOptions::default(), NOW)
                .unwrap_err();
            assert!(err.to_string().contains(expect), "variant {variant}: {err}");
            if variant == 3 {
                let stats = target.store().database_stats().unwrap();
                assert_eq!(
                    (
                        stats.observations,
                        stats.capsules,
                        stats.summaries,
                        stats.pins
                    ),
                    (0, 0, 0, 0),
                    "variant {variant}: entities written"
                );
                assert_eq!(
                    lookup(&mut target, "b"),
                    kindling_types::GenericEventLookup::NotFound
                );
            } else {
                assert_nothing_written(&mut target, &format!("variant {variant}"));
            }
        }
    }

    #[test]
    fn v2_dry_run_reports_summary_errors_and_generic_findings_without_writing() {
        // Invalid summary, valid generic rows.
        let bundle = v2_bundle_with_bad_summary(future_summary);
        let mut target = KindlingService::open_in_memory().unwrap();
        let dry = target
            .import_at(&bundle, ImportOptions { dry_run: true }, NOW)
            .unwrap();
        assert!(dry.dry_run);
        assert_eq!(
            (dry.observations, dry.capsules, dry.summaries, dry.pins),
            (1, 1, 1, 1)
        );
        assert_eq!((dry.generic_events, dry.generic_events_redacted), (2, 1));
        assert_eq!(dry.errors.len(), 1, "{:?}", dry.errors);
        assert!(dry.errors[0].contains("s-bad"));
        assert_nothing_written(&mut target, "dry run");
        let real = target
            .import_at(&bundle, ImportOptions::default(), NOW)
            .unwrap();
        assert_eq!(real.errors, dry.errors, "dry-run parity of errors");
        assert_eq!(real.summaries, dry.summaries, "dry-run parity of summaries");

        // Invalid summary and invalid generic row: both reported, no Err.
        let mut bundle = v2_bundle_with_bad_summary(future_summary);
        bundle
            .dataset
            .generic_events
            .as_mut()
            .unwrap()
            .iter_mut()
            .find(|r| r.key == "a")
            .unwrap()
            .payload = Some(GenericPayload(b"tampered".to_vec()));
        let mut target = KindlingService::open_in_memory().unwrap();
        let dry = target
            .import_at(&bundle, ImportOptions { dry_run: true }, NOW)
            .unwrap();
        assert_eq!(dry.errors.len(), 2, "{:?}", dry.errors);
        assert!(dry.errors[0].contains("s-bad"), "{:?}", dry.errors);
        assert!(dry.errors[1].contains("digest"), "{:?}", dry.errors);
        assert_eq!(dry.summaries, 1);
        assert_nothing_written(&mut target, "dry run with an invalid generic row");
    }

    #[test]
    fn v2_tombstone_precedence_holds_with_an_invalid_summary_in_the_bundle() {
        use kindling_types::GenericEventLookup as L;
        let mut source = seeded();
        append(&mut source, "l", b"live");
        let live_export = source.export(export_opts()).unwrap();
        let mut bad = live_export.dataset.summaries[0].clone();
        bad.id = "s-bad".into();
        future_summary(&mut bad);

        // Incoming live row against a stored tombstone: never resurrected.
        let mut live_bundle = live_export.clone();
        live_bundle.dataset.summaries.push(bad.clone());
        let mut target = KindlingService::open_in_memory().unwrap();
        target
            .import_at(&live_export, ImportOptions::default(), NOW)
            .unwrap();
        target
            .forget_generic_event("example.audit", "l", 400)
            .unwrap();
        let result = target
            .import_at(&live_bundle, ImportOptions::default(), NOW)
            .unwrap();
        assert_eq!(
            (result.generic_events, result.generic_events_redacted),
            (0, 0)
        );
        assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
        assert!(matches!(
            lookup(&mut target, "l"),
            L::Redacted {
                redacted_at: 400,
                ..
            }
        ));

        // Incoming tombstone against a stored live row: redacts; the summary
        // is still rejected.
        let mut target = KindlingService::open_in_memory().unwrap();
        target
            .import_at(&live_export, ImportOptions::default(), NOW)
            .unwrap();
        assert!(matches!(lookup(&mut target, "l"), L::Found { .. }));
        source
            .forget_generic_event("example.audit", "l", 300)
            .unwrap();
        let mut tomb_bundle = source.export(export_opts()).unwrap();
        tomb_bundle.dataset.summaries.push(bad);
        let result = target
            .import_at(&tomb_bundle, ImportOptions::default(), NOW)
            .unwrap();
        assert_eq!(
            (result.generic_events, result.generic_events_redacted),
            (0, 1)
        );
        assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
        assert!(matches!(
            lookup(&mut target, "l"),
            L::Redacted {
                redacted_at: 300,
                ..
            }
        ));
    }
}
