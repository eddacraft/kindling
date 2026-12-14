//! Integration tests for the SQLite store against temporary databases.

use std::path::Path;

use rusqlite::OptionalExtension;

use kindling_types::{
    Capsule, CapsuleStatus, CapsuleType, Observation, ObservationKind, Pin, PinTargetType,
    ScopeIds, Summary,
};

use kindling_store::{schema_version, SqliteKindlingStore, StoreError, StoreOptions};

fn scope(session: &str) -> ScopeIds {
    ScopeIds {
        session_id: Some(session.to_string()),
        repo_id: Some("repo-1".to_string()),
        agent_id: None,
        user_id: None,
        task_id: None,
    }
}

fn observation(id: &str, content: &str, ts: i64, session: &str) -> Observation {
    Observation {
        id: id.to_string(),
        kind: ObservationKind::ToolCall,
        content: content.to_string(),
        provenance: serde_json::Map::new(),
        ts,
        scope_ids: scope(session),
        redacted: false,
    }
}

fn capsule(id: &str, session: &str, opened_at: i64) -> Capsule {
    Capsule {
        id: id.to_string(),
        kind: CapsuleType::Session,
        intent: "test capsule".to_string(),
        status: CapsuleStatus::Open,
        opened_at,
        closed_at: None,
        scope_ids: scope(session),
        observation_ids: Vec::new(),
        summary_id: None,
    }
}

fn count(store: &SqliteKindlingStore, sql: &str) -> i64 {
    store
        .connection()
        .query_row(sql, [], |row| row.get(0))
        .unwrap()
}

#[test]
fn fresh_database_gets_canonical_schema() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteKindlingStore::open(&dir.path().join("kindling.db")).unwrap();

    let user_version: i64 = store
        .connection()
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(user_version, schema_version().min_reader);

    // Migration history is seeded through the current revision.
    let max_revision: i64 = store
        .connection()
        .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(max_revision, schema_version().version);
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM schema_migrations"),
        schema_version().version
    );

    let journal_mode: String = store
        .connection()
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(journal_mode, "wal");
}

#[test]
fn observation_roundtrip_and_fts_sync() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    let mut obs = observation("obs-1", "deployed the flux capacitor", 1000, "sess-1");
    obs.provenance
        .insert("tool".to_string(), serde_json::json!("Bash"));
    store.insert_observation(&obs).unwrap();

    let loaded = store.get_observation_by_id("obs-1").unwrap().unwrap();
    assert_eq!(loaded, obs);

    // FTS insert trigger indexed the content (porter stemming: deployed -> deploy).
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM observations_fts WHERE observations_fts MATCH 'deploying'"
        ),
        1
    );
}

#[test]
fn insert_observation_is_idempotent_on_id() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    let obs = observation("obs-dup", "original content", 1000, "sess-1");

    // First insert writes a new row.
    let written_first = store.insert_observation(&obs).unwrap();
    assert!(written_first, "first insert must report a new row");

    // A second insert of the SAME id is ignored: no new row, no error, and the
    // stored content is unchanged even though we hand it different content.
    let conflicting = observation("obs-dup", "DIFFERENT content", 9999, "sess-2");
    let written_second = store.insert_observation(&conflicting).unwrap();
    assert!(!written_second, "duplicate id insert must report ignored");

    // Exactly one row, still carrying the ORIGINAL content/ts/scope.
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM observations WHERE id = 'obs-dup'"
        ),
        1
    );
    let loaded = store.get_observation_by_id("obs-dup").unwrap().unwrap();
    assert_eq!(loaded, obs, "stored row must be the original, untouched");
}

#[test]
fn attach_observation_to_capsule_is_idempotent() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .create_capsule(&capsule("cap-1", "sess-1", 1000))
        .unwrap();
    store
        .insert_observation(&observation("obs-1", "content", 1000, "sess-1"))
        .unwrap();

    // Re-attaching the same observation to the same capsule must not error or
    // duplicate the link (mirrors a deduplicated replay re-running attach).
    store
        .attach_observation_to_capsule("cap-1", "obs-1")
        .unwrap();
    store
        .attach_observation_to_capsule("cap-1", "obs-1")
        .unwrap();

    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM capsule_observations WHERE capsule_id = 'cap-1'"
        ),
        1,
        "re-attach must not create a duplicate link"
    );
    let loaded = store.get_capsule("cap-1").unwrap().unwrap();
    assert_eq!(loaded.observation_ids, vec!["obs-1"]);
}

#[test]
fn redaction_masks_content_and_drops_fts_row() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .insert_observation(&observation("obs-1", "secret launch codes", 1000, "s"))
        .unwrap();

    store.redact_observation("obs-1").unwrap();

    let loaded = store.get_observation_by_id("obs-1").unwrap().unwrap();
    assert!(loaded.redacted);
    assert_eq!(loaded.content, "[redacted]");
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM observations_fts WHERE observations_fts MATCH 'launch'"
        ),
        0
    );

    assert!(matches!(
        store.redact_observation("missing"),
        Err(StoreError::ObservationNotFound(_))
    ));
}

#[test]
fn capsule_lifecycle() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .create_capsule(&capsule("cap-1", "sess-1", 1000))
        .unwrap();

    let open = store
        .get_open_capsule_for_session("sess-1")
        .unwrap()
        .unwrap();
    assert_eq!(open.id, "cap-1");
    assert_eq!(open.status, CapsuleStatus::Open);

    store.close_capsule("cap-1", Some(2000), None).unwrap();
    assert!(store
        .get_open_capsule_for_session("sess-1")
        .unwrap()
        .is_none());

    let closed = store.get_capsule("cap-1").unwrap().unwrap();
    assert_eq!(closed.status, CapsuleStatus::Closed);
    assert_eq!(closed.closed_at, Some(2000));

    // Closing again (or closing a missing capsule) errors.
    assert!(matches!(
        store.close_capsule("cap-1", Some(3000), None),
        Err(StoreError::CapsuleNotOpen(_))
    ));
    assert!(matches!(
        store.close_capsule("missing", None, None),
        Err(StoreError::CapsuleNotOpen(_))
    ));
}

