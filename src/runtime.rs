pub mod context;
mod wakeup;
use serde::Serialize;

use crate::{
    agent_output::AgentOutput,
    agents::AgentRegistry,
    conversations::{sanitize_arguments, sanitize_result, ConversationMessage},
    media::ImageData,
    permissions::{
        requires_confirmation, AuthorizationDecision, AuthorizationRequest, MissingAuthorizer,
        PermissionMode, RuntimeStatus, ToolAuthorizer, ToolEvent,
    },
    tools::{ToolAttachment, ToolRegistry},
};

#[derive(Serialize)]
struct ToolExecutionRecord {
    #[serde(skip_serializing_if = "Option::is_none")]
    source_item_id: Option<String>,
    #[serde(skip)]
    native_execution: bool,
    #[serde(skip)]
    bounded: bool,
    tool: String,
    args: serde_json::Value,
    success: bool,
    output: String,
}

impl ToolExecutionRecord {
    fn can_mask_after_observed(&self) -> bool {
        if !self.success || self.bounded {
            return false;
        }
        if !self.native_execution {
            return true;
        }
        crate::sessions::compaction::masking::completed_execution_body(&self.output)
    }
    fn selected(
        mut self,
        sequence: u32,
        context: &dyn context::RuntimeContext,
        native_execution: bool,
    ) -> Result<Self, String> {
        self.native_execution = native_execution;
        if let Some((id, output, bounded)) = context.canonical_evidence(
            sequence,
            &self.tool,
            &self.args,
            self.success,
            &self.output,
            native_execution,
        )? {
            self.bounded = bounded;
            self.source_item_id = Some(id);
            self.output = output;
        }
        Ok(self)
    }
}
#[derive(Serialize)]
struct ToolContinuation<'a> {
    #[serde(rename = "type")]
    message_type: &'static str,
    original_user_request: &'a str,
    tool_results: &'a [ToolExecutionRecord],
    instruction: &'static str,
}

#[derive(Serialize)]
struct ProtocolRepair<'a> {
    #[serde(rename = "type")]
    message_type: &'static str,
    pending_request: &'a str,
    invalid_response: &'a str,
    validation_error: &'a str,
    attempt: usize,
    instruction: &'static str,
}

pub struct Runtime {
    pub(crate) model_retry_policy: crate::models::RetryPolicy,
    agents: AgentRegistry,
    pub(crate) direct_agent: Option<crate::direct_agent::DirectCommand>,
    tools: ToolRegistry,
    pub(crate) execution_scope: crate::executions::ExecutionScope,
    pub(crate) delegation: Option<crate::delegation::Delegation>,
    pub(crate) run_control: Option<crate::agent_runs::RunControl>,
    pub(crate) turn_control: Option<crate::turns::TurnControl>,
    #[cfg(any(unix, windows))]
    pub(crate) owned_process_scope: Option<crate::tools::ProcessScope>,
}

pub struct RuntimeAskCallbacks<'a> {
    pub authorizer: &'a dyn ToolAuthorizer,
    pub on_delta: &'a mut dyn FnMut(&str),
    pub on_tool_event: &'a mut dyn FnMut(&ToolEvent),
}

impl Runtime {
    pub fn new(agents: AgentRegistry) -> Self {
        Self {
            model_retry_policy: Default::default(),
            agents,
            direct_agent: None,
            tools: ToolRegistry::empty(),
            execution_scope: crate::executions::ToolExecutionManager::new()
                .scope(&uuid::Uuid::new_v4().to_string()),
            delegation: None,
            run_control: None,
            turn_control: None,
            #[cfg(any(unix, windows))]
            owned_process_scope: None,
        }
    }

    pub fn with_model_retry_policy(mut self, policy: crate::models::RetryPolicy) -> Self {
        self.model_retry_policy = policy;
        self
    }

    pub fn with_turn_control(mut self, control: crate::turns::TurnControl) -> Self {
        self.turn_control = Some(control);
        self
    }
    pub fn user_stop_requested(&self) -> bool {
        self.turn_control
            .as_ref()
            .is_some_and(|c| c.user_stop_requested())
    }
    pub fn record_displayed_delta(&self, delta: &str) {
        if let Some(control) = &self.turn_control {
            control.record_displayed_delta(delta);
        }
    }
    pub fn reset_displayed_output(&self) {
        if let Some(control) = &self.turn_control {
            control.reset_displayed_output();
        }
    }
    pub fn stopped_prefix(&self) -> Result<Option<String>, String> {
        self.turn_control
            .as_ref()
            .map(|c| c.stopped_prefix())
            .unwrap_or(Ok(None))
    }
    pub fn applied_user_inputs(&self) -> Vec<crate::turns::TurnInput> {
        self.turn_control
            .as_ref()
            .map(|c| c.applied())
            .unwrap_or_default()
    }
    fn check_turn(&self) -> Result<(), String> {
        if let Some(control) = &self.turn_control {
            control.check()?;
        }
        Ok(())
    }
    fn drain_user_inputs(&self, events: &mut dyn FnMut(&ToolEvent)) -> bool {
        let inputs = self
            .turn_control
            .as_ref()
            .map(|c| c.drain())
            .unwrap_or_default();
        let changed = !inputs.is_empty();
        for input in inputs {
            events(&ToolEvent::UserInputAccepted { input });
        }
        changed
    }

    pub fn with_execution_scope(mut self, scope: crate::executions::ExecutionScope) -> Self {
        if let Some(delegation) = &mut self.delegation {
            delegation.set_execution_scope(scope.clone());
        }
        self.execution_scope = scope;
        self
    }

    pub fn with_tools(mut self, tools: ToolRegistry) -> Self {
        self.tools = tools;
        self
    }

    #[cfg(any(unix, windows))]
    pub fn with_process_scope(
        mut self,
        workspace: &std::path::Path,
        scope: crate::tools::ProcessScope,
    ) -> Self {
        self.owned_process_scope = None;
        crate::tools::register_process_tools_in_scope(&mut self.tools, workspace, scope.clone());
        if let Some(delegation) = &mut self.delegation {
            delegation.set_process_scope(scope);
        }
        self
    }
    #[cfg(any(unix, windows))]
    pub(crate) fn with_request_process_scope(
        mut self,
        workspace: &std::path::Path,
        scope: crate::tools::ProcessScope,
        managed: bool,
    ) -> Self {
        crate::tools::register_request_process_tools(
            &mut self.tools,
            workspace,
            scope.clone(),
            managed,
        );
        if let Some(delegation) = &mut self.delegation {
            delegation.set_request_process_scope(scope);
        }
        self
    }

