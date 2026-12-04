//! Record provenance for the context projected from the owning session.
use super::{ContextCursor, SessionJournal};
use crate::{
    agents::Agent,
    conversations::ConversationId,
    permissions::ToolEvent,
    runtime::context::{ContextPreparationRequest, PreparedContext, RuntimeContext},
};
use serde_json::json;
use sha2::{Digest, Sha256};
pub(crate) struct SessionContext<'a> {
    pub native_envelope: bool,
    pub frozen_metadata: Option<serde_json::Value>,
    pub frozen_cursor: ContextCursor,
    pub cancelled: Option<&'a std::sync::atomic::AtomicBool>,
    pub journal: &'a SessionJournal,
    pub turn: &'a str,
    pub conversation_id: Option<&'a ConversationId>,
    pub retry: &'a crate::models::RetryPolicy,
    pub selected_input: Option<String>,
    pub compaction: std::cell::RefCell<super::compaction::TurnCompactionState>,
    pub manifest: std::cell::RefCell<Vec<serde_json::Value>>,
    pub delivery_failed: &'a std::cell::Cell<bool>,
}
impl SessionContext<'_> {
    fn stash_selection(
        &mut self,
        selection: &super::compaction::Selection,
        prepared: &PreparedContext,
    ) -> Result<(), String> {
        self.selected_input = Some(selection.input.clone());
        self.manifest.replace(selection.manifest.clone());
        self.frozen_cursor = ContextCursor {
            checkpoint_id: selection.frontier.view.checkpoint_id.clone(),
            ..Default::default()
        };
        if let Some(metadata) = &mut self.frozen_metadata {
            metadata["recoveryRequired"] = json!(!selection.frontier.view.warnings.is_empty());
            metadata["historyItemIds"] = json!(selection.history_ids);
            metadata["manifest"] = json!(selection.manifest);
            metadata["historyMessages"] = json!(prepared.history.len());
            metadata["historyFingerprint"] =
                json!(crate::conversations::memory_fingerprint(&prepared.history)?);
            metadata["maxOutputTokens"] = json!(prepared.max_output_tokens);
        }
        Ok(())
    }
}
impl RuntimeContext for SessionContext<'_> {
    fn set_native_envelope(&mut self, native: bool) {
        self.native_envelope = native;
    }
    fn preflight_frozen_with_control(
        &self,
        agent: &dyn Agent,
        request: &ContextPreparationRequest<'_>,
        prepared: PreparedContext,
        events: &mut dyn FnMut(&ToolEvent),
        interrupted: &dyn Fn() -> bool,
    ) -> Result<PreparedContext, String> {
        let require_fit = self
            .frozen_metadata
            .as_ref()
            .is_some_and(|v| v["recoveryRequired"] == true);
        crate::runtime::context::preflight_snapshot_policy(
            agent,
            request,
            prepared,
            events,
            interrupted,
            agent.event_compaction_policy().safety_margin_tokens,
            require_fit,
        )
    }
    fn record_frozen_prepared(&mut self, input: &str) -> Result<(), String> {
        if let Some(mut metadata) = self.frozen_metadata.clone() {
            metadata["inputSha256"] = json!(format!("{:x}", Sha256::digest(input.as_bytes())));
            self.journal
                .prepare_context(self.turn, self.frozen_cursor.clone(), metadata)?;
        }
        Ok(())
    }

    fn prepared_input(&self) -> Option<&str> {
        self.selected_input.as_deref()
    }
    fn canonical_evidence(
        &self,
        sequence: u32,
        tool: &str,
        args: &serde_json::Value,
        success: bool,
        output: &str,
        native_execution: bool,
    ) -> Result<Option<(String, String, bool)>, String> {
        let (output, truncated) = self.journal.canonical_output(output, native_execution)?;
        let v = native_execution
            .then(|| serde_json::from_str::<serde_json::Value>(&output).ok())
            .flatten()
            .unwrap_or_default();
        let value = v.get("result").unwrap_or(&v);
        let info = value.get("execution").unwrap_or(value);
        let page = value.get("output").unwrap_or(value);
        let mode = if truncated { "bounded" } else { "selected" };
        let selection = json!({"executionId":info.get("execution_id").or_else(||native_execution.then(||args.get("execution_id")).flatten()),"revision":info.get("revision"),"executionStatus":info.get("status"),"startCursor":page.get("start_cursor"),"nextCursor":page.get("retained_next_cursor").or_else(||page.get("next_cursor")),"sourceNextCursor":page.get("next_cursor"),"truncated":truncated || page["truncated"]==true,"mode":mode,"sha256":super::compaction::bytes_digest(output.as_bytes())});
        let error_anchor = if native_execution && tool == "read_execution" {
            value["error"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 4096)
        } else {
            None
        };
        let event=self.journal.record(self.turn,"context_evidence",json!({"sequence":sequence,"tool":tool,"success":success,"output":output,"errorAnchor":error_anchor,"revision":selection["revision"],"selection":selection}))?;
        Ok(Some((
            format!("{event}:/output:v1"),
            output,
            selection["truncated"] == true,
        )))
    }
    fn check_cancelled(&self) -> Result<(), String> {
        if self.delivery_failed.get() {
            return Err("Response delivery failed".into());
        }
        self.journal.check()?;
        if self
            .cancelled
            .is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed))
        {
            self.journal.compaction_drafts().clear(&self.journal.id())?;
            Err("Request cancelled".into())
        } else {
            Ok(())
        }
    }
    fn record_step(&self, kind: &str, data: serde_json::Value) -> Result<(), String> {
        if kind == "response_accepted" {
            self.compaction
                .borrow_mut()
                .accept(self.journal, self.turn)?;
        }
        self.journal.record(self.turn, kind, data.clone())?;
        if kind == "response_accepted" {
            let manifest = self.manifest.take();
            if !manifest.is_empty() {
                self.journal.record(
                    self.turn,
                    "context_observed",
                    json!({"callId":data["callId"],"manifest":manifest}),
                )?;
            }
        }
        Ok(())
    }
    fn prepare(
        &mut self,
        agent: &dyn Agent,
        request: ContextPreparationRequest<'_>,
        events: &mut dyn FnMut(&ToolEvent),
    ) -> Result<PreparedContext, String> {
        self.prepare_with_control(agent, request, events, &|| false)
    }
    fn prepare_with_control(
        &mut self,
        agent: &dyn Agent,
        request: ContextPreparationRequest<'_>,
        events: &mut dyn FnMut(&ToolEvent),
        interrupted: &dyn Fn() -> bool,
    ) -> Result<PreparedContext, String> {
        self.check_cancelled()?;
        let tools = request
            .tools
            .iter()
            .map(|t| json!({"name":t.name,"description":t.description,"schema":t.input_schema}))
            .collect::<Vec<_>>();
        self.frozen_metadata = Some(
            json!({"source":"session_events_and_current_continuation","conversationId":self.conversation_id,
            "toolNames":request.tools.iter().map(|t|&t.name).collect::<Vec<_>>(),"toolCatalogSha256":format!("{:x}",Sha256::digest(serde_json::to_vec(&tools).map_err(|_|"Could not fingerprint session tool catalog")?)),
            "imageCount":request.images.len(),"model":agent.model_name()}),
        );
        let policy = agent.event_compaction_policy();
        let interrupted = || {
            interrupted()
                || self
                    .cancelled
                    .is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed))
                || self.delivery_failed.get()
                || self.journal.check().is_err()
        };
        let result = super::compaction::operate(
            &mut super::compaction::Operation {
                journal: self.journal,
                native_envelope: self.native_envelope,
                agent,
                request: ContextPreparationRequest { ..request },
                turn: Some(self.turn),
                depth: Default::default(),
                policy: &policy,
                retry: self.retry,
                interrupted: &interrupted,
                progress: &mut |progress| events(&ToolEvent::Compaction { progress }),
            },
            self.compaction.get_mut(),
        )?;
        let max = agent
            .model_limits()?
            .map(|l| l.context_window)
            .into_iter()
            .chain(agent.independent_token_limits()?.0)
            .min();
        events(&ToolEvent::ContextStatus {
            status: crate::runtime::context::ContextStatus {
                available: max.is_some() && result.tokens.is_some(),
                message: if result.message.is_empty() {
                    "Model capacity unknown; configure model limits to check context fit".into()
                } else {
                    result.message.clone()
                },
                estimated: result.estimated,
                input_tokens: result.tokens,
                max_tokens: max,
            },
        });
        let prepared = PreparedContext {
            history: result.history.clone(),
            memory_blocks: vec![],
            activity_context: String::new(),
            max_output_tokens: result.max_output,
        };
        self.stash_selection(&result, &prepared)?;
        self.check_cancelled()?;
        self.record_frozen_prepared(&result.input)?;
        Ok(prepared)
    }
}
