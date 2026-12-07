//! JSON round-trip tests against fixtures shaped like the existing TypeScript
//! types in `packages/kindling-core/src/types/`.
//!
//! Each test:
//!   1. Reads a fixture written in the TS wire shape (camelCase, snake_case
//!      enum values, optional fields absent rather than null).
//!   2. Deserialises it into the Rust type.
//!   3. Re-serialises the Rust value and compares it to the fixture as a
//!      `serde_json::Value` (so cosmetic formatting doesn't break the test).
//!
//! When this fails it almost always means the Rust type drifted from the TS
//! definition — fix the Rust side, not the fixture.

use kindling_types::*;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

fn fixture(name: &str) -> Value {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("tests");
    p.push("fixtures");
    p.push(name);
    let raw = fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parse {}: {e}", p.display()))
}

fn round_trip<T: DeserializeOwned + Serialize>(name: &str) -> T {
    let value = fixture(name);
    let parsed: T =
        serde_json::from_value(value.clone()).unwrap_or_else(|e| panic!("deserialize {name}: {e}"));
    let reserialised: Value =
        serde_json::to_value(&parsed).unwrap_or_else(|e| panic!("serialize {name}: {e}"));
    assert_eq!(reserialised, value, "round-trip mismatch for {name}");
    parsed
}

#[test]
fn scope_ids_full() {
    let s: ScopeIds = round_trip("scope_ids_full.json");
    assert_eq!(s.session_id.as_deref(), Some("01J8XS7ABCDEF0123456789ABC"));
    assert_eq!(s.repo_id.as_deref(), Some("/home/dev/kindling"));
    assert_eq!(s.agent_id.as_deref(), Some("claude-code"));
    assert_eq!(s.user_id.as_deref(), Some("josh"));
    assert_eq!(s.task_id.as_deref(), Some("BEADS-42"));
}

#[test]
fn scope_ids_partial_omits_absent_fields() {
    let s: ScopeIds = round_trip("scope_ids_partial.json");
    assert!(s.agent_id.is_none());
    assert!(s.user_id.is_none());
    assert!(s.task_id.is_none());
}

#[test]
fn scope_ids_empty_serialises_as_empty_object() {
    let v = serde_json::to_value(ScopeIds::default()).unwrap();
    assert_eq!(
        v,
        json!({}),
        "absent optional fields must not appear in JSON"
    );
}

