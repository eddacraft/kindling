//! Integration tests for the retrieval orchestrator.
//!
//! Mirrors the `retrieve` block of
//! `packages/kindling-core/test/retrieval.spec.ts`, using a mock provider for
//! orchestration-only behaviour and the real store throughout.

use kindling_provider::{retrieve_at, ProviderResult, RetrievalProvider};
use kindling_store::SqliteKindlingStore;
use kindling_types::{
    Observation, ObservationKind, Pin, PinTargetType, ProviderSearchOptions, ProviderSearchResult,
    RetrieveOptions, RetrievedEntity, ScopeIds, Summary, Timestamp,
};

const NOW: Timestamp = 1_700_000_000_000;

/// Mock provider mirroring `MockProvider` in retrieval.spec.ts: returns
/// pre-seeded results, honouring `exclude_ids` and `max_results`.
struct MockProvider {
    results: Vec<ProviderSearchResult>,
}

impl RetrievalProvider for MockProvider {
    fn name(&self) -> &str {
        "mock-provider"
    }

    fn search(
        &self,
        options: &ProviderSearchOptions,
        _now: Timestamp,
    ) -> ProviderResult<Vec<ProviderSearchResult>> {
        let exclude = options.exclude_ids.clone().unwrap_or_default();
        let mut filtered: Vec<ProviderSearchResult> = self
            .results
            .iter()
            .filter(|r| !exclude.contains(&entity_id(&r.entity).to_string()))
            .cloned()
            .collect();
        if let Some(max) = options.max_results {
            filtered.truncate(max as usize);
        }
        Ok(filtered)
    }
}

fn entity_id(entity: &RetrievedEntity) -> &str {
    match entity {
        RetrievedEntity::Observation(obs) => &obs.id,
        RetrievedEntity::Summary(sum) => &sum.id,
    }
}

fn session_scope(session_id: &str) -> ScopeIds {
    ScopeIds {
        session_id: Some(session_id.to_string()),
        ..ScopeIds::default()
    }
}

fn observation(id: &str, content: &str, redacted: bool) -> Observation {
    Observation {
        id: id.to_string(),
        kind: ObservationKind::Message,
        content: content.to_string(),
        provenance: serde_json::Map::new(),
        ts: NOW,
        scope_ids: session_scope("s1"),
        redacted,
    }
}

fn pin(
    id: &str,
    target_type: PinTargetType,
    target_id: &str,
    expires_at: Option<Timestamp>,
) -> Pin {
    Pin {
        id: id.to_string(),
        target_type,
        target_id: target_id.to_string(),
        reason: None,
        created_at: NOW,
        expires_at,
        scope_ids: session_scope("s1"),
    }
}

fn summary(id: &str, capsule_id: &str, content: &str) -> Summary {
    Summary {
        id: id.to_string(),
        capsule_id: capsule_id.to_string(),
        content: content.to_string(),
        confidence: 0.9,
        created_at: NOW,
        evidence_refs: Vec::new(),
    }
}

fn open_capsule(id: &str, session_id: &str) -> kindling_types::Capsule {
    kindling_types::Capsule {
        id: id.to_string(),
        kind: kindling_types::CapsuleType::Session,
        intent: "Test".to_string(),
        status: kindling_types::CapsuleStatus::Open,
        opened_at: NOW,
        closed_at: None,
        scope_ids: session_scope(session_id),
        observation_ids: Vec::new(),
        summary_id: None,
    }
}

/// A closed capsule with the given scope, closed at `closed_at`.
fn closed_capsule(id: &str, scope_ids: ScopeIds, closed_at: Timestamp) -> kindling_types::Capsule {
    kindling_types::Capsule {
        status: kindling_types::CapsuleStatus::Closed,
        opened_at: closed_at - 1_000,
        closed_at: Some(closed_at),
        scope_ids,
        ..open_capsule(id, "unused")
    }
}

/// A summary created at `created_at`, as `close_capsule` writes it.
fn summary_at(id: &str, capsule_id: &str, content: &str, created_at: Timestamp) -> Summary {
    Summary {
        created_at,
        ..summary(id, capsule_id, content)
    }
}

