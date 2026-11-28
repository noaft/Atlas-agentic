use atlas_agentic::tasks::{
    TaskDefinition, TaskDescriptor, TaskHandler, TaskRegistry, TaskRequest,
};
use serde_json::json;
#[test]
fn compact_task_discovers_and_validates_normal_and_deep_without_guessing_owner() {
    let registry = TaskRegistry::builtins();
    let descriptors = registry.descriptors();
    assert!(descriptors
        .iter()
        .any(|d| d.id == "conversation.compact" && d.command == "compact" && d.cancellable));
    let id = atlas_agentic::conversations::ConversationId::new();
    for arguments in [
        json!({}),
        json!({"depth":"normal"}),
        json!({"depth":"deep"}),
    ] {
        let request = TaskRequest {
            task_id: "conversation.compact".into(),
            arguments,
            conversation_id: Some(id.clone()),
        };
        assert!(registry.validate(&request).is_ok());
    }
    for arguments in [
        json!({"depth":"invalid"}),
        json!({"depth":"deep","owner":"other"}),
        json!([]),
    ] {
        assert!(registry
            .validate(&TaskRequest {
                task_id: "conversation.compact".into(),
                arguments,
                conversation_id: Some(id.clone())
            })
            .is_err());
    }
    assert!(registry
        .validate(&TaskRequest {
            task_id: "conversation.compact".into(),
            arguments: json!({}),
            conversation_id: None
        })
        .unwrap_err()
        .contains("saved conversation"));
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
