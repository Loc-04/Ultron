//! The wire contract, checked against the real Rust serialization.
//!
//! The schema lives in `ultron::api_contract`. This test does not compare it
//! with a second hand-written table: it builds actual values, serializes them
//! with serde exactly as the server does, and validates the produced JSON
//! against the schema. It also checks the reverse direction (serde can read
//! what the schema promises) and that the checked-in generated artifacts are
//! exactly what the generator renders, so a shape change cannot land without
//! regenerating the Web and Python consumers.

use serde_json::{Value, json};
use ultron::api_contract::{
    self, STAGES, contract, enum_wire_values, generated_files, validate, validate_named,
    workspace_root,
};
use ultron::search::{
    Answer, Evidence, EvidenceComparison, EvidenceRelation, PageContent, SearchResult,
};
use ultron::server::{
    CancelRequest, HandoffRedeemRequest, HandoffResponse, PipelineRequest, Progress, RecallHit,
    RecallRequest, STAGES as SERVER_STAGES, SearchHit, SearchRequest, SearchResponse,
    SessionRequest,
};

fn valid(name: &str, value: &Value) {
    if let Err(errors) = validate_named(name, value) {
        panic!("{name} does not match the contract:\n  {}", errors.join("\n  "));
    }
}

#[test]
fn relation_wire_names_match_the_client_and_read_legacy_values() {
    for (relation, legacy) in [
        (EvidenceRelation::Agree, "Agree"),
        (EvidenceRelation::NumericDifference, "NumericDifference"),
        (EvidenceRelation::NegationDifference, "NegationDifference"),
        (EvidenceRelation::TimeContextDifference, "TimeContextDifference"),
        (EvidenceRelation::NotComparable, "NotComparable"),
    ] {
        let wire = serde_json::to_value(relation).unwrap();
        assert_eq!(wire, relation.as_str());
        assert_eq!(serde_json::from_value::<EvidenceRelation>(wire).unwrap(), relation);
        assert_eq!(serde_json::from_value::<EvidenceRelation>(serde_json::json!(legacy)).unwrap(), relation);
    }
}

#[test]
fn every_relation_variant_is_in_the_contract() {
    let declared = enum_wire_values("EvidenceRelation");
    for relation in [
        EvidenceRelation::Agree,
        EvidenceRelation::NumericDifference,
        EvidenceRelation::NegationDifference,
        EvidenceRelation::TimeContextDifference,
        EvidenceRelation::NotComparable,
    ] {
        let wire = serde_json::to_value(relation).unwrap();
        let wire = wire.as_str().unwrap();
        assert!(
            declared.contains(&wire),
            "EvidenceRelation::{relation:?} serializes to {wire:?}, which the contract does not declare ({declared:?})"
        );
    }
}

#[test]
fn progress_stages_are_the_same_value_in_both_paths() {
    assert_eq!(SERVER_STAGES, STAGES);
    assert!(api_contract::schema_named("ProgressStage").is_some());
    assert_eq!(enum_wire_values("ProgressStage"), STAGES.to_vec());
    for stage in STAGES {
        let value = serde_json::to_value(Progress {
            request_id: "req-1".into(),
            stage,
            query: "q".into(),
            detail: "d".into(),
        })
        .unwrap();
        valid("Progress", &value);
    }
}

#[test]
fn http_response_preserves_nonempty_evidence_comparisons() {
    let answer = Answer {
        text: "Sources differ: 10 versus 12.".into(),
        citations: vec![SearchResult {
            title: "A".into(),
            url: "https://a.test".into(),
            snippet: "10 items".into(),
            source: "a".into(),
            score: 1.0,
        }],
        sub_queries: vec!["example query".into()],
        elapsed_ms: 7,
        engines_used: vec!["fixture".into()],
        engines_failed: vec![],
        pages: vec![PageContent {
            url: "https://a.test".into(),
            title: "A".into(),
            text: "A says 10 items.".into(),
        }],
        deduped: vec![],
        plan: None,
        evidence: vec![Evidence {
            id: "e1".into(), url: "https://a.test".into(), title: "A".into(),
            source: "a".into(), excerpt: "10 items".into(), start: 0, end: 9, score: 1.0,
        }],
        comparisons: vec![EvidenceComparison {
            left_id: "e1".into(), right_id: "e2".into(),
            left_url: "https://a.test".into(), right_url: "https://b.test".into(),
            relation: EvidenceRelation::NumericDifference, note: "different values".into(),
            left_value: Some(10.0), right_value: Some(12.0), unit: Some("items".into()),
            time_context: None,
        }],
    };

    let value = serde_json::to_value(SearchResponse::from_answer("test".into(), answer, 1)).unwrap();
    assert_eq!(value["evidence"][0]["id"], "e1");
    assert_eq!(value["comparisons"][0]["relation"], "numeric_difference");
    assert_eq!(value["comparisons"][0]["left_value"], 10.0);
    assert_eq!(value["comparisons"][0]["right_value"], 12.0);
    assert_eq!(value["stored_units"], 1);
    // The handler adds these two keys to the same envelope.
    let mut envelope = value;
    envelope["request_id"] = json!("req-1");
    envelope["offline"] = json!(false);
    valid("SearchResponse", &envelope);
}

#[test]
fn empty_response_still_matches_the_contract() {
    let answer = Answer {
        text: String::new(),
        citations: vec![],
        sub_queries: vec![],
        elapsed_ms: 0,
        engines_used: vec![],
        engines_failed: vec![],
        pages: vec![],
        deduped: vec![],
        plan: None,
        evidence: vec![],
        comparisons: vec![],
    };
    let mut value =
        serde_json::to_value(SearchResponse::from_answer("q".into(), answer, 0)).unwrap();
    value["request_id"] = json!("req-2");
    value["offline"] = json!(true);
    valid("SearchResponse", &value);
}