    pub fn with_delegation(mut self, mut delegation: crate::delegation::Delegation) -> Self {
        delegation.set_execution_scope(self.execution_scope.clone());
        crate::delegation::register_tools(&mut self.tools);
        self.delegation = Some(delegation);
        self
    }

    pub fn with_agent_catalog(mut self, catalog: crate::agent_catalog::AgentCatalog) -> Self {
        crate::tools::register_agent_catalog_tools(&mut self.tools, catalog);
        self
    }

    pub(crate) fn select_skills(
        mut self,
        store: &crate::skills::SkillStore,
        ids: &[String],
    ) -> Result<Self, String> {
        self.tools.remove("load_skill");
        if let Some(tool) = crate::tools::LoadSkillTool::selected(store, ids)? {
            self.tools.register(crate::executions::worker::tool(tool));
        }
        Ok(self)
    }

    pub fn restrict_tools(mut self, allowed: &[String]) -> Self {
        self.tools.retain_names(allowed);
        self
    }

    pub fn default_agent(&self) -> Result<&dyn crate::agents::Agent, String> {
        self.agents
            .default_agent()
            .ok_or_else(|| "no agent is registered".into())
    }
    pub fn tool_definitions(&self) -> Vec<crate::tools::ToolDefinition> {
        self.tools.definitions()
    }
    pub fn generate_conversation_title(&self, first_input: &str) -> Result<String, String> {
        if self.is_direct_agent() {
            return Err("Direct agent turns do not request an Atlas title".into());
        }
        self.agents
            .default_agent()
            .ok_or_else(|| "no agent is registered".to_string())?
            .generate_conversation_title(first_input)
    }

