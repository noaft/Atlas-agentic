use super::records::*;
use serde_json::json;

#[test]
fn generation_signal_applies_final_records_and_runtime_assigns_ids() {
    let mut target = String::new();
    let mut accepted = vec![];
    let first: RecordPage = serde_json::from_value(json!({"target":"goal","records":[{"action":"edit","change":"src/a.rs"}],"signal":"continue"})).unwrap();
    assert!(!first.append(&mut target, &mut accepted).unwrap());
    let last: RecordPage = serde_json::from_value(json!({"target":"goal updated","records":[{"action":"check","change":"tests fail"}],"signal":"done"})).unwrap();
    assert!(last.append(&mut target, &mut accepted).unwrap());
    assert_eq!(accepted.len(), 2);
    assert_eq!(target, "goal updated");
    assert!(!accepted.remove(0).into_record().id.is_empty());
    for raw in [
        json!({"target":"goal","records":[],"processedThrough":"a","done":true}),
        json!({"target":"goal","records":[{"id":"forged","action":"x","change":"y"}],"signal":"done"}),
        json!({"target":"goal","records":[],"signal":"invalid"}),
        json!({"target":"goal","records":[],"signal":null}),
    ] {
        assert!(serde_json::from_value::<RecordPage>(raw).is_err());
    }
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
fn blank_records_and_no_progress_leave_accepted_data_unchanged() {
    let mut target = "original".to_owned();
    let mut records = vec![];
    for raw in [
        json!({"target":"x","records":[{"action":" ","change":"x"}],"signal":"done"}),
        json!({"target":"x","records":[],"signal":"continue"}),
    ] {
        let batch: RecordPage = serde_json::from_value(raw).unwrap();
        assert!(batch.append(&mut target, &mut records).is_err());
        assert_eq!(target, "original");
        assert!(records.is_empty());
    }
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

#[test]
fn missing_signal_defaults_to_done_including_empty_records() {
    for records in [json!([]), json!([{"action":"edit","change":"src/a.rs"}])] {
        let page: RecordPage =
            serde_json::from_value(json!({"target":"goal","records":records})).unwrap();
        let mut target = String::new();
        let mut accepted = vec![];
        assert!(page.append(&mut target, &mut accepted).unwrap());
        assert_eq!(accepted.len(), records.as_array().unwrap().len());
        assert_eq!(target, "goal");
    }
}