fn repo_scope(repo_id: &str) -> ScopeIds {
    ScopeIds {
        repo_id: Some(repo_id.to_string()),
        ..ScopeIds::default()
    }
}

/// Insert a closed capsule and its summary.
fn insert_closed_with_summary(
    store: &SqliteKindlingStore,
    capsule_id: &str,
    scope_ids: ScopeIds,
    summary_id: &str,
    created_at: Timestamp,
) {
    store
        .create_capsule(&closed_capsule(capsule_id, scope_ids, created_at))
        .unwrap();
    store
        .insert_summary(&summary_at(
            summary_id,
            capsule_id,
            &format!("summary {summary_id}"),
            created_at,
        ))
        .unwrap();
}

fn current_summary_id(result: &kindling_types::RetrieveResult) -> Option<&str> {
    result.current_summary.as_ref().map(|s| s.id.as_str())
}

fn retrieve_options(query: &str) -> RetrieveOptions {
    RetrieveOptions {
        query: query.to_string(),
        scope_ids: session_scope("s1"),
        token_budget: None,
        max_candidates: None,
        include_redacted: None,
        query_mode: None,
        exclude_session_ids: Vec::new(),
    }
}

fn provider_result(
    entity: RetrievedEntity,
    score: f64,
    context: Option<&str>,
) -> ProviderSearchResult {
    ProviderSearchResult {
        entity,
        score,
        match_context: context.map(String::from),
    }
}

#[test]
fn returns_empty_result_when_no_data_exists() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    let provider = MockProvider { results: vec![] };

    let result = retrieve_at(&store, &provider, &retrieve_options("test query"), NOW).unwrap();

    assert!(result.pins.is_empty());
    assert!(result.current_summary.is_none());
    assert!(result.candidates.is_empty());
    assert_eq!(result.provenance.query, "test query");
    assert_eq!(result.provenance.provider_used, "mock-provider");
}

#[test]
fn includes_active_pins_with_resolved_targets() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .insert_observation(&observation("obs-1", "Pinned message", false))
        .unwrap();
    store
        .insert_pin(&pin("pin-1", PinTargetType::Observation, "obs-1", None))
        .unwrap();
    let provider = MockProvider { results: vec![] };

    let result = retrieve_at(&store, &provider, &retrieve_options("test"), NOW).unwrap();

    assert_eq!(result.pins.len(), 1);
    assert_eq!(result.pins[0].pin.id, "pin-1");
    assert_eq!(entity_id(&result.pins[0].target), "obs-1");
}

#[test]
fn excludes_expired_pins() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .insert_observation(&observation("obs-1", "Expired pin", false))
        .unwrap();
    store
        .insert_pin(&pin(
            "pin-1",
            PinTargetType::Observation,
            "obs-1",
            Some(NOW - 1),
        ))
        .unwrap();
    let provider = MockProvider { results: vec![] };

    let result = retrieve_at(&store, &provider, &retrieve_options("test"), NOW).unwrap();

    assert!(result.pins.is_empty());
}

#[test]
fn excludes_redacted_pins_by_default() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .insert_observation(&observation("obs-1", "[redacted]", true))
        .unwrap();
    store
        .insert_pin(&pin("pin-1", PinTargetType::Observation, "obs-1", None))
        .unwrap();
    let provider = MockProvider { results: vec![] };

    let result = retrieve_at(&store, &provider, &retrieve_options("test"), NOW).unwrap();

    assert!(result.pins.is_empty());
}

#[test]
fn includes_redacted_pins_when_requested() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .insert_observation(&observation("obs-1", "[redacted]", true))
        .unwrap();
    store
        .insert_pin(&pin("pin-1", PinTargetType::Observation, "obs-1", None))
        .unwrap();
    let provider = MockProvider { results: vec![] };

    let mut opts = retrieve_options("test");
    opts.include_redacted = Some(true);
    let result = retrieve_at(&store, &provider, &opts, NOW).unwrap();

    assert_eq!(result.pins.len(), 1);
}

#[test]
fn includes_closed_capsule_summary_as_current_summary() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    insert_closed_with_summary(&store, "cap-1", session_scope("s1"), "sum-1", NOW);
    let provider = MockProvider { results: vec![] };

    let result = retrieve_at(&store, &provider, &retrieve_options("test"), NOW).unwrap();

    assert_eq!(current_summary_id(&result), Some("sum-1"));
}