#[test]
fn requests_round_trip_through_serde_and_the_contract() {
    let search = SearchRequest { query: "q".into(), offline: true, request_id: Some("id-1".into()) };
    valid("SearchRequest", &serde_json::to_value(&search).unwrap());

    let minimal: SearchRequest = serde_json::from_value(json!({"query": "q"})).unwrap();
    assert!(!minimal.offline);
    assert_eq!(minimal.request_id, None);
    valid("SearchRequest", &json!({"query": "q"}));

    let recall = RecallRequest { query: "q".into(), limit: Some(5) };
    valid("RecallRequest", &serde_json::to_value(&recall).unwrap());
    let cancel = CancelRequest { request_id: "id-1".into() };
    valid("CancelRequest", &serde_json::to_value(&cancel).unwrap());
    let session = SessionRequest { token: "t".into() };
    valid("SessionRequest", &serde_json::to_value(&session).unwrap());
    let redeem = HandoffRedeemRequest { code: "abc".into() };
    valid("HandoffRedeemRequest", &serde_json::to_value(&redeem).unwrap());
    let handoff = HandoffResponse { code: "abc".into(), expires_in: 60 };
    valid("HandoffResponse", &serde_json::to_value(&handoff).unwrap());
    let pipeline = PipelineRequest { query: Some("q".into()) };
    valid("PipelineRequest", &serde_json::to_value(&pipeline).unwrap());
    valid("PipelineRequest", &serde_json::to_value(PipelineRequest::default()).unwrap());
}

#[test]
fn response_shapes_match_the_contract() {
    let hit = SearchHit {
        title: "T".into(), url: "https://a.test".into(), snippet: "s".into(),
        source: "a".into(), score: 0.5,
    };
    valid("SearchHit", &serde_json::to_value(&hit).unwrap());

    let recall_hit = RecallHit {
        id: 1, title: "T".into(), snippet: "s".into(), body: "b".into(), kind: "web".into(),
        source: "a".into(), url: "https://a.test".into(), created_at: 2,
        origin_query: None, score: 0.25,
    };
    valid("RecallHit", &serde_json::to_value(&recall_hit).unwrap());
    valid("RecallResponse", &json!({"query": "q", "hits": [], "count": 0}));
    valid("RecallResponse", &json!({"query": "q", "hits": [serde_json::to_value(&recall_hit).unwrap()], "count": 1}));

    valid("CancelResponse", &json!({"request_id": "id-1", "cancelled": true}));
    valid("SessionResponse", &json!({"ok": true}));
    valid("StopResponse", &json!({"stopping": true, "message": "m"}));
}

#[test]
fn progress_event_matches_the_emitted_wire_shape() {
    // Exactly what `AppState::emit_progress` builds.
    let event = json!({
        "type": "query_progress",
        "request_id": "req-1",
        "stage": "fetch",
        "query": "q",
        "detail": "d",
    });
    valid("ProgressEvent", &event);
}

#[test]
fn error_envelope_matches_the_contract() {
    let envelope = json!({"error": {"code": "bad_request", "message": "m", "request_id": "req-1"}});
    valid("ErrorResponse", &envelope);
}

#[test]
fn the_validator_rejects_drift() {
    // A renamed field is caught in both directions.
    let renamed = json!({"query": "q", "answer": "", "hits": [], "evidence": [],
        "comparisons": [], "sub_queries": [], "elapsed_ms": 0, "engines_used": [],
        "engines_failed": [], "stored_units": 0, "offline": false, "request_id": "r"});
    assert!(validate_named("SearchResponse", &renamed).is_err(), "a wrong key must fail");

    // A missing required field is caught.
    let missing = json!({"query": "q"});
    assert!(validate_named("SearchResponse", &missing).is_err());

    // A wrong scalar type is caught.
    let wrong = json!({"query": "q", "answer": 1, "citations": [], "evidence": [],
        "comparisons": [], "sub_queries": [], "elapsed_ms": 0, "engines_used": [],
        "engines_failed": [], "stored_units": 0, "offline": false, "request_id": "r"});
    assert!(validate_named("SearchResponse", &wrong).is_err());

    // An unknown enum value is caught.
    assert!(validate_named("EvidenceRelation", &json!("Different")).is_err());

    // And the schema knows every declared name.
    for schema in contract() {
        assert!(api_contract::schema_named(schema.name()).is_some());
    }
}

#[test]
fn the_generated_artifacts_have_not_drifted() {
    let root = workspace_root();
    for file in generated_files() {
        let path = root.join(file.path);
        let existing = std::fs::read_to_string(&path).unwrap_or_else(|error| {
            panic!(
                "{} is missing ({error}); regenerate with \
                 `cargo run --no-default-features --example api_contract -- --write`",
                path.display()
            )
        });
        assert_eq!(
            existing, file.contents,
            "{} has drifted; regenerate with \
             `cargo run --no-default-features --example api_contract -- --write`",
            path.display()
        );
    }
}

#[test]
fn the_contract_json_is_stable_and_parseable() {
    let text = api_contract::contract_json();
    let value: Value = serde_json::from_str(&text).unwrap();
    assert!(value.as_array().is_some_and(|entries| entries.len() >= 10));
    assert_eq!(text, api_contract::contract_json());
    // Every named entry can be resolved for validation.
    for schema in contract() {
        assert!(api_contract::schema_named(schema.name()).is_some(), "{}", schema.name());
    }
    // `validate` is the same check `validate_named` uses.
    assert!(validate(&contract()[0], &json!({"query": "q"})).is_ok());
}