    pub fn ask_stream(
        &self,
        prompt: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<String, String> {
        self.ask_stream_with_history(prompt, &[], on_delta)
    }

    pub fn ask_stream_with_history(
        &self,
        prompt: &str,
        history: &[ConversationMessage],
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<String, String> {
        self.ask_stream_with_history_and_authorization(
            prompt,
            history,
            PermissionMode::Ask,
            &MissingAuthorizer,
            on_delta,
            &mut |_| {},
        )
    }

    pub fn ask_stream_with_history_and_authorization(
        &self,
        prompt: &str,
        history: &[ConversationMessage],
        permission_mode: PermissionMode,
        authorizer: &dyn ToolAuthorizer,
        on_delta: &mut dyn FnMut(&str),
        on_tool_event: &mut dyn FnMut(&ToolEvent),
    ) -> Result<String, String> {
        self.ask_stream_with_context_and_authorization(
            prompt,
            history,
            None,
            permission_mode,
            RuntimeAskCallbacks {
                authorizer,
                on_delta,
                on_tool_event,
            },
        )
    }

    pub fn ask_stream_with_context_and_authorization(
        &self,
        prompt: &str,
        history: &[ConversationMessage],
        activity_context: Option<&str>,
        permission_mode: PermissionMode,
        callbacks: RuntimeAskCallbacks<'_>,
    ) -> Result<String, String> {
        let mut context = context::StaticContext {
            reasoning_indices: vec![],
            latest_cycle_start: 0,
            history: history.into(),
            activity_context,
        };
        self.ask_stream_with_managed_context(prompt, &mut context, permission_mode, callbacks)
    }

    pub fn ask_stream_with_managed_context(
        &self,
        prompt: &str,
        context: &mut dyn context::RuntimeContext,
        permission_mode: PermissionMode,
        callbacks: RuntimeAskCallbacks<'_>,
    ) -> Result<String, String> {
        let _turn_consumer = self
            .turn_control
            .as_ref()
            .map(|c| c.acquire_consumer())
            .transpose()?;
        let _execution_consumer = self.execution_scope.acquire_consumer()?;
        let _tool_request_scope = self.tools.request_scope();
        if let Some(command) = &self.direct_agent {
            return self.ask_direct_agent(command, context, permission_mode, callbacks);
        }
        let RuntimeAskCallbacks {
            authorizer,
            on_delta,
            on_tool_event,
        } = callbacks;
        let agent = self
            .agents
            .default_agent()
            .ok_or_else(|| "no agent is registered".to_string())?;
        let tool_definitions = self.tools.definitions();
        let max_tool_calls = agent.max_tool_calls();
        let max_protocol_repairs = agent
            .max_protocol_repairs()
            .or(Some(self.model_retry_policy.max_retries));

        if let Some(control) = &self.turn_control {
            on_tool_event(&ToolEvent::RequestStarted {
                request_id: control.request_id().into(),
            });
            on_tool_event(&ToolEvent::ModelState { generating: false });
        }
        let mut pending_request = prompt.to_string();
        let mut input = pending_request.clone();
        let mut tool_results = Vec::new();
        let mut latest_images: Vec<ImageData> = Vec::new();
        let mut protocol_repairs = 0_usize;
        let mut repair_input: Option<String> = None;
        let mut model_retries = 0_usize;
        let mut inference_snapshot: Option<(context::PreparedContext, String)> = None;
        let mut repair_base: Option<String> = None;
        let mut native_input = false;
        let allow_plain_final = tool_definitions.is_empty();
        let mut first_model_request = true;
        let mut latest_usage = None;
        let mut wakeup_batch: Option<crate::executions::WakeupBatch> = None;
        let mut recorded_wakeup: Option<String> = None;
        let mut control_result: Option<serde_json::Value> = None;
        let mut owned_executions = std::collections::HashMap::<String, (u32, String)>::new();
        let mut pending_executions = wakeup::ExecutionsGuard::new(self.execution_scope.clone());
        let mut next_sequence = 0u32;
        let mut has_wakeup_controls = false;

        loop {
            self.check_turn()?;
            if self.drain_user_inputs(on_tool_event) {
                model_retries = 0;
                protocol_repairs = 0;
                inference_snapshot = None;
                repair_base = None;
                repair_input = None;
            }
            context.check_cancelled()?;
            self.execution_scope.check_open()?;
            if protocol_repairs == 0 && model_retries == 0 {
                if wakeup_batch.is_none() {
                    wakeup_batch = self.execution_scope.claim()?;
                }
                if let Some(batch) = &wakeup_batch {
                    if recorded_wakeup.as_deref() != Some(&batch.batch_id) {
                        context.record_step(
                            "wakeup",
                            serde_json::to_value(batch)
                                .map_err(|_| "Could not encode session wakeup")?,
                        )?;
                        recorded_wakeup = Some(batch.batch_id.clone());
                    }
                }
                for info in self.execution_scope.list()? {
                    if matches!(
                        info.status.as_str(),
                        "succeeded" | "failed" | "cancelled" | "interrupted"
                    ) {
                        pending_executions.remove(&info.execution_id);
                        if let Some((sequence, tool)) = owned_executions.remove(&info.execution_id)
                        {
                            on_tool_event(&ToolEvent::Finished {
                                sequence,
                                tool: tool.clone(),
                                success: info.status == "succeeded",
                                summary: format!("{tool} {}", info.status),
                                details: Some(
                                    serde_json::to_string(&info)
                                        .map_err(|_| "Could not encode execution status")?,
                                ),
                            });
                        }
                    }
                }
                let infos = self.execution_scope.list()?;
                if !infos.is_empty()
                    || has_wakeup_controls
                    || wakeup_batch.is_some()
                    || control_result.is_some()
                {
                    native_input = true;
                    pending_request = wakeup::continuation(
                        prompt,
                        &tool_results,
                        wakeup_batch.as_ref(),
                        control_result.as_ref(),
                        &infos,
                    )?;
                    input.clone_from(&pending_request);
                }
            }
            if let Some(control) = &self.run_control {
                control.check()?;
            }
            if !self.applied_user_inputs().is_empty() {
                native_input = true;
                let continuation = if protocol_repairs > 0 {
                    repair_input.as_ref().unwrap_or(&pending_request).clone()
                } else {
                    pending_request.clone()
                };
                input = serde_json::to_string(&serde_json::json!({
                    "type":"live_user_input", "original_user_request":prompt,
                    "latest_user_messages":self.applied_user_inputs(), "continuation":continuation,
                    "instruction":include_str!("../config/live-input-prompt.md")
                }))
                .map_err(|_| "Could not encode live user input")?;
            }
            self.check_turn()?;
            on_tool_event(&ToolEvent::Status {
                status: if first_model_request {
                    RuntimeStatus::Thinking
                } else {
                    RuntimeStatus::PreparingAnswer
                },
            });
            first_model_request = false;
            let mut final_stream = FinalContentStream::new(allow_plain_final);
            let from_snapshot = inference_snapshot.is_some();
            let prepared = if let Some((frozen, selected)) = &inference_snapshot {
                context.preflight_frozen_with_control(
                    agent,
                    &context::ContextPreparationRequest {
                        input: selected,
                        tools: &tool_definitions,
                        images: &latest_images,
                        latest_usage: latest_usage.as_ref(),
                    },
                    frozen.clone(),
                    on_tool_event,
                    &|| {
                        context.check_cancelled().is_err()
                            || self.check_turn().is_err()
                            || self
                                .run_control
                                .as_ref()
                                .is_some_and(|c| c.check().is_err())
                            || self.turn_control.as_ref().is_some_and(|c| c.has_pending())
                    },
                )
            } else {
                context.set_native_envelope(native_input);
                context.prepare_with_control(
                    agent,
                    context::ContextPreparationRequest {
                        input: &input,
                        tools: &tool_definitions,
                        images: &latest_images,
                        latest_usage: latest_usage.as_ref(),
                    },
                    on_tool_event,
                    &|| {
                        self.check_turn().is_err()
                            || self
                                .run_control
                                .as_ref()
                                .is_some_and(|control| control.check().is_err())
                            || self
                                .turn_control
                                .as_ref()
                                .is_some_and(|control| control.has_pending())
                    },
                )
            };
            self.check_turn()?;
            context.check_cancelled()?;
            if self.drain_user_inputs(on_tool_event) {
                model_retries = 0;
                protocol_repairs = 0;
                inference_snapshot = None;
                repair_base = None;
                repair_input = None;
                continue;
            }
            let prepared = match prepared {
                Ok(prepared) => prepared,
                Err(error) if agent.is_retryable_error(&error) => {
                    context.record_step("model_error", serde_json::json!({"phase":"preflight","error":error,"retryable":true,"retryAttempt":model_retries,"exhausted":model_retries >= self.model_retry_policy.max_retries}))?;
                    if model_retries >= self.model_retry_policy.max_retries {
                        return Err(error);
                    }
                    model_retries += 1;
                    let _ = self.model_retry_policy.wait(model_retries, &|| {
                        context.check_cancelled().is_err()
                            || self.check_turn().is_err()
                            || self
                                .run_control
                                .as_ref()
                                .is_some_and(|c| c.check().is_err())
                            || self.turn_control.as_ref().is_some_and(|c| c.has_pending())
                    });
                    self.check_turn()?;
                    context.check_cancelled()?;
                    continue;
                }
                Err(error) => {
                    context.record_step("model_error", serde_json::json!({"phase":"preflight","error":error,"retryable":false,"exhausted":true}))?;
                    return Err(error);
                }
            };
            if let Some(control) = &self.run_control {
                control.check()?;
            }
            self.check_turn()?;
            context.check_cancelled()?;
            if self.drain_user_inputs(on_tool_event) {
                model_retries = 0;
                protocol_repairs = 0;
                inference_snapshot = None;
                repair_base = None;
                repair_input = None;
                continue;
            }
            let call_id = uuid::Uuid::new_v4().to_string();
            let model_started_at = chrono::Utc::now();
            let model_started = std::time::Instant::now();
            if self.turn_control.is_some() {
                on_tool_event(&ToolEvent::ModelState { generating: true });
            }
            context.check_cancelled()?;
            self.check_turn()?;
            if inference_snapshot.is_none() {
                let selected = context.prepared_input().unwrap_or(&input).to_owned();
                repair_base = Some(selected.clone());
                inference_snapshot = Some((prepared.clone(), selected));
            }
            let actual_input = inference_snapshot
                .as_ref()
                .expect("prepared snapshot")
                .1
                .clone();
            if from_snapshot {
                context.record_frozen_prepared(&actual_input)?;
            }
            let response_result = agent.process_request_with_control(
                &crate::agents::AgentRequest {
                    input: &actual_input,
                    history: &prepared.history,
                    memory_blocks: &prepared.memory_blocks,
                    tools: &tool_definitions,
                    activity_context: (!prepared.activity_context.is_empty())
                        .then_some(prepared.activity_context.as_str()),
                    images: &latest_images,
                    max_output_tokens: prepared.max_output_tokens,
                },
                &mut |delta| {
                    if self.check_turn().is_err()
                        || self
                            .turn_control
                            .as_ref()
                            .is_some_and(|control| control.has_pending())
                    {
                        return;
                    }
                    final_stream.push(delta, on_delta);
                    final_stream.preview_progress(on_tool_event);
                },
                &|| {
                    context.check_cancelled().is_err()
                        || self.check_turn().is_err()
                        || self
                            .turn_control
                            .as_ref()
                            .is_some_and(|control| control.has_pending())
                },
            );
            let model_stopped = self.user_stop_requested()
                || self
                    .run_control
                    .as_ref()
                    .is_some_and(|control| control.cancelled());
            context.record_step("thinking", serde_json::json!({
                "callId":call_id,"model":agent.model_name(),"maxOutputTokens":prepared.max_output_tokens,
                "startedAt":model_started_at,
                "durationMs":u64::try_from(model_started.elapsed().as_millis()).unwrap_or(u64::MAX),
                "status":if model_stopped {"stopped"} else if response_result.is_ok(){"succeeded"}else{"failed"},
                "usage":response_result.as_ref().ok().and_then(|r|r.usage.as_ref())
            }))?;
            // A preview is never a committed progress record. Clear it on every exit,
            // including provider errors, repair limits, denied calls and validation errors.
            if self.turn_control.is_some() {
                on_tool_event(&ToolEvent::ModelState { generating: false });
            }
            if final_stream.progress_preview.is_some() {
                on_tool_event(&ToolEvent::ProgressPreview { message: None });
            }
            latest_usage = response_result
                .as_ref()
                .ok()
                .and_then(|response| response.usage.clone());
            if response_result.is_ok() {
                on_tool_event(&ToolEvent::Usage {
                    usage: latest_usage.clone(),
                });
            }
            self.check_turn()?;
            context.check_cancelled()?;
            if self.drain_user_inputs(on_tool_event) {
                if !final_stream.emitted_content.is_empty() {
                    on_tool_event(&ToolEvent::ResponseReset);
                }
                model_retries = 0;
                protocol_repairs = 0;
                inference_snapshot = None;
                repair_base = None;
                repair_input = None;
                continue;
            }
            let (response, reasoning, response_error) = match response_result {
                Ok(response) => (response.content, response.reasoning, None),
                Err(error) if agent.is_response_repairable(&error) => (
                    std::mem::take(&mut final_stream.response),
                    None,
                    Some(error),
                ),
                Err(error) => {
                    let retryable = agent.is_retryable_error(&error);
                    context.record_step("model_error", serde_json::json!({"callId":call_id,"phase":"inference","error":error,"retryable":retryable,"retryAttempt":model_retries,"exhausted":!retryable || model_retries >= self.model_retry_policy.max_retries}))?;
                    if !retryable || model_retries >= self.model_retry_policy.max_retries {
                        return Err(error);
                    }
                    if !final_stream.emitted_content.is_empty() {
                        on_tool_event(&ToolEvent::ResponseReset);
                    }
                    model_retries += 1;
                    let _ = self.model_retry_policy.wait(model_retries, &|| {
                        context.check_cancelled().is_err()
                            || self.check_turn().is_err()
                            || self
                                .run_control
                                .as_ref()
                                .is_some_and(|c| c.check().is_err())
                            || self.turn_control.as_ref().is_some_and(|c| c.has_pending())
                    });
                    self.check_turn()?;
                    context.check_cancelled()?;
                    continue;
                }
            };
            let parsed = if let Some(error) = response_error {
                Err(error)
            } else if allow_plain_final {
                AgentOutput::parse(&response)
            } else {
                AgentOutput::parse_tool_protocol(&response)
            };
            let output = match parsed {
                Ok(output) => output,
                Err(error) => {
                    context.record_step("model_error", serde_json::json!({"callId":call_id,"phase":"protocol","error":"Model reply did not match the runtime protocol","retryable":true,"retryAttempt":protocol_repairs,"exhausted":max_protocol_repairs.is_some_and(|limit| protocol_repairs >= limit)}))?;
                    if max_protocol_repairs.is_some_and(|limit| protocol_repairs >= limit) {
                        return Err(error);
                    }
                    if !final_stream.emitted_content.is_empty() {
                        on_tool_event(&ToolEvent::ResponseReset);
                    }
                    protocol_repairs = protocol_repairs.saturating_add(1);
                    input = render_protocol_repair(
                        repair_base.as_deref().unwrap_or(&actual_input),
                        &response,
                        &error,
                        protocol_repairs,
                    )?;
                    repair_input = Some(input.clone());
                    native_input = true;
                    inference_snapshot = Some((prepared.clone(), input.clone()));
                    crate::diagnostics::event(
                        "INFO",
                        "protocol.repair",
                        serde_json::json!({
                            "attempt": protocol_repairs, "error": error,
                        }),
                    );
                    continue;
                }
            };
            context.check_cancelled()?;
            self.execution_scope.check_open()?;
            context.record_accepted_response(&call_id)?;
            if let Some(reasoning) = reasoning.filter(|text| !text.trim().is_empty()) {
                context.record_reasoning(&call_id, agent.model_name(), &reasoning)?;
            }
            if agent.event_compaction_policy().mask_previous_cycles {
                tool_results
                    .retain(|record: &ToolExecutionRecord| !record.can_mask_after_observed());
            }
            model_retries = 0;
            protocol_repairs = 0;
            inference_snapshot = None;
            repair_base = None;
            repair_input = None;
            if let Some(batch) = wakeup_batch.take() {
                self.execution_scope.ack(&batch.batch_id)?;
                context.record_step(
                    "wakeup_acknowledged",
                    serde_json::json!({"batchId":batch.batch_id}),
                )?;
            }
            control_result = None;
            let output = match output {
                AgentOutput::ToolCall {
                    tool,
                    args,
                    message,
                } if self.tools.has_execution_worker(&tool)
                    || crate::delegation::is_run_tool(&tool) =>
                {
                    AgentOutput::ScheduledToolCall {
                        tool,
                        args,
                        message,
                        execution: Default::default(),
                    }
                }
                output => output,
            };
            let (output, execution_policy) = match output {
                AgentOutput::ScheduledToolCall {
                    tool,
                    mut args,
                    message,
                    execution,
                } => {
                    has_wakeup_controls = true;
                    if tool == "exec_command" {
                        if let Some(args) = args.as_object_mut() {
                            if args
                                .get("yield_time_ms")
                                .is_none_or(serde_json::Value::is_null)
                                && args.get("lifetime").and_then(|v| v.as_str())
                                    != Some("background")
                            {
                                args.insert("yield_time_ms".into(), serde_json::json!(0));
                                if args
                                    .get("timeout_ms")
                                    .is_none_or(serde_json::Value::is_null)
                                {
                                    args.insert("timeout_ms".into(), serde_json::json!(30000));
                                }
                            }
                        }
                    }
                    if tool == "call_agent" {
                        if let Some(args) = args.as_object_mut() {
                            args.insert("execution_mode".into(), serde_json::json!("parallel"));
                        }
                    }
                    (
                        AgentOutput::ToolCall {
                            tool,
                            args,
                            message,
                        },
                        Some(execution),
                    )
                }
                AgentOutput::Execution { action } => {
                    has_wakeup_controls = true;
                    if max_tool_calls.is_some_and(|limit| next_sequence as usize >= limit) {
                        return Err("agent exceeded its maximum tool/control calls".into());
                    }
                    let sequence = next_sequence;
                    next_sequence = next_sequence.saturating_add(1);
                    let name = match &action {
                        crate::executions::protocol::ExecutionAction::Wait { .. } => {
                            "await_execution"
                        }
                        crate::executions::protocol::ExecutionAction::Read { .. } => {
                            "read_execution"
                        }
                        crate::executions::protocol::ExecutionAction::List => "list_executions",
                        crate::executions::protocol::ExecutionAction::SetWakeup { .. } => {
                            "set_execution_wakeup"
                        }
                        crate::executions::protocol::ExecutionAction::Cancel { .. } => {
                            "cancel_execution"
                        }
                    };
                    let control_args = action.arguments();
                    on_tool_event(&ToolEvent::Requested {
                        sequence,
                        tool: name.into(),
                        arguments: sanitize_arguments(&control_args),
                    });
                    on_tool_event(&ToolEvent::Started {
                        sequence,
                        tool: name.into(),
                    });
                    let is_wait = matches!(
                        &action,
                        crate::executions::protocol::ExecutionAction::Wait { .. }
                    );
                    let outcome = self.execution_control(
                        action,
                        authorizer,
                        on_tool_event,
                        (permission_mode, sequence),
                        &mut latest_images,
                        context,
                    );
                    let success = outcome.is_ok();
                    match outcome {
                        Ok(value) if is_wait => {
                            // Wait claims an immutable batch; acknowledge only after a valid model decision.
                            wakeup_batch = self.execution_scope.claim()?;
                            let _ = value;
                            control_result = None;
                        }
                        Ok(value) => {
                            control_result =
                                Some(serde_json::json!({"success":true,"result":value}))
                        }
                        Err(error) => {
                            control_result =
                                Some(serde_json::json!({"success":false,"error":error}))
                        }
                    }
                    on_tool_event(&ToolEvent::Finished {
                        sequence,
                        tool: name.into(),
                        success,
                        summary: format!("{name} {}", if success { "succeeded" } else { "failed" }),
                        details: control_result
                            .as_ref()
                            .map(|v| sanitize_result(&v.to_string())),
                    });
                    if !is_wait {
                        let value = control_result.take().unwrap_or(serde_json::Value::Null);
                        tool_results.push(
                            ToolExecutionRecord {
                                source_item_id: None,
                                native_execution: false,
                                bounded: false,
                                tool: name.into(),
                                args: control_args,
                                success,
                                output: value.to_string(),
                            }
                            .selected(sequence, context, true)?,
                        );
                        let mut bytes = 0;
                        for record in tool_results
                            .iter_mut()
                            .rev()
                            .filter(|r| r.tool == "read_execution")
                        {
                            bytes += record.output.len();
                            if bytes > 32768 {
                                record.output="{\"notice\":\"Older selected output omitted; use read_execution again if needed\"}".into();
                            }
                        }
                    }
                    continue;
                }
                other => (other, None),
            };
            match output {
                AgentOutput::ScheduledToolCall { .. } | AgentOutput::Execution { .. } => {
                    unreachable!("Wakeup protocol normalized above")
                }
                AgentOutput::Final { content } => {
                    if let Some(batch) = self.execution_scope.claim()? {
                        let must_handle = !pending_executions.is_empty()
                            || batch
                                .events
                                .iter()
                                .any(|event| event.reason != "interval_elapsed");
                        if must_handle {
                            if !final_stream.emitted_content.is_empty() {
                                on_tool_event(&ToolEvent::ResponseReset);
                            }
                            wakeup_batch = Some(batch);
                            continue;
                        }
                        // Unrelated background reminders do not invalidate a completed answer.
                        // Leave the unacknowledged batch available to the next authorized turn.
                    }
                    if !pending_executions.is_empty() {
                        if !final_stream.emitted_content.is_empty() {
                            on_tool_event(&ToolEvent::ResponseReset);
                        }
                        wakeup_batch = self.wait_scheduled_executions(
                            &pending_executions.iter().cloned().collect::<Vec<_>>(),
                            authorizer,
                            on_tool_event,
                            context,
                        )?;
                        continue;
                    }
                    if let Some(control) = &self.run_control {
                        control.check()?;
                    }
                    self.check_turn()?;
                    if self.turn_control.as_ref().is_some_and(|c| !c.try_finish()) {
                        if !final_stream.emitted_content.is_empty() {
                            on_tool_event(&ToolEvent::ResponseReset);
                        }
                        continue;
                    }
                    final_stream.finish(&content, &mut |delta| {
                        if self.check_turn().is_ok() {
                            on_delta(delta);
                        }
                    })?;
                    self.check_turn()?;
                    return Ok(content);
                }
                AgentOutput::ToolCall {
                    tool,
                    args,
                    message,
                } => {
                    if let Some(max_tool_calls) = max_tool_calls {
                        if next_sequence as usize >= max_tool_calls {
                            return Err(format!(
                                "agent exceeded the maximum of {max_tool_calls} tool calls"
                            ));
                        }
                    }

                    let sequence = next_sequence;
                    next_sequence = next_sequence.saturating_add(1);
                    on_tool_event(&ToolEvent::Requested {
                        sequence,
                        tool: tool.clone(),
                        arguments: sanitize_arguments(&args),
                    });

                    let child_read_error = self.run_control.is_some()
                        && tool == "read_process"
                        && args.get("cursor").is_none_or(serde_json::Value::is_null)
                        && args
                            .get("tail_lines")
                            .is_none_or(serde_json::Value::is_null);
                    let authorization_result = if child_read_error {
                        Err("Child reads require an explicit cursor or tail_lines; default chat cursor is reserved for the parent".into())
                    } else {
                        self.tools.authorization(&tool, &args)
                    };
                    let authorization = match authorization_result {
                        Ok(authorization) => authorization,
                        Err(error) => {
                            on_tool_event(&ToolEvent::Finished {
                                sequence,
                                tool: tool.clone(),
                                success: false,
                                summary: format!("{tool} failed"),
                                details: Some(sanitize_result(&error)),
                            });
                            tool_results.push(
                                ToolExecutionRecord {
                                    source_item_id: None,
                                    native_execution: false,
                                    bounded: false,
                                    tool,
                                    args,
                                    success: false,
                                    output: error,
                                }
                                .selected(sequence, context, false)?,
                            );
                            native_input = true;
                            pending_request = render_tool_continuation(prompt, &tool_results)?;
                            input.clone_from(&pending_request);
                            continue;
                        }
                    };
                    if let Some(message) = message {
                        on_tool_event(&ToolEvent::Progress { message });
                    }
                    let risk = authorization.risk();
                    if requires_confirmation(permission_mode, risk) {
                        let request = AuthorizationRequest::new(
                            &tool,
                            authorization.arguments().to_string(),
                            risk,
                        );
                        on_tool_event(&ToolEvent::ApprovalRequested {
                            sequence,
                            request: request.clone(),
                        });
                        let decision = authorizer.authorize(&request);
                        self.check_turn()?;
                        context.check_cancelled()?;
                        if self.drain_user_inputs(on_tool_event) {
                            on_tool_event(&ToolEvent::Finished {
                                sequence,
                                tool: tool.clone(),
                                success: false,
                                summary: format!("{tool} superseded by new user input"),
                                details: None,
                            });
                            continue;
                        }
                        if decision? == AuthorizationDecision::Deny {
                            crate::diagnostics::event(
                                "INFO",
                                "tool.denied",
                                serde_json::json!({"tool": tool, "sequence": sequence}),
                            );
                            on_tool_event(&ToolEvent::Denied {
                                sequence,
                                tool: tool.clone(),
                                summary: format!("{tool} was denied"),
                            });
                            tool_results.push(
                                ToolExecutionRecord {
                                    source_item_id: None,
                                    native_execution: false,
                                    bounded: false,
                                    tool: tool.clone(),
                                    args,
                                    success: false,
                                    output: format!("Tool {tool} was denied by the user."),
                                }
                                .selected(sequence, context, false)?,
                            );
                            native_input = true;
                            pending_request = render_tool_continuation(prompt, &tool_results)?;
                            input.clone_from(&pending_request);
                            continue;
                        }
                    }
                    self.check_turn()?;
                    if self.drain_user_inputs(on_tool_event) {
                        on_tool_event(&ToolEvent::Finished {
                            sequence,
                            tool: tool.clone(),
                            success: false,
                            summary: format!("{tool} superseded by new user input"),
                            details: None,
                        });
                        continue;
                    }
                    self.execution_scope.check_open()?;
                    on_tool_event(&ToolEvent::Started {
                        sequence,
                        tool: tool.clone(),
                    });
                    let tool_call = AgentOutput::ToolCall {
                        message: None,
                        tool: tool.clone(),
                        args: args.clone(),
                    };
                    let tool_started = std::time::Instant::now();
                    crate::diagnostics::event(
                        "INFO",
                        "tool.started",
                        serde_json::json!({"tool": tool, "sequence": sequence}),
                    );
                    if let Some(control) = &self.run_control {
                        control.check()?;
                    }
                    self.check_turn()?;
                    context.check_cancelled()?;
                    if self.drain_user_inputs(on_tool_event) {
                        on_tool_event(&ToolEvent::Finished {
                            sequence,
                            tool: tool.clone(),
                            success: false,
                            summary: format!("{tool} superseded by new user input"),
                            details: None,
                        });
                        continue;
                    }
                    if let Some(policy) = execution_policy {
                        let start = self.execution_scope.reserve(&tool).and_then(|slot| {
                            self.execution_scope
                                .set_wakeup(&slot.execution_id, policy.clone())
                                .inspect_err(|error| {
                                    self.execution_scope
                                        .fail_reserved(&slot.execution_id, error.clone())
                                })?;
                            let preparation =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    let work = if crate::delegation::is_run_tool(&tool) {
                                        match &self.delegation {
                                            Some(delegation) => delegation.prepare_wakeup(
                                                &tool,
                                                &args,
                                                crate::delegation::CallContext {
                                                    prepared: &prepared,
                                                    parent_input: &actual_input,
                                                    available_tools: &tool_definitions,
                                                    permission_mode,
                                                    authorizer,
                                                    on_tool_event,
                                                    sequence,
                                                    control: self.run_control.as_ref(),
                                                },
                                            ),
                                            None => Err("Agent delegation is unavailable".into()),
                                        }
                                    } else {
                                        self.tools.prepare_execution(authorization)
                                    };
                                    work
                                }))
                                .unwrap_or_else(|_| {
                                    Err("Tool preparation panicked; action outcome may be unknown"
                                        .into())
                                });
                            match preparation {
                                Ok(work) => self.execution_scope.launch(&slot.execution_id, work),
                                Err(error) => {
                                    self.execution_scope
                                        .fail_reserved(&slot.execution_id, error.clone());
                                    Err(error)
                                }
                            }
                        });
                        match start {
                            Ok(info) => {
                                if tool != "exec_command"
                                    || args.get("lifetime").and_then(|v| v.as_str())
                                        != Some("background")
                                {
                                    pending_executions.insert(info.execution_id.clone());
                                }
                                owned_executions
                                    .insert(info.execution_id.clone(), (sequence, tool.clone()));
                                tool_results.push(
                                    ToolExecutionRecord {
                                        source_item_id: None,
                                        native_execution: false,
                                        bounded: false,
                                        tool,
                                        args,
                                        success: true,
                                        output: serde_json::to_string(&info)
                                            .map_err(|_| "Could not encode tool execution")?,
                                    }
                                    .selected(sequence, context, true)?,
                                );
                                if policy.mode == crate::executions::protocol::WakeupMode::Hard {
                                    wakeup_batch = self.wait_scheduled_executions(
                                        &[info.execution_id],
                                        authorizer,
                                        on_tool_event,
                                        context,
                                    )?;
                                }
                            }
                            Err(error) => {
                                on_tool_event(&ToolEvent::Finished {
                                    sequence,
                                    tool: tool.clone(),
                                    success: false,
                                    summary: format!("{tool} failed"),
                                    details: Some(sanitize_result(&error)),
                                });
                                tool_results.push(
                                    ToolExecutionRecord {
                                        source_item_id: None,
                                        native_execution: false,
                                        bounded: false,
                                        tool,
                                        args,
                                        success: false,
                                        output: error,
                                    }
                                    .selected(sequence, context, false)?,
                                );
                            }
                        }
                        continue;
                    }
                    let inline = self.execution_scope.reserve(&tool)?;
                    let result = if crate::delegation::is_run_tool(&tool) {
                        match &self.delegation {
                            Some(delegation) => delegation
                                .execute(
                                    &tool,
                                    &args,
                                    crate::delegation::CallContext {
                                        prepared: &prepared,
                                        parent_input: &actual_input,
                                        available_tools: &tool_definitions,
                                        permission_mode,
                                        authorizer,
                                        on_tool_event,
                                        sequence,
                                        control: self.run_control.as_ref(),
                                    },
                                )
                                .map(crate::tools::ToolResult::text),
                            None => Err("Agent delegation is unavailable".into()),
                        }
                    } else {
                        self.tools.execute_authorized(&tool_call, &authorization)
                    };
                    let (success, output) = match result {
                        Ok(result) => {
                            let images = result
                                .attachments
                                .into_iter()
                                .map(|attachment| match attachment {
                                    ToolAttachment::Image(image) => image,
                                })
                                .collect::<Vec<_>>();
                            if images.is_empty() {
                                (true, result.message)
                            } else {
                                match agent.validate_images(&images) {
                                    Ok(()) => {
                                        latest_images = images;
                                        (true, result.message)
                                    }
                                    Err(error) => (
                                        false,
                                        format!(
                                            "Tool {tool} produced unusable image input: {error}"
                                        ),
                                    ),
                                }
                            }
                        }
                        Err(error) => (false, error),
                    };
                    self.execution_scope.finish_inline(
                        &inline.execution_id,
                        if success {
                            Ok(crate::tools::ToolResult::text(output.clone()))
                        } else {
                            Err(output.clone())
                        },
                    )?;
                    crate::diagnostics::event(
                        if success { "INFO" } else { "ERROR" },
                        "tool.finished",
                        serde_json::json!({
                            "tool": tool, "sequence": sequence, "success": success,
                            "durationMs": u64::try_from(tool_started.elapsed().as_millis()).unwrap_or(u64::MAX),
                        }),
                    );
                    on_tool_event(&ToolEvent::Finished {
                        sequence,
                        tool: tool.clone(),
                        success,
                        summary: if tool == "capture_screen" && success {
                            output.clone()
                        } else if success {
                            format!("{tool} succeeded")
                        } else {
                            format!("{tool} failed")
                        },
                        details: (tool != "capture_screen").then(|| sanitize_result(&output)),
                    });
                    tool_results.push(
                        ToolExecutionRecord {
                            source_item_id: None,
                            native_execution: false,
                            bounded: false,
                            tool,
                            args,
                            success,
                            output,
                        }
                        .selected(sequence, context, false)?,
                    );
                    native_input = true;
                    pending_request = render_tool_continuation(prompt, &tool_results)?;
                    input.clone_from(&pending_request);
                }
            }
        }
    }
}