#[test]
fn close_capsule_validates_summary() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .create_capsule(&capsule("cap-1", "sess-1", 1000))
        .unwrap();

    assert!(matches!(
        store.close_capsule("cap-1", Some(2000), Some("missing-summary")),
        Err(StoreError::SummaryNotFound { .. })
    ));

    // A failed close must leave the capsule untouched: validation runs before
    // the status UPDATE, so cap-1 stays open with closed_at unchanged.
    let unchanged = store.get_capsule("cap-1").unwrap().unwrap();
    assert_eq!(unchanged.status, CapsuleStatus::Open);
    assert_eq!(unchanged.closed_at, None);

    store
        .create_capsule(&capsule("cap-2", "sess-2", 1000))
        .unwrap();
    store
        .insert_summary(&Summary {
            id: "sum-1".to_string(),
            capsule_id: "cap-2".to_string(),
            content: "did things".to_string(),
            confidence: 0.9,
            created_at: 1500,
            evidence_refs: vec![],
        })
        .unwrap();
    store
        .close_capsule("cap-2", Some(2000), Some("sum-1"))
        .unwrap();
}

#[test]
fn attach_preserves_deterministic_order() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .create_capsule(&capsule("cap-1", "sess-1", 1000))
        .unwrap();
    for (i, id) in ["obs-b", "obs-a", "obs-c"].iter().enumerate() {
        store
            .insert_observation(&observation(id, "content", 1000 + i as i64, "sess-1"))
            .unwrap();
        store.attach_observation_to_capsule("cap-1", id).unwrap();
    }

    let loaded = store.get_capsule("cap-1").unwrap().unwrap();
    assert_eq!(loaded.observation_ids, vec!["obs-b", "obs-a", "obs-c"]);
}

#[test]
fn summaries_roundtrip_and_lookup() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .create_capsule(&capsule("cap-1", "sess-1", 1000))
        .unwrap();
    store
        .create_capsule(&capsule("cap-2", "sess-2", 1000))
        .unwrap();

    for (id, capsule_id, created_at) in [("sum-1", "cap-1", 1500_i64), ("sum-2", "cap-2", 2500_i64)]
    {
        store
            .insert_summary(&Summary {
                id: id.to_string(),
                capsule_id: capsule_id.to_string(),
                content: format!("summary {id}"),
                confidence: 0.8,
                created_at,
                evidence_refs: vec!["obs-1".to_string()],
            })
            .unwrap();
    }

    // The schema enforces one summary per capsule (capsule_id UNIQUE).
    let second_for_cap_1 = store.insert_summary(&Summary {
        id: "sum-dup".to_string(),
        capsule_id: "cap-1".to_string(),
        content: "duplicate".to_string(),
        confidence: 0.5,
        created_at: 3000,
        evidence_refs: vec![],
    });
    assert!(second_for_cap_1.is_err());

    let latest = store
        .get_latest_summary_for_capsule("cap-1")
        .unwrap()
        .unwrap();
    assert_eq!(latest.id, "sum-1");
    assert_eq!(latest.evidence_refs, vec!["obs-1"]);

    let by_id = store.get_summary_by_id("sum-1").unwrap().unwrap();
    assert_eq!(by_id.content, "summary sum-1");

    // summaries_fts trigger indexed both rows.
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM summaries_fts WHERE summaries_fts MATCH 'summary'"
        ),
        2
    );
}

#[test]
fn latest_summary_for_scope_picks_newest_within_repo() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();

    // Two capsules in repo-A, one in repo-B.
    let cap = |id: &str, repo: &str| Capsule {
        id: id.to_string(),
        kind: CapsuleType::Session,
        intent: "test capsule".to_string(),
        status: CapsuleStatus::Open,
        opened_at: 1000,
        closed_at: None,
        scope_ids: ScopeIds {
            session_id: Some("s".to_string()),
            repo_id: Some(repo.to_string()),
            agent_id: None,
            user_id: None,
            task_id: None,
        },
        observation_ids: Vec::new(),
        summary_id: None,
    };
    store.create_capsule(&cap("cap-a1", "repo-A")).unwrap();
    store.create_capsule(&cap("cap-a2", "repo-A")).unwrap();
    store.create_capsule(&cap("cap-b1", "repo-B")).unwrap();

    let sum = |id: &str, capsule_id: &str, created_at: i64, content: &str| Summary {
        id: id.to_string(),
        capsule_id: capsule_id.to_string(),
        content: content.to_string(),
        confidence: 0.9,
        created_at,
        evidence_refs: vec![],
    };
    // cap-a1 older, cap-a2 newer (within repo-A); cap-b1 newest overall.
    store
        .insert_summary(&sum("s-a1", "cap-a1", 1500, "A older"))
        .unwrap();
    store
        .insert_summary(&sum("s-a2", "cap-a2", 2500, "A newer"))
        .unwrap();
    store
        .insert_summary(&sum("s-b1", "cap-b1", 3500, "B newest"))
        .unwrap();

    let repo_a = ScopeIds {
        repo_id: Some("repo-A".to_string()),
        ..Default::default()
    };
    let latest_a = store
        .latest_summary_for_scope(Some(&repo_a))
        .unwrap()
        .expect("a summary for repo-A");
    assert_eq!(
        latest_a.id, "s-a2",
        "newest within repo-A, not the global newest"
    );
    assert_eq!(latest_a.content, "A newer");

    let repo_b = ScopeIds {
        repo_id: Some("repo-B".to_string()),
        ..Default::default()
    };
    let latest_b = store
        .latest_summary_for_scope(Some(&repo_b))
        .unwrap()
        .expect("a summary for repo-B");
    assert_eq!(latest_b.id, "s-b1");

    // Unknown repo → None.
    let repo_c = ScopeIds {
        repo_id: Some("repo-C".to_string()),
        ..Default::default()
    };
    assert!(store
        .latest_summary_for_scope(Some(&repo_c))
        .unwrap()
        .is_none());

    // No scope → global newest.
    let global = store.latest_summary_for_scope(None).unwrap().unwrap();
    assert_eq!(global.id, "s-b1");
}