#[test]
fn current_summary_is_earlier_closed_capsule_while_a_capsule_is_open() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    // The session's earlier capsule closed with a summary...
    insert_closed_with_summary(
        &store,
        "cap-closed",
        session_scope("s1"),
        "sum-closed",
        NOW - 60_000,
    );
    // ...and a newer capsule is open now. An open capsule normally has no
    // summary; give it one (as an import can) to prove it is not used.
    store
        .create_capsule(&open_capsule("cap-open", "s1"))
        .unwrap();
    store
        .insert_summary(&summary_at("sum-open", "cap-open", "still open", NOW))
        .unwrap();
    let provider = MockProvider { results: vec![] };

    let result = retrieve_at(&store, &provider, &retrieve_options("test"), NOW).unwrap();

    assert_eq!(current_summary_id(&result), Some("sum-closed"));
}

#[test]
fn current_summary_is_none_when_scope_has_no_summaries() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .create_capsule(&open_capsule("cap-open", "s1"))
        .unwrap();
    store
        .create_capsule(&closed_capsule("cap-closed", session_scope("s1"), NOW))
        .unwrap();
    let provider = MockProvider { results: vec![] };

    let result = retrieve_at(&store, &provider, &retrieve_options("test"), NOW).unwrap();

    assert!(result.current_summary.is_none());
}

#[test]
fn current_summary_does_not_leak_across_sessions() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    insert_closed_with_summary(
        &store,
        "cap-s1",
        session_scope("s1"),
        "sum-s1",
        NOW - 60_000,
    );
    // Newer, but in another session.
    insert_closed_with_summary(&store, "cap-s2", session_scope("s2"), "sum-s2", NOW);
    let provider = MockProvider { results: vec![] };

    let s1 = retrieve_at(&store, &provider, &retrieve_options("test"), NOW).unwrap();
    assert_eq!(current_summary_id(&s1), Some("sum-s1"));

    let mut opts = retrieve_options("test");
    opts.scope_ids = session_scope("s3");
    let s3 = retrieve_at(&store, &provider, &opts, NOW).unwrap();
    assert!(s3.current_summary.is_none());
}

#[test]
fn current_summary_does_not_leak_across_repos() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    insert_closed_with_summary(&store, "cap-a", repo_scope("repo-a"), "sum-a", NOW - 60_000);
    // Newer, but in another repo.
    insert_closed_with_summary(&store, "cap-b", repo_scope("repo-b"), "sum-b", NOW);
    let provider = MockProvider { results: vec![] };

    let mut opts = retrieve_options("test");
    opts.scope_ids = repo_scope("repo-a");
    let repo_a = retrieve_at(&store, &provider, &opts, NOW).unwrap();
    assert_eq!(current_summary_id(&repo_a), Some("sum-a"));

    opts.scope_ids = repo_scope("repo-c");
    let repo_c = retrieve_at(&store, &provider, &opts, NOW).unwrap();
    assert!(repo_c.current_summary.is_none());
}

#[test]
fn current_summary_is_scoped_without_a_session_id() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    // A new session in repo-a sees the previous session's summary.
    let previous = ScopeIds {
        session_id: Some("s-previous".to_string()),
        repo_id: Some("repo-a".to_string()),
        ..ScopeIds::default()
    };
    insert_closed_with_summary(&store, "cap-prev", previous, "sum-prev", NOW - 60_000);
    insert_closed_with_summary(&store, "cap-b", repo_scope("repo-b"), "sum-b", NOW);
    let provider = MockProvider { results: vec![] };

    let mut opts = retrieve_options("test");
    opts.scope_ids = repo_scope("repo-a");
    let repo_a = retrieve_at(&store, &provider, &opts, NOW).unwrap();
    assert_eq!(current_summary_id(&repo_a), Some("sum-prev"));

    // An unscoped request takes the latest closed summary anywhere.
    opts.scope_ids = ScopeIds::default();
    let unscoped = retrieve_at(&store, &provider, &opts, NOW).unwrap();
    assert_eq!(current_summary_id(&unscoped), Some("sum-b"));
}