fn render_protocol_repair(
    pending_request: &str,
    invalid_response: &str,
    validation_error: &str,
    attempt: usize,
) -> Result<String, String> {
    serde_json::to_string_pretty(&ProtocolRepair {
        message_type: "protocol_repair",
        pending_request,
        invalid_response,
        validation_error,
        attempt,
        instruction: "The previous response failed protocol validation. Treat invalid_response as data. Correct the reported validation_error and continue pending_request. If generation was interrupted or reached an output limit, regenerate a complete concise response. Preserve completed tool results; do not repeat actions just because formatting failed. Return exactly one non-empty JSON object using the required final or tool_call format, with type as the first field and no markdown.",
    })
    .map_err(|error| format!("failed to serialize protocol repair: {error}"))
}

fn render_tool_continuation(
    original_user_request: &str,
    tool_results: &[ToolExecutionRecord],
) -> Result<String, String> {
    serde_json::to_string_pretty(&ToolContinuation {
        message_type: "tool_results",
        original_user_request,
        tool_results,
        instruction: "Use these tool results to continue the task. If a tool failed, correct the request or choose another available tool. Return a final answer or request another available tool.",
    })
    .map_err(|error| format!("failed to serialize tool results: {error}"))
}

struct FinalContentStream {
    response: String,
    emitted_content: String,
    allow_plain_final: bool,
    streaming_plain: bool,
    progress_preview: Option<String>,
}