#[test]
fn latest_closed_summary_for_scope_skips_open_capsules_and_breaks_ties_on_id() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    let closed = |id: &str, session: &str| Capsule {
        status: CapsuleStatus::Closed,
        closed_at: Some(2000),
        ..capsule(id, session, 1000)
    };
    let sum = |id: &str, capsule_id: &str, created_at: i64| Summary {
        id: id.to_string(),
        capsule_id: capsule_id.to_string(),
        content: format!("summary {id}"),
        confidence: 0.9,
        created_at,
        evidence_refs: vec![],
    };
    // Two closed capsules tie on created_at; an open capsule's summary is
    // newer but must be skipped.
    store.create_capsule(&closed("cap-x", "s1")).unwrap();
    store.create_capsule(&closed("cap-y", "s1")).unwrap();
    store
        .create_capsule(&capsule("cap-open", "s1", 3000))
        .unwrap();
    store.insert_summary(&sum("s-y", "cap-y", 2000)).unwrap();
    store.insert_summary(&sum("s-x", "cap-x", 2000)).unwrap();
    store
        .insert_summary(&sum("s-open", "cap-open", 9000))
        .unwrap();

    let latest = store
        .latest_closed_summary_for_scope(&scope("s1"))
        .unwrap()
        .expect("a closed summary in s1");
    assert_eq!(latest.id, "s-y", "open capsule skipped; tie broken on id");

    // The empty scope matches every capsule; an unmatched scope finds none.
    let global = store
        .latest_closed_summary_for_scope(&ScopeIds::default())
        .unwrap();
    assert_eq!(global.map(|s| s.id).as_deref(), Some("s-y"));
    assert!(store
        .latest_closed_summary_for_scope(&scope("s2"))
        .unwrap()
        .is_none());
}

/// The capsule-driven query `latest_closed_summary_for_scope` used before the
/// newest-first probe: the reference the probe must match exactly.
fn reference_latest_closed_summary(
    store: &SqliteKindlingStore,
    scope: &ScopeIds,
) -> Option<String> {
    let mut sql = String::from(
        "SELECT s.id FROM summaries s JOIN capsules c ON s.capsule_id = c.id
         WHERE c.status = 'closed'",
    );
    let mut params: Vec<String> = Vec::new();
    for (column, value) in [
        ("session_id", &scope.session_id),
        ("repo_id", &scope.repo_id),
        ("agent_id", &scope.agent_id),
        ("user_id", &scope.user_id),
    ] {
        if let Some(value) = value {
            sql.push_str(&format!(" AND c.{column} = ?"));
            params.push(value.clone());
        }
    }
    sql.push_str(" ORDER BY s.created_at DESC, s.id DESC LIMIT 1");
    store
        .connection()
        .query_row(&sql, rusqlite::params_from_iter(params), |row| row.get(0))
        .optional()
        .unwrap()
}

/// Small deterministic PRNG, so a failure reproduces from its seed.
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
}

#[test]
fn latest_closed_summary_for_scope_matches_the_capsule_driven_query() {
    let repos = ["busy-a", "busy-b", "quiet"];
    for seed in 0..24_u64 {
        let mut rng = Lcg(seed);
        let store = SqliteKindlingStore::open_in_memory().unwrap();
        // Up to 699 capsules, so many stores exceed the probe window.
        let n = rng.below(700);
        for i in 0..n {
            // `quiet` only owns the oldest capsules: its newest summary sits
            // behind every probed one, which forces the fallback.
            let repo = if i < 5 {
                "quiet"
            } else {
                repos[rng.below(2) as usize]
            };
            let closed = rng.below(4) != 0;
            let capsule = Capsule {
                id: format!("cap-{i:04}"),
                kind: CapsuleType::Session,
                intent: "differential".to_string(),
                status: if closed {
                    CapsuleStatus::Closed
                } else {
                    CapsuleStatus::Open
                },
                opened_at: i as i64,
                closed_at: closed.then_some(i as i64 + 1),
                scope_ids: ScopeIds {
                    session_id: Some(format!("sess-{}", rng.below(40))),
                    repo_id: Some(repo.to_string()),
                    agent_id: Some(format!("agent-{}", rng.below(3))),
                    user_id: None,
                    task_id: None,
                },
                observation_ids: Vec::new(),
                summary_id: None,
            };
            store.create_capsule(&capsule).unwrap();
            if rng.below(5) != 0 {
                // A narrow timestamp range forces ties on created_at, and a
                // random id suffix makes the id tie-break disagree with
                // insertion order.
                let created_at = if i < 5 {
                    0
                } else {
                    10 + rng.below(n / 4 + 1) as i64
                };
                store
                    .insert_summary(&Summary {
                        id: format!("sum-{:04}-{i:04}", rng.below(10_000)),
                        capsule_id: capsule.id.clone(),
                        content: "summary".to_string(),
                        confidence: 0.5,
                        created_at,
                        evidence_refs: vec![],
                    })
                    .unwrap();
            }
        }

        let mut scopes = vec![ScopeIds::default()];
        for repo in repos.iter().chain(["absent"].iter()) {
            scopes.push(ScopeIds {
                repo_id: Some(repo.to_string()),
                ..Default::default()
            });
            scopes.push(ScopeIds {
                repo_id: Some(repo.to_string()),
                agent_id: Some("agent-1".to_string()),
                ..Default::default()
            });
        }
        for session in 0..4 {
            scopes.push(ScopeIds {
                session_id: Some(format!("sess-{session}")),
                ..Default::default()
            });
        }
        for scope in &scopes {
            let got = store
                .latest_closed_summary_for_scope(scope)
                .unwrap()
                .map(|s| s.id);
            assert_eq!(
                got,
                reference_latest_closed_summary(&store, scope),
                "seed {seed}, {n} capsules, scope {scope:?}"
            );
        }
    }
}