#[test]
fn current_summary_tie_breaks_deterministically_on_id() {
    // Insert in both orders: the result must not depend on insertion order.
    for ids in [["sum-a", "sum-b"], ["sum-b", "sum-a"]] {
        let store = SqliteKindlingStore::open_in_memory().unwrap();
        for id in ids {
            insert_closed_with_summary(&store, &format!("cap-{id}"), session_scope("s1"), id, NOW);
        }
        let provider = MockProvider { results: vec![] };

        let result = retrieve_at(&store, &provider, &retrieve_options("test"), NOW).unwrap();

        assert_eq!(current_summary_id(&result), Some("sum-b"));
    }
}

#[test]
fn pinned_latest_summary_is_returned_as_a_pin_not_as_current_summary() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    insert_closed_with_summary(
        &store,
        "cap-old",
        session_scope("s1"),
        "sum-old",
        NOW - 60_000,
    );
    insert_closed_with_summary(&store, "cap-new", session_scope("s1"), "sum-new", NOW);
    store
        .insert_pin(&pin("pin-1", PinTargetType::Summary, "sum-new", None))
        .unwrap();
    let provider = MockProvider { results: vec![] };

    let result = retrieve_at(&store, &provider, &retrieve_options("test"), NOW).unwrap();

    // No entity appears in two tiers: the pin wins, and tier 2 does not fall
    // back to the older summary.
    assert_eq!(result.pins.len(), 1);
    assert_eq!(entity_id(&result.pins[0].target), "sum-new");
    assert!(result.current_summary.is_none());
}

#[test]
fn pinned_older_summary_does_not_suppress_the_latest() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    insert_closed_with_summary(
        &store,
        "cap-old",
        session_scope("s1"),
        "sum-old",
        NOW - 60_000,
    );
    insert_closed_with_summary(&store, "cap-new", session_scope("s1"), "sum-new", NOW);
    store
        .insert_pin(&pin("pin-1", PinTargetType::Summary, "sum-old", None))
        .unwrap();
    let provider = MockProvider { results: vec![] };

    let result = retrieve_at(&store, &provider, &retrieve_options("test"), NOW).unwrap();

    assert_eq!(result.pins.len(), 1);
    assert_eq!(entity_id(&result.pins[0].target), "sum-old");
    assert_eq!(current_summary_id(&result), Some("sum-new"));
}

#[test]
fn observation_pin_with_colliding_id_does_not_suppress_current_summary() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    insert_closed_with_summary(&store, "cap-1", session_scope("s1"), "shared-id", NOW);
    // Observations and summaries live in separate tables, so ids can collide.
    store
        .insert_observation(&observation("shared-id", "Pinned observation", false))
        .unwrap();
    store
        .insert_pin(&pin("pin-1", PinTargetType::Observation, "shared-id", None))
        .unwrap();
    let provider = MockProvider { results: vec![] };

    let result = retrieve_at(&store, &provider, &retrieve_options("test"), NOW).unwrap();

    assert_eq!(result.pins.len(), 1);
    assert!(matches!(
        result.pins[0].target,
        RetrievedEntity::Observation(_)
    ));
    assert_eq!(current_summary_id(&result), Some("shared-id"));
}

#[test]
fn current_summary_is_none_for_empty_string_scope_values() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    insert_closed_with_summary(&store, "cap-1", session_scope("s1"), "sum-1", NOW);
    let provider = MockProvider { results: vec![] };

    let mut opts = retrieve_options("test");
    opts.scope_ids = session_scope("");
    let result = retrieve_at(&store, &provider, &opts, NOW).unwrap();

    assert!(result.current_summary.is_none());
}

#[test]
fn current_summary_requires_every_scope_dimension_to_match() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    let scope = |session: &str, repo: &str| ScopeIds {
        session_id: Some(session.to_string()),
        repo_id: Some(repo.to_string()),
        ..ScopeIds::default()
    };
    insert_closed_with_summary(
        &store,
        "cap-match",
        scope("s1", "repo-a"),
        "sum-match",
        NOW - 60_000,
    );
    // Newer, but each matches only one of the two dimensions.
    insert_closed_with_summary(
        &store,
        "cap-other-repo",
        scope("s1", "repo-b"),
        "sum-other-repo",
        NOW,
    );
    insert_closed_with_summary(
        &store,
        "cap-other-session",
        scope("s2", "repo-a"),
        "sum-other-session",
        NOW,
    );
    let provider = MockProvider { results: vec![] };

    let mut opts = retrieve_options("test");
    opts.scope_ids = scope("s1", "repo-a");
    let result = retrieve_at(&store, &provider, &opts, NOW).unwrap();
    assert_eq!(current_summary_id(&result), Some("sum-match"));

    opts.scope_ids = scope("s2", "repo-b");
    let none = retrieve_at(&store, &provider, &opts, NOW).unwrap();
    assert!(none.current_summary.is_none());
}