/// `scopeIds` is a keyed object on the wire. The retired TS validator also
/// accepted arrays; the Rust types must not (GH-216).
const ARRAY_SCOPE_IDS: [&str; 2] = ["[]", r#"["x"]"#];

fn assert_rejects_sequence<T: DeserializeOwned>(json: &str) {
    let err = match serde_json::from_str::<T>(json) {
        Ok(_) => panic!("array-shaped scopeIds must be rejected: {json}"),
        Err(e) => e.to_string(),
    };
    assert!(
        err.contains("invalid type: sequence"),
        "rejected for the wrong reason ({err}): {json}"
    );
}

#[test]
fn scope_ids_rejects_json_arrays() {
    serde_json::from_str::<ScopeIds>("{}").expect("object control");
    for array in ARRAY_SCOPE_IDS {
        assert_rejects_sequence::<ScopeIds>(array);
    }
}

#[test]
fn wire_types_embedding_scope_ids_reject_json_arrays() {
    // Each template is valid with an object `scopeIds`; only the array form
    // may make it fail.
    fn check<T: DeserializeOwned>(template: &str) {
        let control = template.replace("SCOPE", r#"{"sessionId":"s1"}"#);
        serde_json::from_str::<T>(&control)
            .unwrap_or_else(|e| panic!("object control must parse ({e}): {control}"));
        for array in ARRAY_SCOPE_IDS {
            assert_rejects_sequence::<T>(&template.replace("SCOPE", array));
        }
    }

    check::<ObservationInput>(r#"{"kind":"message","content":"c","scopeIds":SCOPE}"#);
    check::<RetrieveOptions>(r#"{"query":"q","scopeIds":SCOPE}"#);
    check::<ListObservationsRequest>(r#"{"scopeIds":SCOPE}"#);
}

#[test]
fn observation_full() {
    let o: Observation = round_trip("observation_full.json");
    assert_eq!(o.kind, ObservationKind::ToolCall);
    assert_eq!(o.content, "rg --files src/");
    assert_eq!(o.ts, 1_746_662_400_000);
    assert!(!o.redacted);
    assert_eq!(
        o.provenance.get("toolName").and_then(Value::as_str),
        Some("ripgrep"),
    );
}

#[test]
fn observation_kind_serialises_as_snake_case_strings() {
    for (kind, expected) in [
        (ObservationKind::ToolCall, "tool_call"),
        (ObservationKind::Command, "command"),
        (ObservationKind::FileDiff, "file_diff"),
        (ObservationKind::Error, "error"),
        (ObservationKind::Message, "message"),
        (ObservationKind::NodeStart, "node_start"),
        (ObservationKind::NodeEnd, "node_end"),
        (ObservationKind::NodeOutput, "node_output"),
        (ObservationKind::NodeError, "node_error"),
    ] {
        let s = serde_json::to_value(kind).unwrap();
        assert_eq!(s, Value::String(expected.into()), "kind={kind:?}");
    }
}

#[test]
fn observation_kind_all_lists_every_variant_in_order() {
    assert_eq!(ObservationKind::ALL.len(), 9);
    assert_eq!(ObservationKind::ALL[0], ObservationKind::ToolCall);
    assert_eq!(ObservationKind::ALL[8], ObservationKind::NodeError);
}

#[test]
fn capsule_open_minimal() {
    let c: Capsule = round_trip("capsule_open.json");
    assert_eq!(c.kind, CapsuleType::Session);
    assert_eq!(c.status, CapsuleStatus::Open);
    assert!(c.closed_at.is_none());
    assert!(c.summary_id.is_none());
    assert_eq!(c.observation_ids.len(), 2);
}

#[test]
fn capsule_closed_full() {
    let c: Capsule = round_trip("capsule_closed.json");
    assert_eq!(c.kind, CapsuleType::PocketflowNode);
    assert_eq!(c.status, CapsuleStatus::Closed);
    assert_eq!(c.closed_at, Some(1_746_662_460_000));
    assert_eq!(
        c.summary_id.as_deref(),
        Some("01J8XS7SUMMARY00000000000001")
    );
}

#[test]
fn capsule_type_field_uses_the_keyword_name_on_the_wire() {
    let c = Capsule {
        id: "x".into(),
        kind: CapsuleType::Session,
        intent: "demo".into(),
        status: CapsuleStatus::Open,
        opened_at: 0,
        closed_at: None,
        scope_ids: ScopeIds::default(),
        observation_ids: vec![],
        summary_id: None,
    };
    let v = serde_json::to_value(&c).unwrap();
    assert!(v.get("type").is_some(), "expected 'type' key, got {v}");
    assert!(v.get("kind").is_none());
}

#[test]
fn summary_round_trip() {
    let s: Summary = round_trip("summary.json");
    assert!(is_valid_confidence(s.confidence));
    assert_eq!(s.evidence_refs.len(), 2);
}

#[test]
fn is_valid_confidence_rejects_out_of_range_and_nan() {
    assert!(is_valid_confidence(0.0));
    assert!(is_valid_confidence(0.5));
    assert!(is_valid_confidence(1.0));
    assert!(!is_valid_confidence(-0.1));
    assert!(!is_valid_confidence(1.1));
    assert!(!is_valid_confidence(f64::NAN));
}

#[test]
fn pin_round_trip() {
    let p: Pin = round_trip("pin.json");
    assert_eq!(p.target_type, PinTargetType::Observation);
    assert_eq!(p.expires_at, Some(1_746_748_800_000));
    assert_eq!(p.reason.as_deref(), Some("Critical context for auth flow"));
}

#[test]
fn pin_active_when_no_expiry_and_when_future_expiry() {
    let mut p = Pin {
        id: "x".into(),
        target_type: PinTargetType::Observation,
        target_id: "y".into(),
        reason: None,
        created_at: 0,
        expires_at: None,
        scope_ids: ScopeIds::default(),
    };
    assert!(is_pin_active(&p, 1_000_000));
    p.expires_at = Some(2_000_000);
    assert!(is_pin_active(&p, 1_000_000));
    assert!(!is_pin_active(&p, 2_000_000));
    assert!(!is_pin_active(&p, 3_000_000));
}

#[test]
fn retrieve_result_with_observation_pin_and_summary_candidate() {
    let r: RetrieveResult = round_trip("retrieve_result.json");
    assert_eq!(r.pins.len(), 1);
    match &r.pins[0].target {
        RetrievedEntity::Observation(o) => assert_eq!(o.kind, ObservationKind::ToolCall),
        RetrievedEntity::Summary(_) => panic!("expected observation in pin target"),
    }
    assert_eq!(r.candidates.len(), 1);
    match &r.candidates[0].entity {
        RetrievedEntity::Summary(s) => {
            assert!((s.confidence - 0.82).abs() < f64::EPSILON);
        }
        RetrievedEntity::Observation(_) => panic!("expected summary in candidate"),
    }
    assert_eq!(r.provenance.provider_used, "local-fts");
    assert_eq!(r.provenance.total_candidates, 12);
}

#[test]
fn validation_error_with_value() {
    let v = ValidationError {
        field: "confidence".into(),
        message: "out of range".into(),
        value: Some(json!(1.5)),
    };
    let json = serde_json::to_value(&v).unwrap();
    assert_eq!(json["field"], "confidence");
    assert_eq!(json["value"], 1.5);
    let parsed: ValidationError = serde_json::from_value(json).unwrap();
    assert_eq!(parsed, v);
}

#[test]
fn validation_error_omits_value_when_none() {
    let v = ValidationError {
        field: "missing".into(),
        message: "required".into(),
        value: None,
    };
    let json = serde_json::to_value(&v).unwrap();
    assert!(
        json.get("value").is_none(),
        "value must be absent, got: {json}"
    );
}

#[test]
fn observation_input_round_trip() {
    let i: ObservationInput = round_trip("observation_input.json");
    assert_eq!(i.kind, ObservationKind::Message);
    assert_eq!(i.content, "the quick brown fox");
    assert_eq!(i.id.as_deref(), Some("01J8XS7OBSERVATION0000000009"));
    assert_eq!(i.provenance.as_ref().unwrap()["source"], json!("test"));
    assert_eq!(i.ts, Some(1_746_662_400_000));
    assert_eq!(i.redacted, Some(false));
}

#[test]
fn observation_input_omits_absent_optionals() {
    let v = serde_json::to_value(ObservationInput {
        id: None,
        kind: ObservationKind::Message,
        content: "x".into(),
        provenance: None,
        ts: None,
        scope_ids: ScopeIds::default(),
        redacted: None,
    })
    .unwrap();
    let obj = v.as_object().unwrap();
    for absent in ["id", "provenance", "ts", "redacted"] {
        assert!(
            !obj.contains_key(absent),
            "{absent} must be omitted when None: {obj:?}"
        );
    }
    assert_eq!(obj["kind"], json!("message"));
    assert_eq!(obj["scopeIds"], json!({}));
}

#[test]
fn capsule_input_round_trip() {
    let i: CapsuleInput = round_trip("capsule_input.json");
    assert_eq!(i.kind, CapsuleType::Session);
    assert_eq!(i.intent, "Fix authentication bug");
    assert_eq!(i.status, Some(CapsuleStatus::Open));
    assert_eq!(
        i.observation_ids,
        Some(vec!["01J8XS7OBSERVATION0000000001".to_string()])
    );
    assert_eq!(
        i.summary_id.as_deref(),
        Some("01J8XS7SUMMARY00000000000001")
    );
}

#[test]
fn capsule_input_type_field_uses_keyword_name() {
    let v = serde_json::to_value(CapsuleInput {
        id: None,
        kind: CapsuleType::Session,
        intent: "x".into(),
        status: None,
        opened_at: None,
        closed_at: None,
        scope_ids: ScopeIds::default(),
        observation_ids: None,
        summary_id: None,
    })
    .unwrap();
    assert!(v.get("type").is_some(), "expected 'type' key, got {v}");
    assert!(v.get("kind").is_none());
}

#[test]
fn pin_input_round_trip() {
    let i: PinInput = round_trip("pin_input.json");
    assert_eq!(i.target_type, PinTargetType::Observation);
    assert_eq!(i.target_id, "01J8XS7OBSERVATION0000000001");
    assert_eq!(i.reason.as_deref(), Some("keep this"));
    assert_eq!(i.expires_at, Some(1_746_748_800_000));
}

#[test]
fn summary_input_round_trip() {
    let i: SummaryInput = round_trip("summary_input.json");
    assert_eq!(i.capsule_id, "01J8XS7CAPSULE0000000000002");
    assert_eq!(i.confidence, 0.9);
    assert_eq!(
        i.evidence_refs,
        vec!["01J8XS7OBSERVATION0000000003".to_string()]
    );
}

#[test]
fn list_observations_request_round_trip() {
    let r: ListObservationsRequest = round_trip("list_observations_request.json");
    assert_eq!(
        r.kinds,
        vec![ObservationKind::Message, ObservationKind::Command]
    );
    assert_eq!(r.since, Some(1_746_662_400_000));
    assert_eq!(r.until, Some(1_746_748_800_000));
    assert_eq!(r.limit, Some(100));
    assert_eq!(r.cursor.as_deref(), Some("opaque-cursor-token"));
    assert_eq!(r.include_redacted, Some(false));
}

#[test]
fn list_observations_result_round_trip() {
    let r: ListObservationsResult = round_trip("list_observations_result.json");
    assert_eq!(r.observations.len(), 1);
    assert_eq!(r.observations[0].kind, ObservationKind::ToolCall);
    assert_eq!(r.next_cursor.as_deref(), Some("opaque-cursor-token"));
}

#[test]
fn retrieve_options_round_trip() {
    let o: RetrieveOptions = round_trip("retrieve_options.json");
    assert_eq!(o.query, "brown fox");
    assert_eq!(o.token_budget, Some(2000));
    assert_eq!(o.max_candidates, Some(10));
    assert_eq!(o.include_redacted, Some(false));
}

#[test]
fn provider_search_result_round_trip() {
    let r: ProviderSearchResult = round_trip("provider_search_result.json");
    assert_eq!(r.score, 0.87);
    assert_eq!(r.match_context.as_deref(), Some("auth middleware"));
    match r.entity {
        RetrievedEntity::Observation(o) => {
            assert_eq!(o.id, "01J8XS7OBSERVATION0000000001");
            assert_eq!(o.kind, ObservationKind::ToolCall);
            assert_eq!(o.content, "rg --files src/");
        }
        RetrievedEntity::Summary(_) => panic!("expected observation in provider result"),
    }
}

#[test]
fn redaction_evidence_round_trip() {
    let e: RedactionEvidence = round_trip("redaction_evidence.json");
    assert_eq!(e.count, 2);
    assert_eq!(
        e.classes,
        vec![
            "credentialAssignment".to_string(),
            "bearerToken".to_string()
        ]
    );
}

#[test]
fn retrieve_query_mode_wire_format() {
    let absent: RetrieveOptions = serde_json::from_value(json!({"query": "q", "scopeIds": {}}))
        .expect("query mode is optional");
    assert_eq!(absent.query_mode, None);
    assert_eq!(absent.query_mode.unwrap_or_default(), QueryMode::Literal);
    assert!(serde_json::to_value(&absent)
        .unwrap()
        .get("queryMode")
        .is_none());

    for (wire, mode) in [
        ("literal", QueryMode::Literal),
        ("advanced", QueryMode::Advanced),
    ] {
        let opts: RetrieveOptions =
            serde_json::from_value(json!({"query": "q", "scopeIds": {}, "queryMode": wire}))
                .expect("known query mode parses");
        assert_eq!(opts.query_mode, Some(mode));
        assert_eq!(serde_json::to_value(&opts).unwrap()["queryMode"], wire);
    }

    assert!(serde_json::from_value::<RetrieveOptions>(
        json!({"query": "q", "scopeIds": {}, "queryMode": "raw"})
    )
    .is_err());
}

#[test]
fn retrieve_exclude_session_ids_wire_format() {
    let absent_json = json!({"query": "q", "scopeIds": {}});
    let absent: RetrieveOptions =
        serde_json::from_value(absent_json.clone()).expect("exclusion list is optional");
    assert!(absent.exclude_session_ids.is_empty());
    // Absent and empty both re-serialise without the key, byte-identical.
    assert_eq!(serde_json::to_value(&absent).unwrap(), absent_json);
    let empty: RetrieveOptions =
        serde_json::from_value(json!({"query": "q", "scopeIds": {}, "excludeSessionIds": []}))
            .unwrap();
    assert_eq!(empty, absent);

    let set_json = json!({"query": "q", "scopeIds": {}, "excludeSessionIds": ["a", "b"]});
    let set: RetrieveOptions = serde_json::from_value(set_json.clone()).unwrap();
    assert_eq!(
        set.exclude_session_ids,
        vec!["a".to_string(), "b".to_string()]
    );
    assert_eq!(serde_json::to_value(&set).unwrap(), set_json);

    let provider: ProviderSearchOptions =
        serde_json::from_value(json!({"query": "q", "scopeIds": {}})).unwrap();
    assert!(provider.exclude_session_ids.is_empty());
    assert!(serde_json::to_value(&provider)
        .unwrap()
        .get("excludeSessionIds")
        .is_none());
    let provider: ProviderSearchOptions =
        serde_json::from_value(json!({"query": "q", "scopeIds": {}, "excludeSessionIds": ["a"]}))
            .unwrap();
    assert_eq!(provider.exclude_session_ids, vec!["a".to_string()]);
}
