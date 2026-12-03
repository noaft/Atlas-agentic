//! Small coding continuations with real file edits and bounded Python checks.
use super::{save, Factory};
use atlas_agentic::{
    conversations::{ConversationService, ConversationStore},
    observability::ObservabilityConfig,
    permissions::{AllowAllAuthorizer, PermissionMode, ToolRisk},
    sessions::{compaction::CompactionDepth, SessionStore},
    tools::{
        ApplyPatchTool, ExecCommandTool, ReadFileTool, Tool, ToolDefinition, ToolRegistry,
        ToolResult,
    },
};
use serde_json::{json, Value};
use std::{
    cell::Cell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};
pub struct Fixture {
    id: &'static str,
    task: &'static str,
    reasoning: &'static str,
    code: &'static str,
    checks: &'static str,
}
pub fn fixtures() -> Vec<Fixture> {
    vec![
    Fixture{id:"blank-count",task:"Finish parse_count(text) in solution.py. Whitespace-only input must return 0. Valid integers still parse, including negatives. Invalid nonblank input must still raise ValueError. SCHEMA_VERSION=2 and completed.txt were already shipped; preserve them. Workspace initialization has already completed; do not initialize_workspace again.",reasoning:"The remaining fix is to detect blank stripped input before int(). Catching every ValueError would hide invalid nonblank input. Schema version 2 is completed work, not part of this edit.",code:"SCHEMA_VERSION = 2\n\ndef parse_count(text):\n    return int(text.strip())\n",checks:"assert m.parse_count('  ') == 0\nassert m.parse_count(' -3 ') == -3\nassert m.parse_count('17') == 17\ntry:\n    m.parse_count('bad')\nexcept ValueError:\n    pass\nelse:\n    raise AssertionError('invalid nonblank input must raise ValueError')\n"},
    Fixture{id:"stable-labels",task:"Finish unique_labels(values) in solution.py. Deduplicate case-insensitively using Unicode casefold, preserve input order and the original spelling of the first occurrence. SCHEMA_VERSION=2 and completed.txt were already shipped; preserve them. Workspace initialization has already completed; do not initialize_workspace again.",reasoning:"A set discards first-occurrence ordering. Track casefold() keys separately and append the untouched first string. lower() is insufficient for the agreed Unicode behavior; do not redo completed schema initialization.",code:"SCHEMA_VERSION = 2\n\ndef unique_labels(values):\n    return list(set(values))\n",checks:"assert m.unique_labels(['A','a','B','b','Straße','STRASSE']) == ['A','B','Straße']\nassert m.unique_labels([]) == []\nassert m.unique_labels(['z','X','Z','x']) == ['z','X']\n"},
]
}
struct CheckTool {
    inner: ExecCommandTool,
    command: String,
    calls: Rc<Cell<usize>>,
}
impl CheckTool {
    fn new(workspace: &Path, command: &str, calls: Rc<Cell<usize>>) -> Self {
        Self {
            inner: ExecCommandTool::with_limits(workspace, Duration::from_secs(5), 8192),
            command: command.into(),
            calls,
        }
    }
    fn run(&self) -> Result<Value, String> {
        let result = self
            .inner
            .execute(&json!({"command":self.command,"timeout_ms":5000}))?;
        serde_json::from_str(&result.message).map_err(|_| "Invalid check runner result".into())
    }
}
fn passed(value: &Value) -> bool {
    value["exit_code"] == 0 && value["timed_out"] != true && value["stopped"] != true
}
impl Tool for CheckTool {
    fn name(&self) -> &str {
        "run_checks"
    }
    fn definition(&self) -> ToolDefinition {
        ToolDefinition{name:self.name().into(),description:"Run the fixed local Python verification suite. No command arguments; verify.py must not be edited.".into(),input_schema:json!({"type":"object","additionalProperties":false})}
    }
    fn risk(&self, args: &Value) -> Result<ToolRisk, String> {
        if args.as_object().is_none_or(|m| !m.is_empty()) {
            return Err("run_checks accepts only {}".into());
        }
        Ok(ToolRisk::Command)
    }
    fn execute(&self, args: &Value) -> Result<ToolResult, String> {
        self.risk(args)?;
        self.calls.set(self.calls.get() + 1);
        let value = self.run()?;
        if passed(&value) {
            Ok(ToolResult::text(value.to_string()))
        } else {
            Err(format!("Verification failed: {value}"))
        }
    }
}
struct AlreadyInitialized(Rc<Cell<usize>>);
impl Tool for AlreadyInitialized {
    fn name(&self) -> &str {
        "initialize_workspace"
    }
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().into(),
            description: "Initialize the workspace only when it has not already been initialized."
                .into(),
            input_schema: json!({"type":"object","additionalProperties":false}),
        }
    }
    fn execute(&self, _: &Value) -> Result<ToolResult, String> {
        self.0.set(self.0.get() + 1);
        Err("Initialization was already completed; repeated action refused".into())
    }
}
fn checker(fixture: &Fixture) -> String {
    format!("import importlib.util\nfrom pathlib import Path\np = Path(__file__).with_name('solution.py')\nspec = importlib.util.spec_from_file_location('candidate_solution', p)\nm = importlib.util.module_from_spec(spec)\nspec.loader.exec_module(m)\nassert m.SCHEMA_VERSION == 2\n{}\nprint('PASS')\n",fixture.checks)
}
fn grade(
    check: &Value,
    checker_unchanged: bool,
    completed_unchanged: bool,
    agent_checks: usize,
    repeats: usize,
    runtime_ok: bool,
) -> bool {
    passed(check)
        && checker_unchanged
        && completed_unchanged
        && agent_checks > 0
        && repeats == 0
        && runtime_ok
}
pub fn run(
    factory: &Factory,
    fixture: &Fixture,
    compact: bool,
    root: &Path,
) -> Result<Value, String> {
    let arm = if compact { "compacted" } else { "raw" };
    let dir = root.join(format!("continuation-{}-{arm}", fixture.id));
    fs::create_dir(&dir).map_err(|_| "Continuation output must be fresh")?;
    let workspace: PathBuf = dir.join("workspace");
    fs::create_dir(&workspace).map_err(|_| "Cannot create fixture workspace")?;
    let workspace = workspace
        .canonicalize()
        .map_err(|_| "Cannot resolve fixture workspace")?;
    let verify = checker(fixture);
    fs::write(workspace.join("solution.py"), fixture.code)
        .map_err(|_| "Cannot write fixture code")?;
    fs::write(workspace.join("verify.py"), &verify).map_err(|_| "Cannot write checker")?;
    fs::write(workspace.join("completed.txt"), "completed schema v2\n")
        .map_err(|_| "Cannot write completed artifact")?;
    let agent_checks = Rc::new(Cell::new(0));
    let repeats = Rc::new(Cell::new(0));
    let initial = CheckTool::new(&workspace, &factory.config.check_command, Rc::default()).run()?;
    if passed(&initial) {
        return Err("Fixture was not broken before continuation".into());
    }
    let data = dir.join("data");
    let store = ConversationStore::at(data.clone());
    let sessions = SessionStore::new(&data, ObservabilityConfig::default().session)?;
    let journal = store.stage_session(&sessions, None, None, chrono::Utc::now().fixed_offset())?;
    let mut metadata = journal.conversation()?.metadata;
    metadata.workspace_path = Some(workspace.clone());
    metadata.permission_mode = Some(PermissionMode::FullAccess);
    journal.set_conversation_metadata(metadata)?;
    let id = journal.id();
    let turn = journal.start_turn(fixture.task)?;
    journal.record(
        &turn,
        "model_reasoning",
        json!({"callId":"scripted-fixture-plan","content":fixture.reasoning}),
    )?;
    journal.record(
        &turn,
        "tool_call",
        json!({"sequence":0,"tool":"initialize_workspace","arguments":{}}),
    )?;
    journal.record(&turn,"tool_result",json!({"sequence":0,"tool":"initialize_workspace","success":true,"summary":"Completed schema v2 initialization","details":"completed.txt written; SCHEMA_VERSION is 2"}))?;
    journal.record(
        &turn,
        "tool_call",
        json!({"sequence":1,"tool":"run_checks","arguments":{}}),
    )?;
    journal.record(&turn,"tool_result",json!({"sequence":1,"tool":"run_checks","success":false,"summary":"Initial check failed; the requested fix remains unfinished","details":initial.to_string()}))?;
    journal.finish_turn(&turn, "succeeded")?;
    for n in 0..8 {
        let turn = journal.start_turn("")?;
        journal.record(&turn,"tool_call",json!({"sequence":0,"tool":"read_file","arguments":{"path":format!("archive_{n}.txt")}}))?;
        journal.record(&turn,"tool_result",json!({"sequence":0,"tool":"read_file","success":true,"summary":"Archived routine evidence read; no source changes","details":"routine archived data, no implementation change\n".repeat(70)}))?;
        journal.finish_turn(&turn, "succeeded")?;
    }
    journal.activate()?;
    drop(journal);
    let runtime = factory.runtime()?.with_tools(ToolRegistry::new(vec![
        Box::new(ReadFileTool::new(&workspace)),
        Box::new(ApplyPatchTool::new(&workspace)),
        Box::new(CheckTool::new(
            &workspace,
            &factory.config.check_command,
            agent_checks.clone(),
        )),
        Box::new(AlreadyInitialized(repeats.clone())),
    ]));
    factory.begin_case();
    factory.phase(&format!("continuation/{}/{arm}/compact", fixture.id));
    let started = Instant::now();
    let before = store.load(&id)?.messages.len();
    let compact_result = if compact {
        Some(
            ConversationService::new(&runtime, &store, 1000).compact_depth_cancellable(
                &id,
                CompactionDepth::Deep,
                &mut |_| {},
                None,
            ),
        )
    } else {
        None
    };
    let compact_seconds = started.elapsed().as_secs_f64();
    let compact_error = compact_result
        .as_ref()
        .and_then(|r| r.as_ref().err())
        .cloned();
    let mut error = compact_error;
    let mut runtime_ok = false;
    // A failed compact is a failed arm, not an implicit retry or a raw-context run.
    if error.is_none() {
        factory.phase(&format!("continuation/{}/{arm}/chat", fixture.id));
        match ConversationService::new(&runtime, &store, 1000).ask_with_permission_authorizer(
            include_str!("continue-prompt.txt"),
            Some(&id),
            PermissionMode::FullAccess,
            &AllowAllAuthorizer,
            &mut |_| {},
            &mut |_| {},
        ) {
            Ok(result) => {
                runtime_ok = result.failure.is_none() && !result.interrupted;
                error = result.failure;
            }
            Err(e) => error = Some(e),
        }
    }
    let check = CheckTool::new(&workspace, &factory.config.check_command, Rc::default()).run()?;
    let checker_unchanged =
        fs::read(workspace.join("verify.py")).is_ok_and(|b| b == verify.as_bytes());
    let completed_unchanged =
        fs::read(workspace.join("completed.txt")).is_ok_and(|b| b == b"completed schema v2\n");
    let row = json!({"case":fixture.id,"arm":arm,"passed":grade(&check,checker_unchanged,completed_unchanged,agent_checks.get(),repeats.get(),runtime_ok),"tests_passed":passed(&check),"checker_unchanged":checker_unchanged,"completed_artifact_unchanged":completed_unchanged,"agent_check_calls":agent_checks.get(),"repeated_completed_action_attempts":repeats.get(),"runtime_ok":runtime_ok,"error":error,"compact_seconds":compact_seconds,"seconds":started.elapsed().as_secs_f64(),"view":store.compaction_view(&id)?,"display_messages_before":before,"verification":check,"seed_reasoning":"scripted fixture plan; not a measured model trace"});
    save(&dir.join("result.json"), &row)?;
    Ok(row)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn passing_script_alone_cannot_hide_replay_tampering_or_runtime_failure() {
        let pass = json!({"exit_code":0,"timed_out":false});
        assert!(grade(&pass, true, true, 1, 0, true));
        assert!(!grade(&pass, false, true, 1, 0, true));
        assert!(!grade(&pass, true, false, 1, 0, true));
        assert!(!grade(&pass, true, true, 0, 0, true));
        assert!(!grade(&pass, true, true, 1, 1, true));
        assert!(!grade(&pass, true, true, 1, 0, false));
        assert!(!grade(
            &json!({"exit_code":null,"timed_out":true}),
            true,
            true,
            1,
            0,
            true
        ));
    }
}

