use std::{path::Path, time::Instant};

use crate::permissions::{
    MissingAuthorizer, PermissionMode, RuntimeStatus, ToolAuthorizer, ToolEvent,
};
use crate::{Runtime, RuntimeAskCallbacks};

use super::{
    sanitize_title, ActivityCollector, ActivityRecord, ConversationId, ConversationMetadata,
    ConversationStore,
};

#[derive(Debug)]
pub struct ConversationAskResult {
    /// Work began and is saved, but the request did not finish successfully.
    pub failure: Option<String>,
    pub answer: String,
    pub additional_inputs: Vec<crate::turns::TurnInput>,
    pub interrupted: bool,
    pub metadata: ConversationMetadata,
    pub activities: Vec<ActivityRecord>,
    pub activity_duration_ms: u64,
    pub usage: Option<crate::models::ModelUsage>,
    pub memory: Option<super::MemoryCheckpoint>,
    pub created: bool,
    pub persistence_warning: Option<String>,
}

impl ConversationAskResult {
    fn warn_after_commit(&mut self, error: &str) {
        if self.persistence_warning.is_none() {
            self.persistence_warning=Some(format!("Conversation saved; some session details could not be written: {error}. Do not resend this turn automatically."));
        }
        crate::diagnostics::event(
            "ERROR",
            "session.persistence_incomplete",
            serde_json::json!({"conversationId":self.metadata.id,"error":error}),
        );
    }
}

pub struct AskCallbacks<'a> {
    pub authorizer: &'a dyn ToolAuthorizer,
    pub on_delta: &'a mut dyn FnMut(&str) -> Result<(), String>,
    pub on_tool_event: &'a mut dyn FnMut(&ToolEvent),
}

pub struct ConversationService<'a> {
    runtime: &'a Runtime,
    store: &'a ConversationStore,
    history_limit: usize,
    cancelled: Option<&'a std::sync::atomic::AtomicBool>,
    session_key: Option<&'a str>,
}

impl<'a> ConversationService<'a> {
    pub fn new(runtime: &'a Runtime, store: &'a ConversationStore, history_limit: usize) -> Self {
        Self {
            runtime,
            store,
            history_limit,
            cancelled: None,
            session_key: None,
        }
    }

