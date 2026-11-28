use atlas_agentic::tasks::{
    TaskDefinition, TaskDescriptor, TaskHandler, TaskRegistry, TaskRequest,
};
use serde_json::json;
#[test]
fn compact_is_absent_from_production_catalog_and_cannot_be_dispatched() {
    let registry = TaskRegistry::builtins();
    assert!(registry.descriptors().is_empty());
    let request = TaskRequest {
        task_id: "conversation.compact".into(),
        arguments: json!({}),
        conversation_id: None,
    };
    assert!(registry
        .validate(&request)
        .unwrap_err()
        .contains("Unknown task"));
}
#[test]
fn registry_rejects_duplicate_ids_and_case_insensitive_commands() {
    let task = TaskDefinition {
        descriptor: TaskDescriptor {
            id: "test".into(),
            command: "example".into(),
            title: "Test".into(),
            description: "Test registry validation".into(),
            argument_schema: json!({"type":"object"}),
            requires_conversation: false,
            requires_model: false,
            cancellable: false,
        },
        handler: TaskHandler::Compact,
    };
    assert!(TaskRegistry::new(vec![task.clone(), task.clone()]).is_err());
    let mut other = task.clone();
    other.descriptor.id = "another".into();
    other.descriptor.command = "EXAMPLE".into();
    assert!(TaskRegistry::new(vec![task, other]).is_err());
}