#[test]
fn includes_provider_candidates() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    let provider = MockProvider {
        results: vec![provider_result(
            RetrievedEntity::Observation(observation("obs-1", "Provider result", false)),
            0.95,
            Some("exact match"),
        )],
    };

    let result = retrieve_at(&store, &provider, &retrieve_options("test"), NOW).unwrap();

    assert_eq!(result.candidates.len(), 1);
    assert_eq!(entity_id(&result.candidates[0].entity), "obs-1");
    assert_eq!(result.candidates[0].score, 0.95);
}

#[test]
fn excludes_pinned_ids_from_candidates() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .insert_observation(&observation("obs-1", "Pinned", false))
        .unwrap();
    store
        .insert_pin(&pin("pin-1", PinTargetType::Observation, "obs-1", None))
        .unwrap();
    let provider = MockProvider {
        results: vec![
            provider_result(
                RetrievedEntity::Observation(observation("obs-1", "Pinned", false)),
                0.95,
                Some("match 1"),
            ),
            provider_result(
                RetrievedEntity::Observation(observation("obs-2", "Not pinned", false)),
                0.9,
                Some("match 2"),
            ),
        ],
    };

    let result = retrieve_at(&store, &provider, &retrieve_options("test"), NOW).unwrap();

    assert_eq!(result.pins.len(), 1);
    assert_eq!(result.candidates.len(), 1);
    assert_eq!(entity_id(&result.candidates[0].entity), "obs-2");
}

#[test]
fn excludes_current_summary_from_candidates() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .create_capsule(&closed_capsule("cap-1", session_scope("s1"), NOW))
        .unwrap();
    store
        .insert_summary(&summary("sum-1", "cap-1", "Current summary"))
        .unwrap();
    let provider = MockProvider {
        results: vec![provider_result(
            RetrievedEntity::Summary(summary("sum-1", "cap-1", "Current summary")),
            0.95,
            Some("match"),
        )],
    };

    let result = retrieve_at(&store, &provider, &retrieve_options("test"), NOW).unwrap();

    assert!(result.current_summary.is_some());
    assert!(result.candidates.is_empty());
}

#[test]
fn respects_max_candidates_limit() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    let provider = MockProvider {
        results: (1..=5)
            .map(|i| {
                provider_result(
                    RetrievedEntity::Observation(observation(
                        &format!("obs-{i}"),
                        &format!("Message {i}"),
                        false,
                    )),
                    1.0 - 0.1 * f64::from(i),
                    None,
                )
            })
            .collect(),
    };

    let mut opts = retrieve_options("test");
    opts.max_candidates = Some(3);
    let result = retrieve_at(&store, &provider, &opts, NOW).unwrap();

    assert_eq!(result.candidates.len(), 3);
    assert_eq!(result.provenance.total_candidates, 3);
}

#[test]
fn end_to_end_with_local_fts_provider() {
    use kindling_provider::LocalFtsProvider;

    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .create_capsule(&closed_capsule("cap-1", session_scope("s1"), NOW))
        .unwrap();
    store
        .insert_summary(&summary("sum-1", "cap-1", "authentication work summary"))
        .unwrap();
    store
        .insert_observation(&observation(
            "obs-pinned",
            "authentication pinned note",
            false,
        ))
        .unwrap();
    store
        .insert_pin(&pin(
            "pin-1",
            PinTargetType::Observation,
            "obs-pinned",
            None,
        ))
        .unwrap();
    store
        .insert_observation(&observation("obs-hit", "authentication candidate", false))
        .unwrap();

    let provider = LocalFtsProvider::from_store(&store);
    let result = retrieve_at(&store, &provider, &retrieve_options("authentication"), NOW).unwrap();

    // Pinned observation and current summary are tier 0/1, and excluded from
    // candidates; only obs-hit remains a ranked candidate.
    assert_eq!(result.pins.len(), 1);
    assert_eq!(entity_id(&result.pins[0].target), "obs-pinned");
    assert_eq!(
        result.current_summary.as_ref().map(|s| s.id.as_str()),
        Some("sum-1")
    );
    assert_eq!(result.candidates.len(), 1);
    assert_eq!(entity_id(&result.candidates[0].entity), "obs-hit");
    assert_eq!(result.provenance.provider_used, "local-fts");
}