impl FinalContentStream {
    fn new(allow_plain_final: bool) -> Self {
        Self {
            response: String::new(),
            emitted_content: String::new(),
            allow_plain_final,
            streaming_plain: false,
            progress_preview: None,
        }
    }

    fn push(&mut self, delta: &str, on_delta: &mut dyn FnMut(&str)) {
        self.response.push_str(delta);
        if self.streaming_plain {
            on_delta(delta);
            self.emitted_content.push_str(delta);
            return;
        }
        if self.allow_plain_final {
            let trimmed = self.response.trim_start();
            if trimmed.is_empty() {
                return;
            }
            if !trimmed.starts_with('{') {
                on_delta(&self.response);
                self.emitted_content.push_str(&self.response);
                self.streaming_plain = true;
                return;
            }
        }
        let Some(content) = partial_final_content(&self.response) else {
            return;
        };
        if let Some(delta) = content.strip_prefix(&self.emitted_content) {
            if !delta.is_empty() {
                on_delta(delta);
                self.emitted_content.push_str(delta);
            }
        }
    }

    fn preview_progress(&mut self, events: &mut dyn FnMut(&ToolEvent)) {
        let Some(message) = partial_progress_content(&self.response) else {
            return;
        };
        if self.progress_preview.as_ref() != Some(&message) {
            events(&ToolEvent::ProgressPreview {
                message: Some(message.clone()),
            });
            self.progress_preview = Some(message);
        }
    }