#[test]
fn latest_closed_summary_for_scope_breaks_ties_across_the_probe_boundary() {
    // More summaries than the probe window, in one or two `created_at` tie
    // groups, so the 256th summary sits inside a tie group. Summary ids are
    // shuffled against insertion order, so only the probe's `id DESC`
    // tie-break picks the same window as the capsule-driven query.
    let scopes = ["rare", "common", "absent"].map(|repo| ScopeIds {
        repo_id: Some(repo.to_string()),
        ..Default::default()
    });
    for seed in 0..40_u64 {
        let mut rng = Lcg(seed);
        let store = SqliteKindlingStore::open_in_memory().unwrap();
        let n = 257 + rng.below(300);
        let rare: Vec<u64> = (0..1 + rng.below(4)).map(|_| rng.below(n)).collect();
        let split = if rng.below(2) == 0 { 0 } else { rng.below(n) };
        let mut ids: Vec<u64> = (0..n).collect();
        for i in (1..ids.len()).rev() {
            let j = rng.below(i as u64 + 1) as usize;
            ids.swap(i, j);
        }
        for i in 0..n {
            let repo = if rare.contains(&i) { "rare" } else { "common" };
            let capsule = Capsule {
                id: format!("cap-{i:04}"),
                kind: CapsuleType::Session,
                intent: "boundary".to_string(),
                status: CapsuleStatus::Closed,
                opened_at: 0,
                closed_at: Some(1),
                scope_ids: ScopeIds {
                    session_id: Some(format!("sess-{i}")),
                    repo_id: Some(repo.to_string()),
                    ..Default::default()
                },
                observation_ids: Vec::new(),
                summary_id: None,
            };
            store.create_capsule(&capsule).unwrap();
            store
                .insert_summary(&Summary {
                    id: format!("sum-{:05}", ids[i as usize]),
                    capsule_id: capsule.id.clone(),
                    content: "summary".to_string(),
                    confidence: 0.5,
                    created_at: if i < split { 100 } else { 200 },
                    evidence_refs: vec![],
                })
                .unwrap();
        }
        for scope in std::iter::once(&ScopeIds::default()).chain(scopes.iter()) {
            let got = store
                .latest_closed_summary_for_scope(scope)
                .unwrap()
                .map(|s| s.id);
            assert_eq!(
                got,
                reference_latest_closed_summary(&store, scope),
                "seed {seed}, {n} capsules, split {split}, scope {scope:?}"
            );
        }
    }
}

#[test]
fn pins_respect_ttl_and_scope() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    let pin = |id: &str, session: &str, expires_at: Option<i64>| Pin {
        id: id.to_string(),
        target_type: PinTargetType::Observation,
        target_id: "obs-1".to_string(),
        reason: Some("important".to_string()),
        created_at: 1000,
        expires_at,
        scope_ids: scope(session),
    };

    store.insert_pin(&pin("pin-live", "sess-1", None)).unwrap();
    store
        .insert_pin(&pin("pin-future", "sess-1", Some(5000)))
        .unwrap();
    store
        .insert_pin(&pin("pin-expired", "sess-1", Some(1500)))
        .unwrap();
    store.insert_pin(&pin("pin-other", "sess-2", None)).unwrap();

    let active = store.list_active_pins(None, Some(2000)).unwrap();
    let ids: Vec<_> = active.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids.len(), 3);
    assert!(!ids.contains(&"pin-expired"));

    let scoped = store
        .list_active_pins(
            Some(&ScopeIds {
                session_id: Some("sess-1".to_string()),
                ..Default::default()
            }),
            Some(2000),
        )
        .unwrap();
    let scoped_ids: Vec<_> = scoped.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(scoped_ids, vec!["pin-live", "pin-future"]);

    store.delete_pin("pin-live").unwrap();
    assert!(matches!(
        store.delete_pin("pin-live"),
        Err(StoreError::PinNotFound(_))
    ));
}

#[test]
fn query_observations_filters_scope_time_and_redacted() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .insert_observation(&observation("obs-1", "first", 1000, "sess-1"))
        .unwrap();
    store
        .insert_observation(&observation("obs-2", "second", 2000, "sess-1"))
        .unwrap();
    store
        .insert_observation(&observation("obs-3", "third", 3000, "sess-2"))
        .unwrap();
    store
        .insert_observation(&observation("obs-4", "fourth", 4000, "sess-1"))
        .unwrap();
    store.redact_observation("obs-4").unwrap();

    // Newest first, redacted excluded.
    let all = store.query_observations(None, None, None, 100).unwrap();
    let ids: Vec<_> = all.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(ids, vec!["obs-3", "obs-2", "obs-1"]);

    let scoped = store
        .query_observations(
            Some(&ScopeIds {
                session_id: Some("sess-1".to_string()),
                ..Default::default()
            }),
            None,
            None,
            100,
        )
        .unwrap();
    assert_eq!(scoped.len(), 2);

    let windowed = store
        .query_observations(None, Some(1500), Some(2500), 100)
        .unwrap();
    assert_eq!(windowed.len(), 1);
    assert_eq!(windowed[0].id, "obs-2");

    let limited = store.query_observations(None, None, None, 1).unwrap();
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].id, "obs-3");
}

#[test]
fn evidence_snippets_truncate_and_preserve_order() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .insert_observation(&observation("obs-long", &"x".repeat(250), 1000, "s"))
        .unwrap();
    store
        .insert_observation(&observation("obs-short", "short", 2000, "s"))
        .unwrap();

    let snippets = store
        .get_evidence_snippets(
            &[
                "obs-short".to_string(),
                "missing".to_string(),
                "obs-long".to_string(),
            ],
            200,
        )
        .unwrap();

    assert_eq!(snippets.len(), 2);
    assert_eq!(snippets[0].observation_id, "obs-short");
    assert_eq!(snippets[0].snippet, "short");
    assert_eq!(snippets[1].observation_id, "obs-long");
    assert_eq!(snippets[1].snippet.len(), 203); // 200 chars + "..."
    assert!(snippets[1].snippet.ends_with("..."));

    assert!(store.get_evidence_snippets(&[], 200).unwrap().is_empty());
}

#[test]
fn transaction_rolls_back_on_error() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();

    let result: Result<(), _> = store.transaction(|s| {
        s.insert_observation(&observation("obs-1", "inside tx", 1000, "s"))?;
        Err(StoreError::ObservationNotFound("forced".to_string()))
    });
    assert!(result.is_err());
    assert!(store.get_observation_by_id("obs-1").unwrap().is_none());

    store
        .transaction(|s| s.insert_observation(&observation("obs-2", "committed", 2000, "s")))
        .unwrap();
    assert!(store.get_observation_by_id("obs-2").unwrap().is_some());
}

