use ultron::search::{Answer, Evidence, EvidenceComparison, EvidenceRelation};
use ultron::server::SearchResponse;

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
fn http_response_preserves_nonempty_evidence_comparisons() {
    let answer = Answer {
        text: "Sources differ: 10 versus 12.".into(),
        citations: vec![],
        sub_queries: vec!["example query".into()],
        elapsed_ms: 7,
        engines_used: vec!["fixture".into()],
        engines_failed: vec![],
        pages: vec![],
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
}
