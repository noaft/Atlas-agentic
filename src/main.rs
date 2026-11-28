use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    sync::Mutex,
};

use atlas_agentic::{
    app::{build_runtime_with_settings, load_dotenv, resolve_settings_for_agent},
    conversations::{ConversationId, ConversationService, ConversationStore},
    handle_command,
    permissions::{AuthorizationDecision, AuthorizationRequest, ToolAuthorizer},
    render_conversation, render_conversation_metadata, render_conversation_summary, render_help,
    settings::SettingsStore,
    AppResult,
};

fn main() {
    load_dotenv();
    atlas_agentic::diagnostics::init("cli");
    if let Err(error) =
        atlas_agentic::diagnostics::run("cli.command", serde_json::json!({}), || {
            handle_command(std::env::args().skip(1)).and_then(run_command)
        })
    {
        eprintln!("Error: {error}");
        std::process::exit(1);
    }
}

fn run_command(command: AppResult) -> Result<(), String> {
    match command {
        AppResult::Help => println!("{}", render_help()),
        AppResult::Ask {
            prompt,
            conversation_id,
        } => run_ask(&prompt, conversation_id.as_ref())?,
        AppResult::ConversationCompact { id, depth } => {
            let store = ConversationStore::from_user_data()?;
            let saved = store.load(&id)?;
            let settings = resolve_settings_for_agent(
                &SettingsStore::from_user_config()?.load()?,
                Path::new("agents/atlas.toml"),
            )?;
            let workspace = saved.metadata.workspace_path.unwrap_or(
                std::env::current_dir().map_err(|_| "Could not resolve CLI starting directory")?,
            );
            let workspace = workspace.as_path();
            let workspace = atlas_agentic::conversations::validate_workspace(workspace)?;
            let runtime =
                build_runtime_with_settings(&workspace, Path::new("agents/atlas.toml"), &settings)?;
            let result = ConversationService::new(&runtime, &store, settings.history_limit)
                .compact_depth_cancellable(
                    &id,
                    depth,
                    &mut |p| {
                        eprintln!(
                            "Compacting context: {}/{}",
                            p.completed_blocks, p.total_blocks
                        )
                    },
                    None,
                )?;
            println!("{}", result.message);
        }
        AppResult::ConversationList => {
            let conversations = ConversationStore::from_user_data()?.list()?;
            if conversations.is_empty() {
                println!("No conversations.");
            } else {
                println!(
                    "{}",
                    conversations
                        .iter()
                        .map(render_conversation_summary)
                        .collect::<Vec<_>>()
                        .join("\n\n")
                );
            }
        }
        AppResult::ConversationShow { id } => {
            println!(
                "{}",
                render_conversation(&ConversationStore::from_user_data()?.load(&id)?)
            );
        }
        AppResult::ConversationRename { id, title } => {
            let metadata = ConversationStore::from_user_data()?.rename(&id, &title)?;
            println!("Renamed conversation: {} | {}", metadata.id, metadata.title);
        }
        AppResult::ConversationDelete { id } => {
            let store = ConversationStore::from_user_data()?;
            store.load(&id)?;
            let executions = atlas_agentic::executions::ToolExecutionManager::with_persistence(
                store.data_root().join("tool-executions"),
            )?;
            executions.remove_persistence_owner(&id.to_string())?;
            let path = store.delete(&id)?;
            println!(
                "Deleted conversation: {id}\nHistory recoverable at: {}",
                path.display()
            );
        }
    }
    Ok(())
}