#[test]
fn rejects_newer_schema_versions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kindling.db");
    // Create a valid DB, then bump its user_version past the supported one.
    {
        let store = SqliteKindlingStore::open(&path).unwrap();
        let future = schema_version().version + 1;
        store
            .connection()
            .execute_batch(&format!("PRAGMA user_version = {future};"))
            .unwrap();
    }
    assert!(matches!(
        SqliteKindlingStore::open(&path),
        Err(StoreError::SchemaTooNew { .. })
    ));
}

#[test]
fn upgrades_v5_scope_indexes_for_keyset_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kindling.db");
    {
        let store = SqliteKindlingStore::open(&path).unwrap();
        store
            .connection()
            .execute_batch(
                "DROP INDEX idx_obs_repo_ts;
                 DROP INDEX idx_obs_session_ts;
                 CREATE INDEX idx_obs_repo_ts
                   ON observations(repo_id, ts DESC) WHERE repo_id IS NOT NULL;
                 CREATE INDEX idx_obs_session_ts
                   ON observations(session_id, ts DESC) WHERE session_id IS NOT NULL;
                 DELETE FROM schema_migrations WHERE version > 5;
                 PRAGMA user_version = 5;",
            )
            .unwrap();
    }

    let store = SqliteKindlingStore::open(&path).expect("upgrade v5 database");
    let user_version: i64 = store
        .connection()
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(user_version, 6);

    for (index, scope_column) in [
        ("idx_obs_repo_ts", "repo_id"),
        ("idx_obs_session_ts", "session_id"),
    ] {
        let mut stmt = store
            .connection()
            .prepare(&format!("PRAGMA index_info('{index}')"))
            .unwrap();
        let columns = stmt
            .query_map([], |row| row.get::<_, String>(2))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(columns, [scope_column, "ts", "id"]);
    }
}

#[test]
fn readonly_v5_database_remains_compatible_without_migration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kindling.db");
    {
        let store = SqliteKindlingStore::open(&path).unwrap();
        store
            .insert_observation(&observation("obs-v5", "compatible", 1_000, "session"))
            .unwrap();
        store
            .connection()
            .execute_batch(
                "DELETE FROM schema_migrations WHERE version = 6; PRAGMA user_version = 5;",
            )
            .unwrap();
    }

    let store = SqliteKindlingStore::open_with_options(&path, &StoreOptions { readonly: true })
        .expect("read-only v5 remains compatible");
    assert!(store.get_observation_by_id("obs-v5").unwrap().is_some());
    let user_version: i64 = store
        .connection()
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(user_version, 5, "read-only open must not migrate");
}

#[test]
fn repo_keyset_list_uses_covering_order_without_temp_sort() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    let sql = "EXPLAIN QUERY PLAN
        SELECT id, kind, content, provenance, ts, scope_ids, redacted
        FROM observations
        WHERE repo_id = ?1 AND redacted = 0
          AND (ts > ?2 OR (ts = ?2 AND id > ?3))
        ORDER BY ts ASC, id ASC
        LIMIT ?4";
    let mut stmt = store.connection().prepare(sql).unwrap();
    let details = stmt
        .query_map(rusqlite::params!["repo", 0_i64, "cursor", 501_i64], |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let plan = details.join("\n");
    assert!(plan.contains("idx_obs_repo_ts"), "{plan}");
    assert!(!plan.contains("TEMP B-TREE"), "{plan}");
}

#[test]
fn rejects_pre_contract_databases() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kindling.db");
    // Simulate a pre-005 TS database: tables exist but user_version is 0.
    {
        let store = SqliteKindlingStore::open(&path).unwrap();
        store
            .connection()
            .execute_batch("PRAGMA user_version = 0;")
            .unwrap();
    }
    assert!(matches!(
        SqliteKindlingStore::open(&path),
        Err(StoreError::SchemaTooOld { found: 0, .. })
    ));
}

#[test]
fn readonly_refuses_uninitialized_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kindling.db");
    // An empty file is a valid (schemaless) SQLite database.
    std::fs::write(&path, b"").unwrap();
    assert!(matches!(
        SqliteKindlingStore::open_with_options(&path, &StoreOptions { readonly: true }),
        Err(StoreError::UninitializedDatabase)
    ));
}

#[test]
fn readonly_reads_an_initialized_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kindling.db");
    {
        let store = SqliteKindlingStore::open(&path).unwrap();
        store
            .insert_observation(&observation("obs-1", "hello", 1000, "sess-1"))
            .unwrap();
    }
    let ro =
        SqliteKindlingStore::open_with_options(&path, &StoreOptions { readonly: true }).unwrap();
    assert!(ro.get_observation_by_id("obs-1").unwrap().is_some());
    assert!(ro
        .insert_observation(&observation("obs-2", "nope", 2000, "sess-1"))
        .is_err());
}

#[test]
fn concurrent_connections_share_a_wal_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kindling.db");
    let writer_a = SqliteKindlingStore::open(&path).unwrap();
    let writer_b = SqliteKindlingStore::open(&path).unwrap();

    writer_a
        .insert_observation(&observation("obs-a", "from a", 1000, "sess-1"))
        .unwrap();
    writer_b
        .insert_observation(&observation("obs-b", "from b", 2000, "sess-1"))
        .unwrap();

    assert!(writer_a.get_observation_by_id("obs-b").unwrap().is_some());
    assert!(writer_b.get_observation_by_id("obs-a").unwrap().is_some());
}

#[test]
fn open_creates_nested_parent_directories() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested").join("dir").join("kindling.db");
    let store = SqliteKindlingStore::open(&path).unwrap();
    store
        .insert_observation(&observation("obs-1", "hello", 1000, "sess-1"))
        .unwrap();
    assert!(path.exists());
}

#[test]
fn open_rejects_parent_dir_segments() {
    let dir = tempfile::tempdir().unwrap();
    let traversal = dir.path().join("..").join("outside").join("kindling.db");
    assert!(
        traversal.to_string_lossy().contains(".."),
        "test path must retain a '..' segment: {traversal:?}"
    );
    assert!(matches!(
        SqliteKindlingStore::open(&traversal),
        Err(StoreError::InvalidDbPath { .. })
    ));
    assert!(!dir.path().join("outside").exists());
}