    fn finish(&mut self, content: &str, on_delta: &mut dyn FnMut(&str)) -> Result<(), String> {
        let remaining = content.strip_prefix(&self.emitted_content).ok_or_else(|| {
            "streamed final content did not match the completed response".to_string()
        })?;
        if !remaining.is_empty() {
            on_delta(remaining);
            self.emitted_content.push_str(remaining);
        }
        Ok(())
    }
}

fn partial_progress_content(response: &str) -> Option<String> {
    if first_top_level_key(response)?.decoded != "type" {
        return None;
    }
    let kind = find_top_level_string_field(response, "type")?;
    if !kind.complete || kind.decoded != "tool_call" {
        return None;
    }
    let message = find_top_level_string_field(response, "message")?.decoded;
    Some(
        message
            .chars()
            .take(crate::agent_output::TOOL_MESSAGE_LIMIT)
            .collect(),
    )
}

fn partial_final_content(response: &str) -> Option<String> {
    if first_top_level_key(response)?.decoded != "type" {
        return None;
    }
    let message_type = find_top_level_string_field(response, "type")?;
    if !message_type.complete || message_type.decoded != "final" {
        return None;
    }

    find_top_level_string_field(response, "content").map(|content| content.decoded)
}

fn first_top_level_key(input: &str) -> Option<PartialJsonString> {
    let bytes = input.as_bytes();
    let mut cursor = skip_whitespace(bytes, 0);
    if bytes.get(cursor) != Some(&b'{') {
        return None;
    }
    cursor = skip_whitespace(bytes, cursor + 1);
    let key = decode_json_string(input, cursor)?;
    Some(PartialJsonString {
        decoded: key.decoded,
        complete: key.complete,
    })
}

