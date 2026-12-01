use super::records::*;
use serde_json::json;

#[test]
fn continuation_requires_a_complete_progressing_prefix_and_native_ids() {
    let ids = vec!["a".to_string(), "b".to_string()];
    let partial = json!({"target":"goal","records":[{"action":"edit","change":"src/a.rs"}],"processedThrough":"a","done":false});
    let batch: RecordBatch = serde_json::from_value(partial).unwrap();
    assert_eq!(batch.consumed(&ids).unwrap(), 1);
    let context = batch.into_context();
    assert!(!context.records[0].id.is_empty());
    assert!(serde_json::from_value::<RecordBatch>(json!({"target":"goal","records":[{"id":"forged","action":"x","change":"y"}],"processedThrough":"a","done":false})).is_err());
    let bad: RecordBatch = serde_json::from_value(
        json!({"target":"goal","records":[],"processedThrough":"a","done":true}),
    )
    .unwrap();
    assert!(bad.consumed(&ids).is_err());
}

#[test]
fn selector_partitions_ids_and_keeps_original_records_exactly() {
    let old = vec![
        Record::new("one".into(), "first".into()),
        Record::new("two".into(), "second".into()),
        Record::new("three".into(), "third".into()),
    ];
    let selection: RecordSelection = serde_json::from_value(json!({"keep":[old[0].id],"drop":[old[1].id],"join":[{"ids":[old[2].id],"records":[{"action":"join","change":"smaller"}]}]})).unwrap();
    let next = selection.apply(&old, false).unwrap();
    assert_eq!(next[0], old[0]);
    assert_eq!(next.len(), 2);
    assert_ne!(next[1].id, old[2].id);
    assert!(
        selection.apply(&old, true).is_err(),
        "protected groups cannot drop records"
    );
    let duplicate: RecordSelection =
        serde_json::from_value(json!({"keep":[old[0].id],"drop":[old[0].id],"join":[]})).unwrap();
    assert!(duplicate.apply(&old, false).is_err());
    let missing: RecordSelection =
        serde_json::from_value(json!({"keep":[],"drop":[],"join":[]})).unwrap();
    assert!(missing.apply(&old, false).is_err());
}

#[test]
fn blank_records_unknown_ids_and_invented_fields_are_rejected() {
    let ids = vec!["a".into()];
    for value in [
        json!({"target":"x","records":[{"action":" ","change":"x"}],"processedThrough":"a","done":true}),
        json!({"target":"x","records":[],"processedThrough":"unknown","done":true}),
    ] {
        let batch: RecordBatch = serde_json::from_value(value).unwrap();
        assert!(batch.consumed(&ids).is_err());
    }
    assert!(serde_json::from_value::<RecordBatch>(
        json!({"target":"x","records":[],"processedThrough":"a","done":true,"tool":"write"})
    )
    .is_err());
}

#[test]
fn ranking_rejects_higher_priority_rewrites_while_lower_priority_records_are_kept() {
    let old = vec![
        Record::new("low".into(), "routine".into()),
        Record::new("high".into(), "important".into()),
    ];
    let selection:RecordSelection=serde_json::from_value(json!({"keep":[old[0].id],"drop":[old[1].id],"join":[],"scores":{old[0].id.clone():1,old[1].id.clone():90}})).unwrap();
    assert!(selection
        .validate_scores(&old, &Default::default())
        .is_err());
}