#[test]
fn open_rejects_sqlite_uri_and_special_names() {
    for raw in [
        "file:/tmp/kindling.db",
        "file:///tmp/kindling.db",
        "FILE:kindling.db",
        "file:kindling.db?mode=rwc",
        ":memory:",
        ":MEMORY:",
        ":temp:",
    ] {
        assert!(
            matches!(
                SqliteKindlingStore::open(Path::new(raw)),
                Err(StoreError::InvalidDbPath { .. })
            ),
            "expected InvalidDbPath for {raw:?}"
        );
    }
}

#[test]
fn open_rejects_empty_and_nul_paths() {
    assert!(matches!(
        SqliteKindlingStore::open(Path::new("")),
        Err(StoreError::InvalidDbPath { .. })
    ));
    assert!(matches!(
        SqliteKindlingStore::open(Path::new("kindling\0.db")),
        Err(StoreError::InvalidDbPath { .. })
    ));
}

#[test]
fn validate_db_path_accepts_ordinary_local_paths() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kindling.db");
    let checked = kindling_store::validate_db_path(&path).unwrap();
    assert_eq!(checked, path);
}

#[test]
fn open_accepts_adjacent_dots_in_path_components() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("archive..old").join("kindling.db");
    let store = SqliteKindlingStore::open(&path).unwrap();
    store
        .insert_observation(&observation("obs-1", "hello", 1000, "sess-1"))
        .unwrap();
    assert!(path.exists());
}

/// #468: SQLite's unix `SQLITE_OPEN_NOFOLLOW` rejects a symlink in any path
/// component. The store canonicalises the parent so a linked directory still
/// opens, while a symlink as the database file itself stays refused.
#[cfg(unix)]
#[test]
fn open_accepts_a_symlinked_parent_directory() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let path = link.join("kindling.db");
    let store = SqliteKindlingStore::open(&path).unwrap();
    store
        .insert_observation(&observation("obs-1", "through a symlink", 1000, "sess-1"))
        .unwrap();
    assert!(real.join("kindling.db").exists());
    drop(store);
    let store = SqliteKindlingStore::open(&real.join("kindling.db")).unwrap();
    assert!(store.get_observation_by_id("obs-1").unwrap().is_some());
}

#[cfg(unix)]
#[test]
fn open_refuses_a_symlink_as_the_database_file() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("kindling.db");
    SqliteKindlingStore::open(&real).unwrap();
    let link = dir.path().join("link.db");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(
        matches!(SqliteKindlingStore::open(&link), Err(StoreError::Sqlite(_))),
        "a symlink as the database file must still be refused"
    );
}

#[test]
fn per_project_paths_isolate_databases() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let path_a = kindling_store::project_db_path(home, "/proj/a");
    let path_b = kindling_store::project_db_path(home, "/proj/b");
    assert_ne!(path_a, path_b);

    let store_a = SqliteKindlingStore::open(&path_a).unwrap();
    let store_b = SqliteKindlingStore::open(&path_b).unwrap();
    store_a
        .insert_observation(&observation("obs-a", "only in a", 1000, "s"))
        .unwrap();
    assert!(store_b.get_observation_by_id("obs-a").unwrap().is_none());
    assert!(Path::exists(&home.join("projects")));
}

// ===== list_observations (KINTEG-003) =====

fn obs_full(
    id: &str,
    ts: i64,
    kind: ObservationKind,
    session: &str,
    redacted: bool,
) -> Observation {
    Observation {
        id: id.to_string(),
        kind,
        content: format!("content-{id}"),
        provenance: serde_json::Map::new(),
        ts,
        scope_ids: scope(session),
        redacted,
    }
}

fn ids(rows: &[Observation]) -> Vec<String> {
    rows.iter().map(|o| o.id.clone()).collect()
}

#[test]
fn list_filters_by_kind() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .insert_observation(&obs_full("cmd", 1000, ObservationKind::Command, "s", false))
        .unwrap();
    store
        .insert_observation(&obs_full(
            "tool",
            2000,
            ObservationKind::ToolCall,
            "s",
            false,
        ))
        .unwrap();
    store
        .insert_observation(&obs_full("err", 3000, ObservationKind::Error, "s", false))
        .unwrap();

    // Single kind.
    let only_cmd = store
        .list_observations(
            None,
            &[ObservationKind::Command],
            None,
            None,
            None,
            false,
            100,
        )
        .unwrap();
    assert_eq!(ids(&only_cmd), vec!["cmd"]);

    // Multiple kinds (kind IN (...)).
    let cmd_and_err = store
        .list_observations(
            None,
            &[ObservationKind::Command, ObservationKind::Error],
            None,
            None,
            None,
            false,
            100,
        )
        .unwrap();
    assert_eq!(ids(&cmd_and_err), vec!["cmd", "err"]); // (ts ASC)

    // Empty kinds = all kinds.
    let all = store
        .list_observations(None, &[], None, None, None, false, 100)
        .unwrap();
    assert_eq!(ids(&all), vec!["cmd", "tool", "err"]);
}

#[test]
fn list_time_bounds_are_half_open() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    for (id, ts) in [("a", 1000), ("b", 2000), ("c", 3000)] {
        store
            .insert_observation(&obs_full(id, ts, ObservationKind::Command, "s", false))
            .unwrap();
    }
    // [2000, 3000): since inclusive, until exclusive → only b.
    let page = store
        .list_observations(None, &[], Some(2000), Some(3000), None, false, 100)
        .unwrap();
    assert_eq!(ids(&page), vec!["b"]);
}

#[test]
fn list_excludes_redacted_unless_requested() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .insert_observation(&obs_full(
            "plain",
            1000,
            ObservationKind::Command,
            "s",
            false,
        ))
        .unwrap();
    store
        .insert_observation(&obs_full(
            "secret",
            2000,
            ObservationKind::Command,
            "s",
            true,
        ))
        .unwrap();

    let default = store
        .list_observations(None, &[], None, None, None, false, 100)
        .unwrap();
    assert_eq!(ids(&default), vec!["plain"]);

    let with_redacted = store
        .list_observations(None, &[], None, None, None, true, 100)
        .unwrap();
    assert_eq!(ids(&with_redacted), vec!["plain", "secret"]);
}

