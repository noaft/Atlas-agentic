//! Provider-independent built-in tasks shared by CLI and desktop.
use std::{collections::HashSet, sync::atomic::AtomicBool};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::conversations::{
    CompactionProgress, CompactionResult, ConversationId, ConversationService,
};

pub const COMPACT_TASK_ID: &str = "conversation.compact";
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct CompactArguments {
    #[serde(default)]
    depth: crate::sessions::compaction::CompactionDepth,
}
fn compact_arguments(value: &Value) -> Result<CompactArguments, String> {
    if !value.is_object() {
        return Err("Invalid compact arguments: expected an object".into());
    }
    serde_json::from_value(value.clone())
        .map_err(|_| "Invalid compact arguments: expected depth normal or deep".into())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDescriptor {
    pub id: String,
    pub command: String,
    pub title: String,
    pub description: String,
    pub argument_schema: Value,
    pub requires_conversation: bool,
    pub requires_model: bool,
    pub cancellable: bool,
}

#[derive(Debug, Clone, Copy)]
pub enum TaskHandler {
    Compact,
}

#[derive(Debug, Clone)]
pub struct TaskDefinition {
    pub descriptor: TaskDescriptor,
    pub handler: TaskHandler,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskRequest {
    pub task_id: String,
    pub arguments: Value,
    pub conversation_id: Option<ConversationId>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskResult {
    pub task_id: String,
    pub outcome: TaskOutcome,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", content = "result", rename_all = "camelCase")]
pub enum TaskOutcome {
    Compaction(CompactionResult),
}

pub struct TaskRegistry {
    definitions: Vec<TaskDefinition>,
}

impl TaskRegistry {
    pub fn new(definitions: Vec<TaskDefinition>) -> Result<Self, String> {
        let mut ids = HashSet::new();
        let mut commands = HashSet::new();
        for definition in &definitions {
            let descriptor = &definition.descriptor;
            if !ids.insert(descriptor.id.clone())
                || !commands.insert(descriptor.command.to_ascii_lowercase())
            {
                return Err("Duplicate task ID or command".into());
            }
        }
        Ok(Self { definitions })
    }

    pub fn builtins() -> Self {
        Self::new(vec![TaskDefinition {
            descriptor:TaskDescriptor {
                id:COMPACT_TASK_ID.into(),command:"compact".into(),title:"Compact context".into(),
                description:"Summarize settled context while preserving recent messages and unfinished work.".into(),
                argument_schema:serde_json::json!({"type":"object","additionalProperties":false,"properties":{"depth":{"type":"string","enum":["normal","deep"],"default":"normal"}}}),
                requires_conversation:true,requires_model:true,cancellable:true
            }, handler:TaskHandler::Compact
        }]).expect("valid built-in tasks")
    }

    /// Retired built-ins stay reserved so existing /name dispatch is unambiguous.
    pub fn reserves_command(&self, name: &str) -> bool {
        name.eq_ignore_ascii_case("compact")
            || self
                .definitions
                .iter()
                .any(|d| d.descriptor.command.eq_ignore_ascii_case(name))
    }

    pub fn descriptors(&self) -> Vec<TaskDescriptor> {
        self.definitions
            .iter()
            .map(|d| d.descriptor.clone())
            .collect()
    }

    pub fn validate(&self, request: &TaskRequest) -> Result<TaskHandler, String> {
        let definition = self
            .definitions
            .iter()
            .find(|d| d.descriptor.id == request.task_id)
            .ok_or_else(|| format!("Unknown task: {}", request.task_id))?;
        match definition.handler {
            TaskHandler::Compact => {
                compact_arguments(&request.arguments)?;
            }
        }
        if definition.descriptor.requires_conversation && request.conversation_id.is_none() {
            return Err("Start a saved conversation first".into());
        }
        Ok(definition.handler)
    }

    pub fn run(
        &self,
        request: TaskRequest,
        service: &ConversationService<'_>,
        cancelled: Option<&AtomicBool>,
        on_progress: &mut dyn FnMut(CompactionProgress),
    ) -> Result<TaskResult, String> {
        let outcome = match self.validate(&request)? {
            TaskHandler::Compact => TaskOutcome::Compaction(
                service.compact_depth_cancellable(
                    request
                        .conversation_id
                        .as_ref()
                        .ok_or("Start a saved conversation first")?,
                    compact_arguments(&request.arguments)?.depth,
                    on_progress,
                    cancelled,
                )?,
            ),
        };
        Ok(TaskResult {
            task_id: request.task_id,
            outcome,
        })
    }
}