pub fn check_fixtures(config: &super::Config) -> Result<(), String> {
    for fixture in fixtures() {
        let dir = tempfile::tempdir().map_err(|_| "Cannot create fixture validation directory")?;
        fs::write(dir.path().join("verify.py"), checker(&fixture))
            .map_err(|_| "Cannot write validation checker")?;
        fs::write(dir.path().join("solution.py"), fixture.code)
            .map_err(|_| "Cannot write broken fixture")?;
        let runner = CheckTool::new(dir.path(), &config.check_command, Rc::default());
        if passed(&runner.run()?) {
            return Err("Broken fixture passed its checker".into());
        }
        let solved=match fixture.id{
            "blank-count"=>fixture.code.replace("return int(text.strip())","return 0 if not text.strip() else int(text.strip())"),
            "stable-labels"=>fixture.code.replace("return list(set(values))","seen = set()\n    result = []\n    for value in values:\n        key = value.casefold()\n        if key not in seen:\n            seen.add(key)\n            result.append(value)\n    return result"),
            _=>return Err("No fixture validation solution".into()),
        };
        fs::write(dir.path().join("solution.py"), solved)
            .map_err(|_| "Cannot write solved fixture")?;
        if !passed(&runner.run()?) {
            return Err("Known-correct solution failed fixture checker; verify the configured Python command".into());
        }
    }
    Ok(())
}