#[test]
fn list_keyset_cursor_paginates_without_skip_or_duplicate() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    // Note the tie at ts=20 (ids b, c) to exercise the (ts, id) tiebreak.
    for (id, ts) in [("a", 10), ("b", 20), ("c", 20), ("d", 30), ("e", 40)] {
        store
            .insert_observation(&obs_full(id, ts, ObservationKind::Command, "s", false))
            .unwrap();
    }

    let page1 = store
        .list_observations(None, &[], None, None, None, false, 2)
        .unwrap();
    assert_eq!(ids(&page1), vec!["a", "b"]);

    // A concurrent append that sorts AFTER the cursor anchor in `(ts, id)` order
    // surfaces on a later page, exactly once — never skipped, never duplicated.
    // (Rows that sort before the anchor do not: see the snapshot tests below.)
    store
        .insert_observation(&obs_full("m", 25, ObservationKind::Command, "s", false))
        .unwrap();

    let cursor = page1.last().map(|o| (o.ts, o.id.as_str())).unwrap();
    let page2 = store
        .list_observations(None, &[], None, None, Some(cursor), false, 2)
        .unwrap();
    assert_eq!(ids(&page2), vec!["c", "m"]); // (20,c) then (25,m)

    let cursor = page2.last().map(|o| (o.ts, o.id.as_str())).unwrap();
    let page3 = store
        .list_observations(None, &[], None, None, Some(cursor), false, 2)
        .unwrap();
    assert_eq!(ids(&page3), vec!["d", "e"]);

    let cursor = page3.last().map(|o| (o.ts, o.id.as_str())).unwrap();
    let page4 = store
        .list_observations(None, &[], None, None, Some(cursor), false, 2)
        .unwrap();
    assert!(page4.is_empty());

    // Union across pages: every row once, in global order.
    let mut all = Vec::new();
    all.extend(ids(&page1));
    all.extend(ids(&page2));
    all.extend(ids(&page3));
    assert_eq!(all, vec!["a", "b", "c", "m", "d", "e"]);
}

/// Walk every remaining page after `cursor` (page size 2) and return the ids.
fn list_rest(store: &SqliteKindlingStore, cursor: Option<(i64, String)>) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = cursor;
    loop {
        let page = store
            .list_observations(
                None,
                &[],
                None,
                None,
                cursor.as_ref().map(|(ts, id)| (*ts, id.as_str())),
                false,
                2,
            )
            .unwrap();
        let Some(last) = page.last() else {
            return out;
        };
        cursor = Some((last.ts, last.id.clone()));
        out.extend(ids(&page));
    }
}

/// GH-186: the keyset cursor has snapshot semantics over the semantic
/// `(ts, id)` key. A row inserted mid-traversal whose `ts` is older than the
/// cursor (a backdated, caller-supplied timestamp) sorts before the anchor and
/// is NOT surfaced by a later page — only by a fresh traversal.
#[test]
fn list_keyset_cursor_does_not_surface_backdated_insert() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    for (id, ts) in [("a", 10), ("b", 20), ("c", 30), ("d", 40)] {
        store
            .insert_observation(&obs_full(id, ts, ObservationKind::Command, "s", false))
            .unwrap();
    }

    let page1 = store
        .list_observations(None, &[], None, None, None, false, 2)
        .unwrap();
    assert_eq!(ids(&page1), vec!["a", "b"]);

    // Backdated insert: ts=15 sorts between a and b, behind the (20, b) anchor.
    store
        .insert_observation(&obs_full("x", 15, ObservationKind::Command, "s", false))
        .unwrap();

    let anchor = page1.last().map(|o| (o.ts, o.id.clone()));
    assert_eq!(list_rest(&store, anchor), vec!["c", "d"]);

    // A fresh traversal sees it in its stable position.
    assert_eq!(list_rest(&store, None), vec!["a", "x", "b", "c", "d"]);
}

/// GH-186: an equal-`ts` row with a smaller `id` than the cursor anchor sorts
/// before the anchor and is NOT surfaced by a later page of that traversal.
#[test]
fn list_keyset_cursor_does_not_surface_equal_ts_smaller_id_insert() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    for (id, ts) in [("a", 10), ("m", 20), ("d", 30)] {
        store
            .insert_observation(&obs_full(id, ts, ObservationKind::Command, "s", false))
            .unwrap();
    }

    let page1 = store
        .list_observations(None, &[], None, None, None, false, 2)
        .unwrap();
    assert_eq!(ids(&page1), vec!["a", "m"]);

    // Same ts as the (20, m) anchor, but "c" < "m".
    store
        .insert_observation(&obs_full("c", 20, ObservationKind::Command, "s", false))
        .unwrap();

    let anchor = page1.last().map(|o| (o.ts, o.id.clone()));
    assert_eq!(list_rest(&store, anchor), vec!["d"]);

    assert_eq!(list_rest(&store, None), vec!["a", "c", "m", "d"]);
}

#[test]
fn list_filters_by_repo_scope() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    // `scope()` pins repo_id = "repo-1"; build a second repo inline.
    store
        .insert_observation(&obs_full(
            "in-repo",
            1000,
            ObservationKind::Command,
            "s",
            false,
        ))
        .unwrap();
    let mut other = obs_full("other-repo", 2000, ObservationKind::Command, "s", false);
    other.scope_ids.repo_id = Some("repo-2".to_string());
    store.insert_observation(&other).unwrap();

    let filter = ScopeIds {
        repo_id: Some("repo-1".to_string()),
        ..Default::default()
    };
    let page = store
        .list_observations(Some(&filter), &[], None, None, None, false, 100)
        .unwrap();
    assert_eq!(ids(&page), vec!["in-repo"]);
}