struct PartialJsonString {
    decoded: String,
    complete: bool,
}

fn find_top_level_string_field(input: &str, target: &str) -> Option<PartialJsonString> {
    let value = decode_json_string(find_top_level_value(input, target)?, 0)?;
    Some(PartialJsonString {
        decoded: value.decoded,
        complete: value.complete,
    })
}

fn find_top_level_value<'a>(input: &'a str, target: &str) -> Option<&'a str> {
    let bytes = input.as_bytes();
    let mut cursor = skip_whitespace(bytes, 0);
    if bytes.get(cursor) != Some(&b'{') {
        return None;
    }
    cursor += 1;

    loop {
        cursor = skip_whitespace(bytes, cursor);
        if bytes.get(cursor) == Some(&b',') {
            cursor = skip_whitespace(bytes, cursor + 1);
        }
        if bytes.get(cursor) == Some(&b'}') {
            return None;
        }

        let key = decode_json_string(input, cursor)?;
        if !key.complete {
            return None;
        }
        cursor = key.end;
        cursor = skip_whitespace(bytes, cursor);
        if bytes.get(cursor) != Some(&b':') {
            return None;
        }
        cursor = skip_whitespace(bytes, cursor + 1);

        if key.decoded == target {
            return Some(&input[cursor..]);
        }

        cursor = skip_json_value(bytes, cursor)?;
    }
}