    pub fn with_session_key(mut self, key: &'a str) -> Self {
        self.session_key = Some(key);
        self
    }
    pub fn with_cancellation(mut self, cancelled: &'a std::sync::atomic::AtomicBool) -> Self {
        self.cancelled = Some(cancelled);
        self
    }
    pub fn compact(
        &self,
        id: &ConversationId,
        progress: &mut dyn FnMut(super::CompactionProgress),
    ) -> Result<super::CompactionResult, String> {
        self.compact_cancellable(id, progress, None)
    }
    pub fn compact_cancellable(
        &self,
        id: &ConversationId,
        progress: &mut dyn FnMut(super::CompactionProgress),
        cancelled: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<super::CompactionResult, String> {
        self.compact_depth_cancellable(
            id,
            crate::sessions::compaction::CompactionDepth::Normal,
            progress,
            cancelled,
        )
    }
    pub fn compact_depth_cancellable(
        &self,
        id: &ConversationId,
        depth: crate::sessions::compaction::CompactionDepth,
        progress: &mut dyn FnMut(super::CompactionProgress),
        cancelled: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<super::CompactionResult, String> {
        let _lease = self.store.acquire_execution(id)?;
        let config = crate::observability::ObservabilityConfig::load()?.session;
        let first = config.at(self.store.load(id)?.metadata.created_at);
        let sessions = crate::sessions::SessionStore::new(self.store.data_root(), config)?;
        let journal = self.store.stage_session(&sessions, Some(id), None, first)?;
        let agent = self.runtime.default_agent()?;
        let tools = self.runtime.tool_definitions();
        let policy = agent.event_compaction_policy();
        let stop = || {
            cancelled
                .into_iter()
                .chain(self.cancelled)
                .any(|f| f.load(std::sync::atomic::Ordering::Relaxed))
        };
        let result = crate::sessions::compaction::operate(
            &mut crate::sessions::compaction::Operation {
                journal: &journal,
                agent,
                request: crate::runtime::context::ContextPreparationRequest {
                    input: "",
                    tools: &tools,
                    images: &[],
                    latest_usage: None,
                },
                turn: None,
                native_envelope: false,
                depth,
                policy: &policy,
                retry: &self.runtime.model_retry_policy,
                interrupted: &stop,
                progress,
            },
            &mut Default::default(),
        )?;
        Ok(super::CompactionResult {
            memory: None,
            message: result.message,
        })
    }

    pub fn ask(
        &self,
        prompt: &str,
        id: Option<&ConversationId>,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<ConversationAskResult, String> {
        self.ask_with_workspace_and_permission(prompt, id, None, PermissionMode::Ask, on_delta)
    }

    pub fn ask_with_workspace(
        &self,
        prompt: &str,
        id: Option<&ConversationId>,
        new_workspace: Option<&Path>,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<ConversationAskResult, String> {
        self.ask_with_workspace_and_permission(
            prompt,
            id,
            new_workspace,
            PermissionMode::Ask,
            on_delta,
        )
    }

    pub fn ask_with_workspace_and_permission(
        &self,
        prompt: &str,
        id: Option<&ConversationId>,
        new_workspace: Option<&Path>,
        permission_mode: PermissionMode,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<ConversationAskResult, String> {
        self.ask_with_workspace_permission_and_fallible_sink(
            prompt,
            id,
            new_workspace,
            permission_mode,
            &mut |delta| {
                on_delta(delta);
                Ok(())
            },
        )
    }

    pub fn ask_with_fallible_sink(
        &self,
        prompt: &str,
        id: Option<&ConversationId>,
        on_delta: &mut dyn FnMut(&str) -> Result<(), String>,
    ) -> Result<ConversationAskResult, String> {
        self.ask_with_workspace_permission_and_fallible_sink(
            prompt,
            id,
            None,
            PermissionMode::Ask,
            on_delta,
        )
    }

    pub fn ask_with_workspace_and_fallible_sink(
        &self,
        prompt: &str,
        id: Option<&ConversationId>,
        new_workspace: Option<&Path>,
        on_delta: &mut dyn FnMut(&str) -> Result<(), String>,
    ) -> Result<ConversationAskResult, String> {
        self.ask_with_workspace_permission_and_fallible_sink(
            prompt,
            id,
            new_workspace,
            PermissionMode::Ask,
            on_delta,
        )
    }

    pub fn ask_with_workspace_permission_and_fallible_sink(
        &self,
        prompt: &str,
        id: Option<&ConversationId>,
        new_workspace: Option<&Path>,
        permission_mode: PermissionMode,
        on_delta: &mut dyn FnMut(&str) -> Result<(), String>,
    ) -> Result<ConversationAskResult, String> {
        let mut on_tool_event = |_: &ToolEvent| {};
        self.ask_with_workspace_permission_authorizer_and_fallible_sink(
            prompt,
            id,
            new_workspace,
            permission_mode,
            AskCallbacks {
                authorizer: &MissingAuthorizer,
                on_delta,
                on_tool_event: &mut on_tool_event,
            },
        )
    }

    pub fn ask_with_permission_authorizer(
        &self,
        prompt: &str,
        id: Option<&ConversationId>,
        permission_mode: PermissionMode,
        authorizer: &dyn ToolAuthorizer,
        on_delta: &mut dyn FnMut(&str),
        on_tool_event: &mut dyn FnMut(&ToolEvent),
    ) -> Result<ConversationAskResult, String> {
        let mut fallible_delta = |delta: &str| {
            on_delta(delta);
            Ok(())
        };
        self.ask_with_workspace_permission_authorizer_and_fallible_sink(
            prompt,
            id,
            None,
            permission_mode,
            AskCallbacks {
                authorizer,
                on_delta: &mut fallible_delta,
                on_tool_event,
            },
        )
    }

    pub fn ask_with_workspace_permission_authorizer_and_fallible_sink(
        &self,
        prompt: &str,
        id: Option<&ConversationId>,
        new_workspace: Option<&Path>,
        requested_permission_mode: PermissionMode,
        callbacks: AskCallbacks<'_>,
    ) -> Result<ConversationAskResult, String> {
        let _lease = id.map(|id| self.store.acquire_execution(id)).transpose()?;
        let config = crate::observability::ObservabilityConfig::load()?;
        let first = id
            .map(|id| {
                self.store
                    .load(id)
                    .map(|c| config.session.at(c.metadata.created_at))
            })
            .transpose()?
            .unwrap_or_else(|| config.session.now());
        let sessions = crate::sessions::SessionStore::new(self.store.data_root(), config.session)?;
        let journal = self
            .store
            .stage_session(&sessions, id, self.session_key, first)?;
        let mut metadata = journal.conversation()?.metadata;
        if let (Some(saved), Some(requested)) = (&metadata.workspace_path, new_workspace) {
            if *saved != super::validate_workspace(requested)? {
                return Err("This session belongs to a different starting folder; reopen the saved session before continuing".into());
            }
        }
        if metadata.workspace_path.is_none() {
            metadata.workspace_path = new_workspace.map(super::validate_workspace).transpose()?;
        }
        if metadata.permission_mode.is_none() {
            metadata.permission_mode = Some(if id.is_some() {
                PermissionMode::Ask
            } else {
                requested_permission_mode
            });
        }
        journal.set_conversation_metadata(metadata)?;
        let turn = journal.start_turn(prompt)?;
        let _trace = crate::sessions::trace::enter(crate::sessions::trace::Trace::root(
            journal.clone(),
            &turn,
        ));
        let mut result = self.ask_recorded(
            prompt,
            id,
            new_workspace,
            requested_permission_mode,
            callbacks,
            &journal,
            &turn,
        );
        // Once activation precedes an action, every failure must retain native
        // ownership. A poisoned journal is still readable at its last publication.
        if journal.is_persistent() {
            if let Err(error) = &result {
                let error = error.clone();
                let projected = journal.conversation()?;
                let events = journal.snapshot_events()?;
                let answer = events
                    .iter()
                    .rev()
                    .find(|event| {
                        event.turn_id == turn
                            && event.kind == "assistant"
                            && event.data["status"] != "superseded"
                    })
                    .and_then(|event| event.data["content"].as_str())
                    .unwrap_or_default()
                    .to_owned();
                let additional_inputs = events
                    .iter()
                    .filter(|event| event.turn_id == turn && event.kind == "user_input_accepted")
                    .filter_map(|event| serde_json::from_value(event.data["input"].clone()).ok())
                    .collect();
                let activity = projected
                    .activities
                    .iter()
                    .find(|activity| activity.turn_id == turn);
                let mut saved = ConversationAskResult {
                    failure: Some(error.clone()),
                    answer,
                    additional_inputs,
                    interrupted: self.runtime.user_stop_requested(),
                    metadata: projected.metadata,
                    activities: activity.map(|a| a.records.clone()).unwrap_or_default(),
                    activity_duration_ms: activity.and_then(|a| a.duration_ms).unwrap_or_default(),
                    usage: None,
                    memory: None,
                    created: id.is_none(),
                    persistence_warning: None,
                };
                if let Err(storage_error) = journal.check() {
                    saved.warn_after_commit(&storage_error);
                }
                result = Ok(saved);
            }
        }
        let status = match &result {
            Ok(result) if result.failure.is_some() => "failed",
            Ok(result) if result.interrupted => "stopped",
            Ok(_) => "succeeded",
            Err(_) => "failed",
        };
        if let Err(error) = &result {
            crate::diagnostics::event(
                "ERROR",
                "session.turn_failed",
                serde_json::json!({"sessionId":journal.id(),"turnId":turn,"error":error}),
            );
        }
        let terminal_error = match &result {
            Ok(result) => result.failure.as_deref(),
            Err(error) => Some(error.as_str()),
        };
        if let Err(error) = journal.record(
            &turn,
            "turn_finished",
            serde_json::json!({"status":status,"error":terminal_error}),
        ) {
            match &mut result {
                Ok(committed) => committed.warn_after_commit(&error),
                Err(_) => {
                    return Err(format!(
                        "Session journal could not finish this turn: {error}"
                    ))
                }
            }
        }
        if let Ok(completed) = &mut result {
            if let Ok(projected) = journal.conversation() {
                completed.metadata = projected.metadata;
                if let Some(activity) = projected.activities.last() {
                    completed.activities = activity.records.clone();
                }
            }
        }
        result
    }

    #[allow(clippy::too_many_arguments)] // A single native ask plus its owned journal/turn context.
    fn ask_recorded(
        &self,
        prompt: &str,
        id: Option<&ConversationId>,
        new_workspace: Option<&Path>,
        requested_permission_mode: PermissionMode,
        callbacks: AskCallbacks<'_>,
        journal: &crate::sessions::SessionJournal,
        turn: &str,
    ) -> Result<ConversationAskResult, String> {
        let agent = self.runtime.default_agent()?;
        let _ = (new_workspace, requested_permission_mode, self.history_limit);
        // The session, including unfinished attempts, is the only context source.
        // Excluding the current turn avoids duplicating the prompt/continuation.

        let metadata = journal.conversation()?.metadata;
        let permission_mode = metadata.permission_mode.unwrap_or(PermissionMode::Ask);
        journal.record(
            turn,
            "turn_context",
            serde_json::json!({
                "workspacePath":metadata.workspace_path,
                "permissionMode":permission_mode,"model":agent.model_name(),"agent":agent.name(),
                "historyMode":"session","projectionPolicyVersion":1,
                "applicationVersion":env!("CARGO_PKG_VERSION")
            }),
        )?;
        let mut sink_error = None;
        let delivery_failed = std::cell::Cell::new(false);
        let mut collector = ActivityCollector::new();
        let mut latest_usage = None;
        let displayed_answer = std::cell::RefCell::new(String::new());
        let mut capture_event = |event: &ToolEvent| {
            if matches!(event, ToolEvent::ResponseReset) {
                let content = displayed_answer.borrow();
                if !content.is_empty() {
                    let _ = journal.record(
                        turn,
                        "assistant",
                        serde_json::json!({
                            "content":&*content,"status":"superseded"
                        }),
                    );
                }
            }
            let _ = journal.record_runtime_event(turn, event);
            match event {
                ToolEvent::Progress { message } => collector.progress(message),
                ToolEvent::Usage { usage } => latest_usage = usage.clone(),
                ToolEvent::Status { status } => collector.status(match status {
                    RuntimeStatus::Thinking => "Thinking",
                    RuntimeStatus::PreparingAnswer => "Preparing answer",
                }),
                ToolEvent::Requested {
                    tool, arguments, ..
                } => collector.tool_requested_sanitized(tool, arguments.clone()),
                ToolEvent::Denied { tool, .. } => collector.tool_denied(tool),
                ToolEvent::Finished {
                    tool,
                    success,
                    summary,
                    details,
                    ..
                } => collector.tool_finished(
                    tool,
                    *success,
                    summary,
                    details.as_deref().unwrap_or_default(),
                ),
                ToolEvent::ResponseReset => {
                    self.runtime.reset_displayed_output();
                    displayed_answer.borrow_mut().clear();
                }
                ToolEvent::ProgressPreview { .. }
                | ToolEvent::RequestStarted { .. }
                | ToolEvent::ModelState { .. }
                | ToolEvent::UserInputAccepted { .. }
                | ToolEvent::ApprovalRequested { .. }
                | ToolEvent::Started { .. }
                | ToolEvent::Compaction { .. }
                | ToolEvent::ContextStatus { .. } => {}
            }
            (callbacks.on_tool_event)(event);
        };
        let activity_started_at = Instant::now();
        let mut context = crate::sessions::context::SessionContext {
            native_envelope: false,
            frozen_metadata: None,
            frozen_cursor: Default::default(),
            cancelled: self.cancelled,
            journal,
            turn,
            conversation_id: id,
            delivery_failed: &delivery_failed,
            retry: &self.runtime.model_retry_policy,
            selected_input: None,
            manifest: Default::default(),
            compaction: Default::default(),
        };
        let answer = self.runtime.ask_stream_with_managed_context(
            prompt,
            &mut context,
            permission_mode,
            RuntimeAskCallbacks {
                authorizer: callbacks.authorizer,
                on_delta: &mut |delta| {
                    if sink_error.is_none() {
                        sink_error = (callbacks.on_delta)(delta).err();
                        delivery_failed.set(sink_error.is_some());
                        if sink_error.is_none() {
                            self.runtime.record_displayed_delta(delta);
                            displayed_answer.borrow_mut().push_str(delta);
                        }
                    }
                },
                on_tool_event: &mut capture_event,
            },
        );
        if answer.is_err() {
            latest_usage = None;
        }
        let interrupted = self.runtime.user_stop_requested()
            && self
                .cancelled
                .is_some_and(|cancelled| cancelled.load(std::sync::atomic::Ordering::Relaxed));
        let content = if interrupted {
            self.runtime
                .stopped_prefix()?
                .unwrap_or_else(|| displayed_answer.borrow().clone())
        } else if sink_error.is_none() {
            answer
                .as_ref()
                .cloned()
                .unwrap_or_else(|_| displayed_answer.borrow().clone())
        } else {
            displayed_answer.borrow().clone()
        };
        let status = if sink_error.is_some() {
            "failed"
        } else if interrupted {
            "stopped"
        } else if answer.is_ok() {
            "succeeded"
        } else {
            "failed"
        };
        if !content.is_empty() || interrupted || (answer.is_ok() && sink_error.is_none()) {
            journal.record(
                turn,
                "assistant",
                serde_json::json!({"content":content,"status":status}),
            )?;
        }
        journal.check()?;
        if let Some(error) = sink_error {
            return Err(error);
        }
        // A send that never produced a valid response must leave no durable turn.
        if !journal.is_persistent() {
            return Err(answer
                .err()
                .unwrap_or_else(|| "Send was interrupted before a valid model response".into()));
        }
        let failure = if interrupted {
            None
        } else {
            answer.as_ref().err().cloned()
        };
        let answer = if interrupted {
            content
        } else {
            answer.unwrap_or(content)
        };
        let additional_inputs = self.runtime.applied_user_inputs();
        let activity_duration_ms =
            u64::try_from(activity_started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut metadata = journal.conversation()?.metadata;
        let post_commit = (|| -> Result<(), String> {
            journal.record(turn, "turn_summary", serde_json::json!({"durationMs":activity_duration_ms,"usage":latest_usage,"interrupted":interrupted || failure.is_some()}))?;
            if id.is_none()
                && failure.is_none()
                && !interrupted
                && !metadata.title_attempted
                && !self.runtime.is_direct_agent()
            {
                journal.record(
                    turn,
                    "title_generation_started",
                    serde_json::json!({"model":agent.model_name()}),
                )?;
                let response = self.runtime.generate_conversation_title(prompt);
                journal.record(
                    turn,
                    "title_generation_finished",
                    serde_json::json!({"status":if response.is_ok(){"succeeded"}else{"failed"}}),
                )?;
                metadata = journal.conversation()?.metadata;
                if !metadata.title_attempted {
                    if let Some(title) = response.ok().and_then(|raw| sanitize_title(&raw)) {
                        metadata.title = title;
                    }
                    metadata.title_attempted = true;
                    journal.set_conversation_metadata(metadata.clone())?;
                }
            }
            Ok(())
        })();
        let mut result = ConversationAskResult {
            failure,
            memory: None,
            answer,
            additional_inputs,
            interrupted,
            metadata,
            activities: collector.into_unassociated_turn().records,
            activity_duration_ms,
            usage: latest_usage,
            created: id.is_none(),
            persistence_warning: None,
        };
        if let Err(error) = post_commit {
            result.warn_after_commit(&error);
        }
        Ok(result)
    }
}