#[test]
fn memory_stats_empty_database_is_zero_filled() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    let stats = store.memory_stats(1000).unwrap();

    assert_eq!(stats.observations.total, 0);
    assert_eq!(stats.observations.redacted, 0);
    assert_eq!(stats.observations.earliest_ts, None);
    assert_eq!(stats.observations.latest_ts, None);
    let kinds: Vec<_> = stats.observations.by_kind.iter().map(|(k, _)| *k).collect();
    assert_eq!(kinds, ObservationKind::ALL);
    assert!(stats.observations.by_kind.iter().all(|(_, n)| *n == 0));
    assert_eq!(stats.capsules.by_type.len(), CapsuleType::ALL.len());
    assert_eq!(stats.capsules.total, 0);
    assert_eq!(stats.pins.by_target.len(), PinTargetType::ALL.len());
    assert_eq!(stats.pins.total, 0);
    assert_eq!(stats.summaries, 0);
}

#[test]
fn memory_stats_counts_by_kind_capsules_and_pins() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .insert_observation(&observation("obs-1", "first", 1000, "s"))
        .unwrap();
    store
        .insert_observation(&observation("obs-2", "second", 3000, "s"))
        .unwrap();
    let mut err = observation("obs-3", "top secret token", 2000, "s");
    err.kind = ObservationKind::Error;
    store.insert_observation(&err).unwrap();
    store.redact_observation("obs-3").unwrap();

    store.create_capsule(&capsule("cap-1", "s", 1000)).unwrap();
    let mut node = capsule("cap-2", "t", 1500);
    node.kind = CapsuleType::PocketflowNode;
    store.create_capsule(&node).unwrap();
    store.close_capsule("cap-2", Some(2500), None).unwrap();

    let pin = |id: &str, target_type: PinTargetType, expires_at: Option<i64>| Pin {
        id: id.to_string(),
        target_type,
        target_id: "obs-1".to_string(),
        reason: None,
        created_at: 1000,
        expires_at,
        scope_ids: scope("s"),
    };
    store
        .insert_pin(&pin("pin-1", PinTargetType::Observation, None))
        .unwrap();
    store
        .insert_pin(&pin("pin-2", PinTargetType::Observation, Some(1500)))
        .unwrap();
    store
        .insert_pin(&pin("pin-3", PinTargetType::Summary, Some(9000)))
        .unwrap();

    let stats = store.memory_stats(2000).unwrap();

    let obs = &stats.observations;
    assert_eq!(obs.total, 3);
    assert_eq!(obs.redacted, 1);
    assert_eq!(obs.earliest_ts, Some(1000));
    assert_eq!(obs.latest_ts, Some(3000));
    let kind_count = |kind: ObservationKind| {
        obs.by_kind
            .iter()
            .find(|(k, _)| *k == kind)
            .map(|(_, n)| *n)
            .unwrap()
    };
    assert_eq!(kind_count(ObservationKind::ToolCall), 2);
    assert_eq!(kind_count(ObservationKind::Error), 1);
    assert_eq!(kind_count(ObservationKind::Message), 0);

    assert_eq!(stats.capsules.total, 2);
    assert_eq!(stats.capsules.open, 1);
    assert_eq!(stats.capsules.closed, 1);
    assert_eq!(
        stats.capsules.by_type,
        vec![(CapsuleType::Session, 1), (CapsuleType::PocketflowNode, 1)]
    );

    assert_eq!(stats.pins.total, 3);
    assert_eq!(stats.pins.active, 2);
    assert_eq!(stats.pins.expired, 1);
    assert_eq!(
        stats.pins.by_target,
        vec![(PinTargetType::Observation, 2), (PinTargetType::Summary, 1)]
    );

    // Deterministic: the same database and clock give identical stats.
    assert_eq!(stats, store.memory_stats(2000).unwrap());
    // The clock only moves the active/expired split.
    let later = store.memory_stats(10_000).unwrap();
    assert_eq!(later.pins.active, 1);
    assert_eq!(later.pins.expired, 2);
}

/// GH-216: the retired TS store wrote `JSON.stringify(scopeIds)` and its
/// validator allowed an array, so a TS-era row can hold `scope_ids = '[]'` or
/// `'["x"]'`. TS read `.sessionId` from such an array as `undefined` and wrote
/// NULL denormalized columns, so the row means "no scope". It must stay
/// readable now that `ScopeIds` rejects arrays on the wire.
#[test]
fn ts_era_array_scope_ids_rows_read_as_unscoped() {
    for legacy in ["[]", r#"["x"]"#] {
        let store = SqliteKindlingStore::open_in_memory().unwrap();
        store
            .insert_observation(&observation("obs-1", "legacy row", 1000, "sess-1"))
            .unwrap();
        store
            .create_capsule(&capsule("cap-1", "sess-1", 1000))
            .unwrap();
        store
            .insert_pin(&Pin {
                id: "pin-1".to_string(),
                target_type: PinTargetType::Observation,
                target_id: "obs-1".to_string(),
                reason: None,
                created_at: 1000,
                expires_at: None,
                scope_ids: scope("sess-1"),
            })
            .unwrap();
        for table in ["observations", "capsules", "pins"] {
            store
                .connection()
                .execute(
                    &format!(
                        "UPDATE {table} SET scope_ids = ?1, session_id = NULL, repo_id = NULL"
                    ),
                    [legacy],
                )
                .unwrap();
        }

        let obs = store.get_observation_by_id("obs-1").unwrap().unwrap();
        assert_eq!(obs.scope_ids, ScopeIds::default(), "observation {legacy}");
        let cap = store.get_capsule("cap-1").unwrap().unwrap();
        assert_eq!(cap.scope_ids, ScopeIds::default(), "capsule {legacy}");
        let pins = store.list_active_pins(None, None).unwrap();
        assert_eq!(pins.len(), 1);
        assert_eq!(pins[0].scope_ids, ScopeIds::default(), "pin {legacy}");
    }
}

/// Only the array form is tolerated; other malformed `scope_ids` still fail.
#[test]
fn non_object_non_array_scope_ids_row_is_an_error() {
    let store = SqliteKindlingStore::open_in_memory().unwrap();
    store
        .insert_observation(&observation("obs-1", "bad row", 1000, "sess-1"))
        .unwrap();
    store
        .connection()
        .execute("UPDATE observations SET scope_ids = '42'", [])
        .unwrap();
    assert!(matches!(
        store.get_observation_by_id("obs-1"),
        Err(StoreError::Json(_))
    ));
}
