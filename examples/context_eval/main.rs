//! Explicit opt-in manual evaluation. `cargo test` never calls a provider.
mod continuation;
mod meter;
mod replay;
mod report;
use atlas_agentic::{
    agents::{AgentRegistry, LocalAgent, LocalAgentDefinition},
    models::{
        deepseek::{DeepSeekConfig, DeepSeekProvider},
        ModelLimits,
    },
    Runtime,
};
use meter::{Meter, Provider};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    time::Instant,
};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    model: String,
    base_url: String,
    context_window: u64,
    max_output_tokens: u64,
    probe_output_tokens: u64,
    max_total_usd: f64,
    max_total_calls: usize,
    input_usd_per_million: f64,
    output_usd_per_million: f64,
    max_chat_calls_per_case: usize,
    case_deadline_seconds: u64,
    check_command: String,
    pricing_source: String,
}
impl Config {
    fn validate(&self) -> Result<(), String> {
        ModelLimits {
            context_window: self.context_window,
            max_output_tokens: self.max_output_tokens,
        }
        .validate()?;
        if self.model.trim().is_empty()
            || self.base_url.trim().is_empty()
            || self.max_total_calls == 0
            || self.max_chat_calls_per_case == 0
            || self.case_deadline_seconds == 0
            || self.probe_output_tokens == 0
            || self.probe_output_tokens > self.max_output_tokens
            || [
                self.max_total_usd,
                self.input_usd_per_million,
                self.output_usd_per_million,
            ]
            .iter()
            .any(|v| !v.is_finite() || *v <= 0.0)
        {
            return Err("Invalid evaluation limits/rates".into());
        }
        Ok(())
    }
}
pub struct Factory {
    config: Config,
    key: String,
    meter: Rc<RefCell<Meter>>,
    case_started: Rc<Cell<Instant>>,
}
impl Factory {
    fn provider(&self) -> Provider {
        Provider::new(
            DeepSeekProvider::new(DeepSeekConfig {
                api_key: self.key.clone(),
                base_url: self.config.base_url.clone(),
                model: self.config.model.clone(),
            })
            .with_limits(Some(ModelLimits {
                context_window: self.config.context_window,
                max_output_tokens: self.config.max_output_tokens,
            })),
            self.meter.clone(),
            self.config.clone(),
            self.case_started.clone(),
        )
    }
    fn runtime(&self) -> Result<Runtime, String> {
        let mut definition = LocalAgentDefinition::from_toml(include_str!("agent.toml"))?;
        definition.model = self.config.model.clone();
        Ok(Runtime::new(AgentRegistry::new(vec![Box::new(
            LocalAgent::new(definition, Box::new(self.provider())),
        )])))
    }
    fn begin_case(&self) {
        self.case_started.set(Instant::now());
    }
    fn phase(&self, phase: &str) {
        self.meter.borrow_mut().phase = phase.into();
    }
}
fn save(path: &Path, value: &Value) -> Result<(), String> {
    fs::write(
        path,
        serde_json::to_vec_pretty(value).map_err(|_| "Cannot encode report")?,
    )
    .map_err(|_| "Cannot write report".into())
}
fn options() -> Result<BTreeMap<String, String>, String> {
    let mut args = std::env::args().skip(1);
    let mut options = BTreeMap::new();
    while let Some(key) = args.next() {
        if [
            "--live",
            "--replay-only",
            "--continuation-only",
            "--check-fixtures",
        ]
        .contains(&key.as_str())
        {
            options.insert(key, "true".into());
        } else if ["--config", "--env", "--cases", "--output", "--ledger"].contains(&key.as_str()) {
            let value = args.next().ok_or("Missing argument value")?;
            if options.insert(key, value).is_some() {
                return Err("Duplicate argument".into());
            }
        } else {
            return Err("Unknown argument".into());
        }
    }
    if !options.contains_key("--live") && !options.contains_key("--check-fixtures") {
        return Err("Manual paid evaluation only. Pass --live --output NEW_DIR --ledger LEDGER --cases CASES_JSON [--env .env] [--config CONFIG] [--replay-only|--continuation-only]. Local Python fixtures execute generated code through a bounded command tool; use a disposable development environment.".into());
    }
    if options.contains_key("--replay-only") && options.contains_key("--continuation-only") {
        return Err("Select only one evaluation mode".into());
    }
    Ok(options)
}
fn main() -> Result<(), String> {
    let args = options()?;
    let config: Config = toml::from_str(
        &fs::read_to_string(
            args.get("--config")
                .map(String::as_str)
                .unwrap_or("examples/context_eval/config.toml"),
        )
        .map_err(|_| "Cannot read evaluation config")?,
    )
    .map_err(|_| "Invalid evaluation config")?;
    config.validate()?;
    if args.contains_key("--check-fixtures") {
        continuation::check_fixtures(&config)?;
        println!("Both broken/solved Python fixture checks passed; no provider used.");
        return Ok(());
    }
    // Parse credentials without exporting them to test-command child processes.
    let env: BTreeMap<String, String> =
        dotenvy::from_path_iter(args.get("--env").map(String::as_str).unwrap_or(".env"))
            .map_err(|_| "Cannot read env file")?
            .collect::<Result<_, _>>()
            .map_err(|_| "Invalid env file")?;
    let key = std::env::var("DEEPSEEK_API_KEY")
        .ok()
        .or_else(|| env.get("DEEPSEEK_API_KEY").cloned())
        .filter(|s| !s.is_empty())
        .ok_or("DEEPSEEK_API_KEY missing")?;
    for (name, expected) in [
        ("DEEPSEEK_MODEL", &config.model),
        ("DEEPSEEK_BASE_URL", &config.base_url),
    ] {
        if let Some(actual) = std::env::var(name).ok().or_else(|| env.get(name).cloned()) {
            if actual.trim_end_matches('/') != expected.trim_end_matches('/') {
                return Err(
                    "Env model/endpoint differs from explicitly priced benchmark config".into(),
                );
            }
        }
    }
    let output = PathBuf::from(args.get("--output").ok_or("--output required")?);
    let ledger = PathBuf::from(args.get("--ledger").ok_or("--ledger required")?);
    let ledger = if ledger.is_absolute() {
        ledger
    } else {
        std::env::current_dir()
            .map_err(|_| "Cannot resolve ledger directory")?
            .join(ledger)
    };
    let meter = Meter::open(ledger)?;
    let factory = Factory {
        config: config.clone(),
        key,
        meter: Rc::new(RefCell::new(meter)),
        case_started: Rc::new(Cell::new(Instant::now())),
    };
    fs::create_dir(&output)
        .map_err(|_| "Output directory must be new and have an existing parent")?;
    let started = Instant::now();
    let definition = LocalAgentDefinition::from_toml(include_str!("agent.toml"))?;
    let mut report = json!({"status":"incomplete","kind":"manual context evaluation; not SWE-bench solve rate","model":config.model,"planner_limits":{"context_window":config.context_window,"max_output_tokens":config.max_output_tokens},"policy":definition.event_compaction,"pricing_source":config.pricing_source,"cost_basis":"API usage at configured peak uncached rates; unknown usage charged at reserved estimate","replay":[],"continuation":[]});
    if !args.contains_key("--continuation-only") {
        let path = PathBuf::from(args.get("--cases").ok_or("--cases required for replay")?);
        let bytes = fs::read(path).map_err(|_| "Cannot read frozen cases")?;
        use sha2::{Digest, Sha256};
        report["cases_sha256"] = json!(format!("{:x}", Sha256::digest(&bytes)));
        let cases: Vec<Value> = serde_json::from_slice(&bytes).map_err(|_| "Invalid cases")?;
        for case in cases {
            let row = replay::run(&factory, &case, &output)?;
            println!(
                "{}",
                json!({"kind":"replay","case":row["case"],"score":row["score"],"total":row["total"],"compact_seconds":row["compact_seconds"],"error":row["error"]})
            );
            report["replay"].as_array_mut().unwrap().push(row);
            save(&output.join("report.json"), &report)?;
        }
    }
    if !args.contains_key("--replay-only") {
        for fixture in continuation::fixtures() {
            for compact in [false, true] {
                let row = continuation::run(&factory, &fixture, compact, &output)?;
                println!(
                    "{}",
                    json!({"kind":"continuation","case":row["case"],"compact":compact,"passed":row["passed"],"seconds":row["seconds"],"error":row["error"]})
                );
                report["continuation"].as_array_mut().unwrap().push(row);
                save(&output.join("report.json"), &report)?;
            }
        }
    }
    report["status"] = json!("complete");
    report["wall_seconds"] = json!(started.elapsed().as_secs_f64());
    report["requests"] = json!(factory.meter.borrow().current_rows());
    report["summary"] = report::summary(&report);
    save(&output.join("report.json"), &report)?;
    println!("Report saved to {}", output.join("report.json").display());
    Ok(())
}
