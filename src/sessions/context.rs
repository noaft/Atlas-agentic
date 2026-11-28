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
    pub inner: &'a mut dyn RuntimeContext,
    pub journal: &'a SessionJournal,
    pub turn: &'a str,
    pub conversation_id: Option<&'a ConversationId>,
    pub delivery_failed: &'a std::cell::Cell<bool>,
}
impl RuntimeContext for SessionContext<'_> {
    fn check_cancelled(&self) -> Result<(), String> {
        if self.delivery_failed.get() {
            return Err("Response delivery failed".into());
        }
        self.journal.check()?;
        self.inner.check_cancelled()
    }
    fn record_step(&self, kind: &str, data: serde_json::Value) -> Result<(), String> {
        self.journal.record(self.turn, kind, data)?;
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
        let mut saw_status = false;
        let prepared = self.inner.prepare_with_control(
            agent,
            ContextPreparationRequest { ..request },
            &mut |event| {
                saw_status |= matches!(event, ToolEvent::ContextStatus { .. });
                events(event);
            },
            &|| interrupted() || self.journal.check().is_err(),
        )?;
        if !saw_status {
            events(&ToolEvent::ContextStatus {
                status: crate::runtime::context::ContextStatus {
                    available: false,
                    message: "Model capacity unknown; configure model limits to check context fit"
                        .into(),
                    estimated: false,
                    input_tokens: None,
                    max_tokens: None,
                },
            });
        }
        self.check_cancelled()?;
        let tools = request
            .tools
            .iter()
            .map(|t| json!({"name":t.name,"description":t.description,"schema":t.input_schema}))
            .collect::<Vec<_>>();
        let digest = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
        self.journal.prepare_context(self.turn, ContextCursor::default(), json!({
            "source":"session_events_and_current_continuation",
            "conversationId":self.conversation_id,
            "historyMessages":prepared.history.len(),
            "historyFingerprint":crate::conversations::memory_fingerprint(&prepared.history)?,
            "inputSha256":digest(request.input.as_bytes()),
            "toolNames":request.tools.iter().map(|t|&t.name).collect::<Vec<_>>(),
            "toolCatalogSha256":digest(&serde_json::to_vec(&tools).map_err(|_|"Could not fingerprint session tool catalog")?),
            "imageCount":request.images.len(),"model":agent.model_name(),"maxOutputTokens":prepared.max_output_tokens
        }))?;
        Ok(prepared)
    }
}
