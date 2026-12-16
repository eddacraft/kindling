//! Retrieval orchestrator.
//!
//! Combines pins, the current summary, and provider candidates into a
//! unified [`RetrieveResult`]. Mirrors `retrieve` in
//! `packages/kindling-core/src/retrieval/orchestrator.ts`:
//!
//! 1. Active pins (non-evictable, always included)
//! 2. Current summary: the latest closed-capsule summary in scope
//!    (non-evictable if it exists)
//! 3. Provider candidates (ranked, capped at `max_candidates`)
//!
//! Tier 2 deliberately differs from TS, which read the session's open
//! capsule; see `docs/retrieval-contract.md`.
//!
//! Token-budget assembly is deliberately absent: `token_budget` is deprecated
//! and budgeting is a downstream-system responsibility.

use std::time::{SystemTime, UNIX_EPOCH};

use kindling_store::SqliteKindlingStore;
use kindling_types::{
    CandidateResult, Id, PinResult, PinTargetType, RetrieveOptions, RetrieveProvenance,
    RetrieveResult, RetrievedEntity, Timestamp,
};

use crate::error::ProviderResult;
use crate::provider::RetrievalProvider;

/// Default candidate cap when `max_candidates` is not given.
const DEFAULT_MAX_CANDIDATES: u32 = 10;

/// Retrieve relevant context for a query, scored as of the current time.
pub fn retrieve(
    store: &SqliteKindlingStore,
    provider: &impl RetrievalProvider,
    options: &RetrieveOptions,
) -> ProviderResult<RetrieveResult> {
    retrieve_at(store, provider, options, now_ms())
}

/// Retrieve relevant context for a query, scored as of `now` (epoch ms).
///
/// The explicit clock is the only deviation from the TS orchestrator (which
/// reads `Date.now()`); it keeps pin expiry and recency scoring deterministic.
pub fn retrieve_at(
    store: &SqliteKindlingStore,
    provider: &impl RetrievalProvider,
    options: &RetrieveOptions,
    now: Timestamp,
) -> ProviderResult<RetrieveResult> {
    let max_candidates = options.max_candidates.unwrap_or(DEFAULT_MAX_CANDIDATES);
    let include_redacted = options.include_redacted.unwrap_or(false);

    // Step 1: active pins for the scope.
    let pins = store.list_active_pins(Some(&options.scope_ids), Some(now))?;

    // Step 2: resolve pins to their targets.
    let mut pin_results: Vec<PinResult> = Vec::new();
    let mut pinned_ids: Vec<Id> = Vec::new();
    // Pinned summaries that are redacted (GH-365): left out of the pins tier,
    // but remembered for the current-summary rule below.
    let mut redacted_pinned_summaries: Vec<Id> = Vec::new();

    for pin in pins {
        let target = match pin.target_type {
            PinTargetType::Observation => store
                .get_observation_by_id(&pin.target_id)?
                .map(RetrievedEntity::Observation),
            // A redacted summary (GH-365) resolves to nothing, whatever
            // `include_redacted` says, so its pin adds no entry.
            PinTargetType::Summary => {
                let live = store.get_unredacted_summary_by_id(&pin.target_id)?;
                if live.is_none() && store.get_summary_by_id(&pin.target_id)?.is_some() {
                    redacted_pinned_summaries.push(pin.target_id.clone());
                }
                live.map(RetrievedEntity::Summary)
            }
        };

        if let Some(target) = target {
            // Skip redacted observations unless explicitly requested.
            if let RetrievedEntity::Observation(obs) = &target {
                if obs.redacted && !include_redacted {
                    continue;
                }
            }
            let target_id = entity_id(&target).to_string();
            if !pinned_ids.contains(&target_id) {
                pinned_ids.push(target_id);
            }
            pin_results.push(PinResult { pin, target });
        }
    }

    // Step 3: current summary (non-evictable): the latest closed-capsule
    // summary in scope. Summaries are written when a capsule closes, so an
    // open capsule has none to offer. No entity appears in two tiers: when
    // that summary is already pinned it is returned as a pin, and the tier is
    // left empty rather than falling back to an older summary. Redacted
    // summaries are skipped by the store, so the tier falls back past them,
    // except when the newest summary in scope is redacted and pinned: like
    // any pinned current summary, it then leaves the tier empty (GH-365).
    // Match on target type too: observation and summary ids can collide.
    let pinned_redacted_is_newest = !redacted_pinned_summaries.is_empty()
        && store
            .latest_closed_summary_id_including_redacted(&options.scope_ids)?
            .is_some_and(|id| redacted_pinned_summaries.contains(&id));
    let current_summary = if pinned_redacted_is_newest {
        None
    } else {
        store.latest_closed_summary_for_scope(&options.scope_ids)?
    }
    .filter(|summary| {
        !pin_results.iter().any(|result| {
            result.pin.target_type == PinTargetType::Summary && result.pin.target_id == summary.id
        })
    });
    if let Some(summary) = &current_summary {
        if !pinned_ids.contains(&summary.id) {
            pinned_ids.push(summary.id.clone());
        }
    }

    // Step 4: provider candidates, excluding pinned IDs and the current summary.
    let provider_results = provider.search(
        &kindling_types::ProviderSearchOptions {
            query: options.query.clone(),
            scope_ids: options.scope_ids.clone(),
            max_results: Some(max_candidates),
            exclude_ids: Some(pinned_ids),
            include_redacted: Some(include_redacted),
            query_mode: options.query_mode,
            exclude_session_ids: options.exclude_session_ids.clone(),
        },
        now,
    )?;

    // Step 5: convert provider results to candidates.
    let total_candidates = provider_results.len() as u32;
    let candidates: Vec<CandidateResult> = provider_results
        .into_iter()
        .map(|result| CandidateResult {
            entity: result.entity,
            score: result.score,
            match_context: result.match_context,
        })
        .collect();

    // Step 6: provenance.
    let provenance = RetrieveProvenance {
        query: options.query.clone(),
        scope_ids: options.scope_ids.clone(),
        total_candidates,
        returned_candidates: candidates.len() as u32,
        truncated_due_to_token_budget: false,
        provider_used: provider.name().to_string(),
    };

    Ok(RetrieveResult {
        pins: pin_results,
        current_summary,
        candidates,
        provenance,
    })
}

fn entity_id(entity: &RetrievedEntity) -> &str {
    match entity {
        RetrievedEntity::Observation(obs) => &obs.id,
        RetrievedEntity::Summary(sum) => &sum.id,
    }
}

fn now_ms() -> Timestamp {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before Unix epoch")
        .as_millis() as Timestamp
}