#[test]
fn current_summary_does_not_change_other_candidates_scores() {
    use kindling_provider::LocalFtsProvider;

    // The same observations, with and without a matching closed summary.
    let seed = |with_summary: bool| {
        let store = SqliteKindlingStore::open_in_memory().unwrap();
        for (i, content) in [
            "parser error path refactor",
            "parser parser parser heavy note",
            "unrelated parser mention in a longer sentence about tests",
        ]
        .iter()
        .enumerate()
        {
            let mut obs = observation(&format!("obs-{i}"), content, false);
            obs.ts = NOW - (i as Timestamp) * 86_400_000;
            store.insert_observation(&obs).unwrap();
        }
        if with_summary {
            store
                .create_capsule(&closed_capsule("cap-1", session_scope("s1"), NOW))
                .unwrap();
            store
                .insert_summary(&summary("sum-1", "cap-1", "parser parser summary"))
                .unwrap();
        }
        store
    };
    let with = seed(true);
    let without = seed(false);

    let opts = retrieve_options("parser");
    let a = retrieve_at(&with, &LocalFtsProvider::from_store(&with), &opts, NOW).unwrap();
    let b = retrieve_at(
        &without,
        &LocalFtsProvider::from_store(&without),
        &opts,
        NOW,
    )
    .unwrap();

    assert_eq!(current_summary_id(&a), Some("sum-1"));
    let ranked = |r: &kindling_types::RetrieveResult| {
        r.candidates
            .iter()
            .map(|c| (entity_id(&c.entity).to_string(), c.score))
            .collect::<Vec<_>>()
    };
    assert_eq!(ranked(&a), ranked(&b));
    assert_eq!(a.provenance.total_candidates, b.provenance.total_candidates);
}

/// GH-347: an excluded session's rows leave the ranked candidates, but a pin
/// on one of its observations and its closed capsule's summary (the current
/// summary) are still returned.
#[test]
fn excluded_session_keeps_pins_and_current_summary() {
    use kindling_provider::LocalFtsProvider;

    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .create_capsule(&closed_capsule("cap-1", session_scope("s1"), NOW))
        .unwrap();
    store
        .insert_summary(&summary("sum-1", "cap-1", "authentication work summary"))
        .unwrap();
    store
        .insert_observation(&observation(
            "obs-pinned",
            "authentication pinned note",
            false,
        ))
        .unwrap();
    store
        .insert_pin(&pin(
            "pin-1",
            PinTargetType::Observation,
            "obs-pinned",
            None,
        ))
        .unwrap();
    store
        .insert_observation(&observation("obs-hit", "authentication candidate", false))
        .unwrap();

    let provider = LocalFtsProvider::from_store(&store);
    let options = RetrieveOptions {
        exclude_session_ids: vec!["s1".to_string()],
        ..retrieve_options("authentication")
    };
    let result = retrieve_at(&store, &provider, &options, NOW).unwrap();

    assert_eq!(result.pins.len(), 1);
    assert_eq!(entity_id(&result.pins[0].target), "obs-pinned");
    assert_eq!(current_summary_id(&result), Some("sum-1"));
    assert!(result.candidates.is_empty(), "{:?}", result.candidates);
    assert_eq!(result.provenance.total_candidates, 0);

    // Without the exclusion, obs-hit is the one ranked candidate.
    let result = retrieve_at(&store, &provider, &retrieve_options("authentication"), NOW).unwrap();
    assert_eq!(result.candidates.len(), 1);
    assert_eq!(entity_id(&result.candidates[0].entity), "obs-hit");
}