fn run_ask(prompt: &str, id: Option<&ConversationId>) -> Result<(), String> {
    let settings = resolve_settings_for_agent(
        &SettingsStore::from_user_config()?.load()?,
        Path::new("agents/atlas.toml"),
    )?;
    let store = ConversationStore::from_user_data()?;
    let starting_directory = std::env::current_dir()
        .map_err(|error| format!("failed to resolve current directory: {error}"))?;
    let saved = id.map(|id| store.load(id)).transpose()?;
    let workspace = saved
        .as_ref()
        .and_then(|chat| chat.metadata.workspace_path.clone())
        .unwrap_or(starting_directory);
    let workspace = atlas_agentic::conversations::validate_workspace(&workspace)?;
    let executions = atlas_agentic::executions::ToolExecutionManager::with_persistence(
        store.data_root().join("tool-executions"),
    )?;
    let owner = ConversationId::new().to_string();
    if let Some(id) = id {
        // Validate native conversation authority before binding durable tool evidence.
        store.load(id)?;
        executions.bind_persistence_owner(&owner, &id.to_string())?;
    }
    let runtime =
        build_runtime_with_settings(&workspace, Path::new("agents/atlas.toml"), &settings)?
            .with_execution_scope(executions.scope(&owner));
    let service = ConversationService::new(&runtime, &store, settings.history_limit);
    let authorizer = TerminalAuthorizer::new();
    let mut stdout = std::io::stdout();
    let result = service.ask_with_workspace_permission_authorizer_and_fallible_sink(
        prompt,
        id,
        Some(&workspace),
        settings.default_permission_mode,
        atlas_agentic::conversations::AskCallbacks {
            authorizer: &authorizer,
            on_delta: &mut |delta| {
                print!("{delta}");
                stdout
                    .flush()
                    .map_err(|error| format!("Could not display response: {error}"))
            },
            on_tool_event: &mut |event| match event {
                atlas_agentic::permissions::ToolEvent::Progress { message } => {
                    eprintln!("Progress: {message}")
                }
                atlas_agentic::permissions::ToolEvent::ContextStatus { status }
                    if !status.available =>
                {
                    eprintln!("Context: {}", status.message)
                }
                atlas_agentic::permissions::ToolEvent::ResponseReset => {
                    println!(
                    "\n[Atlas is correcting its response; previous partial answer discarded.]\n"
                );
                }
                atlas_agentic::permissions::ToolEvent::Compaction { progress } => eprintln!(
                    "Compacting context: {}/{}",
                    progress.completed_blocks, progress.total_blocks
                ),
                _ => {}
            },
        },
    )?;
    if let Some(warning) = &result.persistence_warning {
        eprintln!("Warning: {warning}");
    }
    executions.bind_persistence_owner(&owner, &result.metadata.id.to_string())?;
    println!("\n{}", render_conversation_metadata(&result.metadata));
    if let Some(error) = result.failure {
        return Err(error);
    }
    Ok(())
}

struct TerminalAuthorizer {
    input: Mutex<Box<dyn BufRead + Send>>,
    output: Mutex<Box<dyn Write + Send>>,
}

impl TerminalAuthorizer {
    fn new() -> Self {
        Self {
            input: Mutex::new(Box::new(BufReader::new(std::io::stdin()))),
            output: Mutex::new(Box::new(std::io::stderr())),
        }
    }
}

impl ToolAuthorizer for TerminalAuthorizer {
    fn authorize(&self, request: &AuthorizationRequest) -> Result<AuthorizationDecision, String> {
        let mut input = self
            .input
            .lock()
            .map_err(|_| "terminal approval input lock was poisoned".to_string())?;
        let mut output = self
            .output
            .lock()
            .map_err(|_| "terminal approval output lock was poisoned".to_string())?;
        writeln!(
            output,
            "\nAllow {}? {}\nArguments: {}",
            request.tool, request.reason, request.arguments
        )
        .map_err(|error| format!("failed to write terminal approval: {error}"))?;

        loop {
            write!(output, "Allow once? [y/N]: ")
                .and_then(|()| output.flush())
                .map_err(|error| format!("failed to write terminal approval: {error}"))?;
            let mut response = String::new();
            let read = input
                .read_line(&mut response)
                .map_err(|error| format!("failed to read terminal approval: {error}"))?;
            if read == 0 {
                writeln!(output, "Denied (input closed).").map_err(|error| {
                    format!("failed to write terminal approval result: {error}")
                })?;
                return Ok(AuthorizationDecision::Deny);
            }
            match response.trim().to_ascii_lowercase().as_str() {
                "y" | "yes" => return Ok(AuthorizationDecision::Allow),
                "" | "n" | "no" => return Ok(AuthorizationDecision::Deny),
                _ => writeln!(output, "Please answer y or n.")
                    .map_err(|error| format!("failed to write terminal approval: {error}"))?,
            }
        }
    }
}