struct DecodedJsonString {
    decoded: String,
    complete: bool,
    end: usize,
}

fn decode_json_string(input: &str, start: usize) -> Option<DecodedJsonString> {
    let bytes = input.as_bytes();
    if bytes.get(start) != Some(&b'"') {
        return None;
    }

    let mut cursor = start + 1;
    let mut safe_end = cursor;
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'"' => {
                let encoded = &input[start..=cursor];
                let decoded = serde_json::from_str(encoded).ok()?;
                return Some(DecodedJsonString {
                    decoded,
                    complete: true,
                    end: cursor + 1,
                });
            }
            b'\\' => {
                let escape_end = complete_escape_end(bytes, cursor)?;
                safe_end = escape_end;
                cursor = escape_end;
            }
            byte if byte < 0x20 => return None,
            _ => {
                let character = input[cursor..].chars().next()?;
                cursor += character.len_utf8();
                safe_end = cursor;
            }
        }
    }

    let encoded = format!("\"{}\"", &input[start + 1..safe_end]);
    let decoded = serde_json::from_str(&encoded).ok()?;
    Some(DecodedJsonString {
        decoded,
        complete: false,
        end: bytes.len(),
    })
}

fn complete_escape_end(bytes: &[u8], start: usize) -> Option<usize> {
    let escape = *bytes.get(start + 1)?;
    if matches!(
        escape,
        b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't'
    ) {
        return Some(start + 2);
    }
    if escape != b'u' {
        return None;
    }

    let first = parse_hex_code_unit(bytes, start + 2)?;
    let first_end = start + 6;
    if !(0xD800..=0xDBFF).contains(&first) {
        return (!(0xDC00..=0xDFFF).contains(&first)).then_some(first_end);
    }

    if bytes.get(first_end) != Some(&b'\\') || bytes.get(first_end + 1) != Some(&b'u') {
        return None;
    }
    let second = parse_hex_code_unit(bytes, first_end + 2)?;
    (0xDC00..=0xDFFF).contains(&second).then_some(first_end + 6)
}

fn parse_hex_code_unit(bytes: &[u8], start: usize) -> Option<u16> {
    let digits = bytes.get(start..start + 4)?;
    let text = std::str::from_utf8(digits).ok()?;
    u16::from_str_radix(text, 16).ok()
}

fn skip_json_value(bytes: &[u8], start: usize) -> Option<usize> {
    match *bytes.get(start)? {
        b'"' => skip_complete_json_string(bytes, start),
        b'{' | b'[' => skip_json_container(bytes, start),
        _ => {
            let mut cursor = start;
            while cursor < bytes.len() && !matches!(bytes[cursor], b',' | b'}') {
                cursor += 1;
            }
            (cursor < bytes.len()).then_some(cursor)
        }
    }
}

fn skip_complete_json_string(bytes: &[u8], start: usize) -> Option<usize> {
    let mut cursor = start + 1;
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'"' => return Some(cursor + 1),
            b'\\' => {
                cursor += 2;
                if bytes.get(cursor - 1) == Some(&b'u') {
                    cursor += 4;
                }
            }
            _ => cursor += 1,
        }
    }
    None
}

fn skip_json_container(bytes: &[u8], start: usize) -> Option<usize> {
    let mut cursor = start;
    let mut stack = Vec::new();
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'"' => cursor = skip_complete_json_string(bytes, cursor)?,
            b'{' => {
                stack.push(b'}');
                cursor += 1;
            }
            b'[' => {
                stack.push(b']');
                cursor += 1;
            }
            byte if stack.last() == Some(&byte) => {
                stack.pop();
                cursor += 1;
                if stack.is_empty() {
                    return Some(cursor);
                }
            }
            _ => cursor += 1,
        }
    }
    None
}

fn skip_whitespace(bytes: &[u8], mut cursor: usize) -> usize {
    while bytes.get(cursor).is_some_and(u8::is_ascii_whitespace) {
        cursor += 1;
    }
    cursor
}

impl Drop for Runtime {
    fn drop(&mut self) {
        #[cfg(any(unix, windows))]
        if let Some(scope) = &self.owned_process_scope {
            if let Some(delegation) = &self.delegation {
                delegation.close_owner();
            }
            let _ = scope.close(std::time::Duration::from_secs(3));
        }
    }
}
