//! Read historical evidence only through the active native session grant.
use super::{Tool, ToolDefinition, ToolResult};
use crate::{
    permissions::ToolRisk,
    sessions::{
        readback::{ReadArgs, ReadSnapshot},
        trace,
    },
};
use serde_json::{json, Value};
use std::any::Any;
pub struct ReadSessionEventsTool;
impl Tool for ReadSessionEventsTool {
    fn name(&self) -> &str {
        "read_session_events"
    }
    fn definition(&self) -> ToolDefinition {
        ToolDefinition { name:self.name().into(), description:"Read persisted historical session evidence by sequence. Read-only; does not replay actions. Owner is native. Child access is limited to frozen source fields and its own subtree; omitted or expired evidence cannot be recovered.".into(),
            input_schema:json!({"type":"object","additionalProperties":false,"properties":{
                "startSequence":{"type":"integer","minimum":1},"endSequenceExclusive":{"type":"integer","minimum":2},
                "cursor":{"type":["object","null"],"description":"Pass the exact nextCursor from the preceding page."},
                "maxChars":{"type":"integer","minimum":1,"maximum":16000,"default":16000}}}) }
    }
    fn risk(&self, args: &Value) -> Result<ToolRisk, String> {
        ReadArgs::parse(args)?;
        Ok(ToolRisk::ReadOnly)
    }
    fn authorize(&self, args: &Value) -> Result<(ToolRisk, Option<Box<dyn Any + Send>>), String> {
        let args = ReadArgs::parse(args)?;
        let trace = trace::current().ok_or("No active native session evidence scope")?;
        Ok((
            ToolRisk::ReadOnly,
            Some(Box::new(trace.read_snapshot(&args)?)),
        ))
    }
    fn execute(&self, args: &Value) -> Result<ToolResult, String> {
        let (_, scope) = self.authorize(args)?;
        self.execute_authorized(args, scope.as_deref().map(|s| s as &dyn Any))
    }
    fn execute_authorized(
        &self,
        args: &Value,
        context: Option<&dyn Any>,
    ) -> Result<ToolResult, String> {
        let snapshot = context
            .and_then(|c| c.downcast_ref::<ReadSnapshot>())
            .ok_or("Missing native session read authorization")?;
        let page = ReadArgs::parse(args)?.page(snapshot)?;
        let text =
            serde_json::to_string(&page).map_err(|_| "Could not encode session evidence page")?;
        if text.len() > 65536 {
            return Err("Session evidence page metadata exceeds output limit".into());
        }
        Ok(ToolResult::text(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        observability::ObservabilityConfig,
        sessions::{
            trace::{enter, Trace},
            SessionStore,
        },
        tools::Tool,
    };
    use serde_json::json;
    fn journal() -> (tempfile::TempDir, crate::sessions::SessionJournal, String) {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path(), ObservabilityConfig::default().session).unwrap();
        let journal = store
            .open(None, None, chrono::Utc::now().fixed_offset())
            .unwrap();
        let turn = journal.start_turn("private parent input").unwrap();
        (dir, journal, turn)
    }
    fn read(args: serde_json::Value) -> serde_json::Value {
        serde_json::from_str(&ReadSessionEventsTool.execute(&args).unwrap().message).unwrap()
    }
    #[test]
    fn references_beyond_retained_history_report_unavailable() {
        let (_dir, j, t) = journal();
        let _guard = enter(Trace::root(j, &t));
        let page = read(json!({"startSequence":999}));
        assert_eq!(page["unavailable"], true);
    }
    #[test]
    fn no_native_session_and_owner_arguments_fail_closed() {
        assert!(ReadSessionEventsTool.execute(&json!({})).is_err());
        let (_dir, j, t) = journal();
        let _guard = enter(Trace::root(j, &t));
        assert!(ReadSessionEventsTool
            .execute(&json!({"sessionId":"another"}))
            .is_err());
        assert!(ReadSessionEventsTool
            .execute(&json!({"maxChars":0}))
            .is_err());
        assert!(ReadSessionEventsTool
            .execute(&json!({"maxChars":16001}))
            .is_err());
        assert!(ReadSessionEventsTool
            .execute(&json!({"startSequence":4,"endSequenceExclusive":2}))
            .is_err());
    }
    #[test]
    fn paged_unicode_evidence_reassembles_exactly_without_replaying_actions() {
        let (_dir, j, t) = journal();
        let seq = j
            .record(
                &t,
                "tool_result",
                json!({"output":"Đọc 🦀 kết quả".repeat(30),"success":false}),
            )
            .unwrap();
        let before = j.snapshot_events().unwrap().len();
        let _guard = enter(Trace::root(j.clone(), &t));
        let mut cursor = serde_json::Value::Null;
        let mut content = String::new();
        loop {
            let page = read(
                json!({"startSequence":seq,"endSequenceExclusive":seq+1,"maxChars":7,"cursor":cursor}),
            );
            let fragment = page["event"]["content"].as_str().unwrap();
            assert!(fragment.chars().count() <= 7);
            content.push_str(fragment);
            cursor = page["nextCursor"].clone();
            if cursor.is_null() {
                break;
            }
        }
        let restored: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(restored["output"], "Đọc 🦀 kết quả".repeat(30));
        assert_eq!(restored["success"], false);
        assert_eq!(j.snapshot_events().unwrap().len(), before);
    }
    #[test]
    fn authorization_captures_owner_for_managed_worker_instead_of_worker_tls() {
        let (_a, ja, ta) = journal();
        let (_b, jb, tb) = journal();
        ja.record(&ta, "progress", json!({"message":"OWNER_A"}))
            .unwrap();
        jb.record(&tb, "progress", json!({"message":"OWNER_B"}))
            .unwrap();
        let guard = enter(Trace::root(ja, &ta));
        let (_, scope) = ReadSessionEventsTool
            .authorize(&json!({"startSequence":2}))
            .unwrap();
        drop(guard);
        let _other = enter(Trace::root(jb, &tb));
        let result = ReadSessionEventsTool
            .execute_authorized(
                &json!({"startSequence":2}),
                scope.as_deref().map(|s| s as &dyn std::any::Any),
            )
            .unwrap();
        assert!(result.message.contains("OWNER_A"));
        assert!(!result.message.contains("OWNER_B"));
    }
    #[test]
    fn fork_grants_only_frozen_source_fields_and_never_sibling_or_future_parent_data() {
        let (_dir, j, t) = journal();
        let seq = j
            .record(
                &t,
                "tool_result",
                json!({"output":"GRANTED_OUTPUT","summary":"WITHHELD_OUTCOME"}),
            )
            .unwrap();
        j.prepare_context(
            &t,
            Default::default(),
            json!({"historyItemIds":[format!("{seq}:/output:v1")]}),
        )
        .unwrap();
        let root = Trace::root(j.clone(), &t);
        let child = root.freeze_for_readback(true).unwrap().child("child-a");
        child.record("child_run_started", json!({})).unwrap();
        child
            .record("progress", json!({"message":"OWN_CHILD"}))
            .unwrap();
        root.child("sibling")
            .record("progress", json!({"message":"SIBLING_PRIVATE"}))
            .unwrap();
        root.record("progress", json!({"message":"FUTURE_PARENT"}))
            .unwrap();
        let _guard = enter(child);
        let first = read(json!({"startSequence":seq,"endSequenceExclusive":seq+1}));
        let body = first.to_string();
        assert!(body.contains("GRANTED_OUTPUT"));
        assert!(!body.contains("WITHHELD_OUTCOME"));
        assert!(body.contains("withheld"));
        let own = read(json!({"startSequence":5}));
        assert!(own.to_string().contains("OWN_CHILD"));
        let hidden = read(json!({"startSequence":6})).to_string();
        assert!(!hidden.contains("SIBLING_PRIVATE"));
        assert!(!hidden.contains("FUTURE_PARENT"));
    }
    #[test]
    fn task_only_child_cannot_read_parent_even_when_tool_is_granted() {
        let (_dir, j, t) = journal();
        j.prepare_context(
            &t,
            Default::default(),
            json!({"historyItemIds":["1:/input:v1"]}),
        )
        .unwrap();
        let child = Trace::root(j.clone(), &t)
            .freeze_for_readback(false)
            .unwrap()
            .child("task-only");
        child.record("child_run_started", json!({})).unwrap();
        let _guard = enter(child);
        let response = read(json!({"startSequence":1,"endSequenceExclusive":2}));
        assert!(!response.to_string().contains("private parent input"));
        assert_eq!(response["unavailable"], true);
    }
    #[test]
    fn nested_fork_intersects_parent_grants_and_can_read_own_descendants() {
        let (_dir, j, t) = journal();
        let seq = j
            .record(
                &t,
                "tool_result",
                json!({"output":"ALLOWED","summary":"HIDDEN"}),
            )
            .unwrap();
        j.prepare_context(
            &t,
            Default::default(),
            json!({"historyItemIds":[format!("{seq}:/output:v1")]}),
        )
        .unwrap();
        let root = Trace::root(j.clone(), &t);
        let child = root.freeze_for_readback(true).unwrap().child("child-a");
        child.record("child_run_started", json!({})).unwrap();
        child.record("child_context_prepared",json!({"historyItemIds":[format!("{seq}:/output:v1"),format!("{seq}:/summary:v1")]})).unwrap();
        let grandchild = child.freeze_for_readback(true).unwrap().child("grandchild");
        grandchild.record("child_run_started", json!({})).unwrap();
        grandchild
            .record("progress", json!({"message":"DESCENDANT_EVIDENCE"}))
            .unwrap();
        let guard = enter(grandchild);
        let page = read(json!({"startSequence":seq,"endSequenceExclusive":seq+1})).to_string();
        assert!(page.contains("ALLOWED"));
        assert!(!page.contains("HIDDEN"));
        drop(guard);
        let _guard = enter(child);
        let page = read(json!({"startSequence":7})).to_string();
        assert!(page.contains("DESCENDANT_EVIDENCE"));
    }
    #[test]
    fn omitted_or_changed_manifest_page_cannot_grant_original_output() {
        use sha2::{Digest, Sha256};
        for (mode, hash, allowed) in [
            (
                "omission_marker",
                format!("{:x}", Sha256::digest(b"OMITTED_PARENT")),
                false,
            ),
            ("selected", "wrong-digest".into(), false),
            (
                "selected",
                format!("{:x}", Sha256::digest(b"OMITTED_PARENT")),
                true,
            ),
        ] {
            let (_dir, j, t) = journal();
            let seq = j
                .record(&t, "context_evidence", json!({"output":"OMITTED_PARENT"}))
                .unwrap();
            j.prepare_context(&t,Default::default(),json!({"manifest":[{"itemId":format!("{seq}:/output:v1"),"mode":mode,"sha256":hash}]})).unwrap();
            let child = Trace::root(j.clone(), &t)
                .freeze_for_readback(true)
                .unwrap()
                .child("child");
            let _guard = enter(child);
            let page = read(json!({"startSequence":seq,"endSequenceExclusive":seq+1}));
            assert_eq!(page.to_string().contains("OMITTED_PARENT"), allowed);
        }
    }
    #[test]
    fn production_child_preparation_preserves_explicit_frozen_field_grants_for_nested_fork() {
        use crate::{
            agents::{LocalAgent, LocalAgentDefinition},
            models::{ModelProvider, ModelRequest},
            runtime::context::{ContextPreparationRequest, RuntimeContext, StaticContext},
        };
        struct Model;
        impl ModelProvider for Model {
            fn complete(&self, _: &ModelRequest) -> Result<String, String> {
                unreachable!()
            }
        }
        let definition=LocalAgentDefinition::from_toml("name='fake'\ndisplay_name='Fake'\nmodel_provider='fake'\nmodel='fake'\nsystem_prompt='system'\nconversation_title_prompt='title'").unwrap();
        let agent = LocalAgent::new(definition, Box::new(Model));
        let (_dir, j, t) = journal();
        let seq = j
            .record(&t, "tool_result", json!({"output":"FROZEN_EVIDENCE"}))
            .unwrap();
        j.prepare_context(
            &t,
            Default::default(),
            json!({"historyItemIds":[format!("{seq}:/output:v1")]}),
        )
        .unwrap();
        let child = Trace::root(j.clone(), &t)
            .freeze_for_readback(true)
            .unwrap()
            .child("child-a");
        let history = vec![crate::conversations::ConversationMessage {
            role: crate::conversations::MessageRole::Assistant,
            content: "FROZEN_EVIDENCE".into(),
            created_at: chrono::Utc::now(),
        }];
        let mut inner = StaticContext {
            reasoning_indices: vec![],
            latest_cycle_start: 0,
            history: history.as_slice().into(),
            activity_context: None,
        };
        let mut context = crate::sessions::trace::WorkerContext {
            inner: &mut inner,
            trace: Some(&child),
        };
        context
            .prepare(
                &agent,
                ContextPreparationRequest {
                    input: "next",
                    tools: &[],
                    images: &[],
                    latest_usage: None,
                },
                &mut |_| {},
            )
            .unwrap();
        let grandchild = child.freeze_for_readback(true).unwrap().child("grandchild");
        let _guard = enter(grandchild);
        let page = read(json!({"startSequence":seq,"endSequenceExclusive":seq+1}));
        assert!(page.to_string().contains("FROZEN_EVIDENCE"));
    }
    #[test]
    fn mixed_ranges_report_unavailable_leading_middle_and_trailing_evidence() {
        let (_dir, j, t) = journal();
        let a = j.record(&t, "tool_result", json!({"output":"A"})).unwrap();
        j.record(&t, "progress", json!({"message":"hidden middle"}))
            .unwrap();
        let b = j.record(&t, "tool_result", json!({"output":"B"})).unwrap();
        j.prepare_context(
            &t,
            Default::default(),
            json!({"historyItemIds":[format!("{a}:/output:v1"),format!("{b}:/output:v1")]}),
        )
        .unwrap();
        let child = Trace::root(j, &t)
            .freeze_for_readback(true)
            .unwrap()
            .child("child");
        let _guard = enter(child);
        let first = read(json!({"startSequence":1,"endSequenceExclusive":9}));
        assert_eq!(
            first["unavailableRanges"],
            json!([{"start":1,"endExclusive":2},{"start":3,"endExclusive":4}])
        );
        let second =
            read(json!({"cursor":first["nextCursor"],"startSequence":1,"endSequenceExclusive":9}));
        assert_eq!(
            second["unavailableRanges"],
            json!([{"start":5,"endExclusive":9}])
        );
        assert!(!first.to_string().contains("hidden middle"));
    }
    #[test]
    fn descendant_read_index_tracks_new_child_events_after_an_earlier_page() {
        let (_dir, j, t) = journal();
        let child = Trace::root(j.clone(), &t)
            .freeze_for_readback(false)
            .unwrap()
            .child("child-a");
        let _guard = enter(child.clone());
        assert_eq!(
            read(json!({"startSequence":1,"endSequenceExclusive":2}))["unavailable"],
            true
        );
        let grandchild = child.child("grandchild");
        grandchild.record("child_run_started", json!({})).unwrap();
        grandchild
            .record("progress", json!({"message":"NEW_DESCENDANT"}))
            .unwrap();
        let seq = j.metadata().unwrap().last_sequence;
        assert!(
            read(json!({"startSequence":seq,"endSequenceExclusive":seq+1}))
                .to_string()
                .contains("NEW_DESCENDANT")
        );
    }
    #[test]
    fn cursor_cannot_be_reused_for_another_native_owner_or_range() {
        let (_a, ja, ta) = journal();
        let (_b, jb, tb) = journal();
        let guard = enter(Trace::root(ja, &ta));
        let page = read(json!({"maxChars":1}));
        let cursor = page["nextCursor"].clone();
        assert!(!cursor.is_null());
        assert!(ReadSessionEventsTool
            .execute(&json!({"cursor":cursor,"startSequence":2}))
            .is_err());
        drop(guard);
        let _other = enter(Trace::root(jb, &tb));
        assert!(ReadSessionEventsTool
            .execute(&json!({"cursor":cursor}))
            .is_err());
    }
}
