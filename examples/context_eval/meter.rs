//! Cost-bounded provider wrapper. Persist numeric usage and protocol shape only.
use super::Config;
use atlas_agentic::models::{
    deepseek::DeepSeekProvider, ModelLimits, ModelProvider, ModelRequest, ModelResponse,
    ModelUsage, SummaryRequest, SummaryResponse, TokenEstimate,
};
use fs2::FileExt;
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    fs::{self, File, OpenOptions},
    io::Write,
    path::PathBuf,
    rc::Rc,
    time::Instant,
};
pub struct Meter {
    path: PathBuf,
    rows: Vec<Value>,
    start: usize,
    _lock: File,
    pub phase: String,
}
impl Meter {
    pub fn open(path: PathBuf) -> Result<Self, String> {
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_extension("eval.lock"))
            .map_err(|_| "Cannot open evaluation ledger lock")?;
        lock.try_lock_exclusive()
            .map_err(|_| "Another evaluation owns the cost ledger")?;
        let rows: Vec<Value> = match fs::read(&path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|_| "Invalid existing cost ledger")?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(_) => return Err("Cannot read cost ledger".into()),
        };
        for row in &rows {
            if row["usd_peak_uncached_upper"]
                .as_f64()
                .is_none_or(|n| !n.is_finite() || n < 0.0)
            {
                return Err("Cost ledger contains an invalid charge".into());
            }
        }
        let start = rows.len();
        Ok(Self {
            path,
            rows,
            start,
            _lock: lock,
            phase: "start".into(),
        })
    }
    fn admit(&self, cfg: &Config, projected: &[f64]) -> Result<(), String> {
        let spent: f64 = self
            .rows
            .iter()
            .map(|r| r["usd_peak_uncached_upper"].as_f64().unwrap())
            .sum();
        if projected.iter().any(|n| !n.is_finite() || *n < 0.0)
            || spent + projected.iter().sum::<f64>() > cfg.max_total_usd
            || self.rows.len().saturating_add(projected.len()) > cfg.max_total_calls
        {
            return Err("Evaluation cumulative cost/call cap reached".into());
        }
        Ok(())
    }
    fn reserve_batch(&mut self, cfg: &Config, projected: &[f64]) -> Result<usize, String> {
        self.admit(cfg, projected)?;
        let id = self.rows.len();
        for amount in projected {
            self.rows.push(json!({"phase":self.phase,"batch_id":id,"batch_width":projected.len(),"shape":{"operation":"reserved"},"finish":"unknown","usd_peak_uncached_upper":amount}));
        }
        self.write()?;
        Ok(id)
    }
    fn write(&self) -> Result<(), String> {
        let mut temp = tempfile::NamedTempFile::new_in(
            self.path
                .parent()
                .ok_or("Ledger needs a parent directory")?,
        )
        .map_err(|_| "Cannot create private ledger replacement")?;
        temp.write_all(&serde_json::to_vec_pretty(&self.rows).map_err(|_| "Cannot encode ledger")?)
            .map_err(|_| "Cannot write ledger")?;
        temp.as_file()
            .sync_all()
            .map_err(|_| "Cannot sync ledger reservation")?;
        temp.persist(&self.path)
            .map_err(|_| "Cannot publish ledger")?;
        #[cfg(unix)]
        File::open(
            self.path
                .parent()
                .ok_or("Ledger needs a parent directory")?,
        )
        .and_then(|dir| dir.sync_all())
        .map_err(|_| "Cannot sync ledger directory")?;
        Ok(())
    }
    pub fn current_rows(&self) -> &[Value] {
        &self.rows[self.start..]
    }
    fn record(
        &mut self,
        cfg: &Config,
        usage: Option<&ModelUsage>,
        reserved: f64,
        batch: (f64, usize, usize, usize),
        shape: Value,
        finish: &str,
    ) -> Result<(), String> {
        let (seconds, batch_id, width, slot) = batch;
        let charge = usage
            .map(|u| cost(cfg, u.input_tokens, u.output_tokens))
            .unwrap_or(reserved);
        let row = self
            .rows
            .get_mut(batch_id + slot)
            .ok_or("Invalid reserved ledger slot")?;
        *row = json!({"phase":self.phase,"batch_id":batch_id,"batch_width":width,"batch_seconds":seconds,"shape":shape,"input_tokens":usage.map(|u|u.input_tokens),"output_tokens":usage.map(|u|u.output_tokens),"usage_reported":usage.is_some(),"finish":finish,"usd_peak_uncached_upper":charge});
        self.write()
    }
}
fn cost(cfg: &Config, input: u64, output: u64) -> f64 {
    (input as f64 * cfg.input_usd_per_million + output as f64 * cfg.output_usd_per_million) / 1e6
}
pub struct Provider {
    inner: DeepSeekProvider,
    meter: Rc<RefCell<Meter>>,
    config: Config,
    chat_calls: Cell<usize>,
    started: Rc<Cell<Instant>>,
}
impl Provider {
    pub fn new(
        inner: DeepSeekProvider,
        meter: Rc<RefCell<Meter>>,
        config: Config,
        started: Rc<Cell<Instant>>,
    ) -> Self {
        Self {
            inner,
            meter,
            config,
            chat_calls: Cell::new(0),
            started,
        }
    }
    fn reserve(&self, r: &ModelRequest, max: u64) -> Result<f64, String> {
        let input = self
            .inner
            .estimate_request(r)?
            .ok_or("Cannot estimate evaluation cost")?
            .tokens;
        Ok(cost(&self.config, input, max))
    }
}
impl ModelProvider for Provider {
    fn model_source(&self) -> Option<atlas_agentic::settings::ModelSource> {
        self.inner.model_source()
    }
    fn model_name(&self) -> Option<&str> {
        self.inner.model_name()
    }
    fn model_limits(&self) -> Result<Option<ModelLimits>, String> {
        self.inner.model_limits()
    }
    fn estimate_request(&self, r: &ModelRequest) -> Result<Option<TokenEstimate>, String> {
        self.inner.estimate_request(r)
    }
    fn is_retryable_error(&self, e: &str) -> bool {
        self.inner.is_retryable_error(e)
    }
    fn is_response_repairable(&self, e: &str) -> bool {
        self.inner.is_response_repairable(e)
    }
    fn complete(&self, _: &ModelRequest) -> Result<String, String> {
        Err("Evaluation does not generate titles".into())
    }
    fn stream_with_usage(
        &self,
        r: &ModelRequest,
        delta: &mut dyn FnMut(&str),
    ) -> Result<ModelResponse, String> {
        self.stream_with_control(r, delta, &|| false)
    }
    fn stream_with_control(
        &self,
        r: &ModelRequest,
        delta: &mut dyn FnMut(&str),
        interrupted: &dyn Fn() -> bool,
    ) -> Result<ModelResponse, String> {
        if interrupted()
            || self.started.get().elapsed().as_secs() >= self.config.case_deadline_seconds
        {
            return Err("Evaluation case deadline reached or interrupted".into());
        }
        if self.chat_calls.get() >= self.config.max_chat_calls_per_case {
            return Err("Evaluation chat-call allowance exhausted".into());
        }
        let reserve = self.reserve(
            r,
            r.max_output_tokens.unwrap_or(self.config.max_output_tokens),
        )?;
        let batch_id = self
            .meter
            .borrow_mut()
            .reserve_batch(&self.config, &[reserve])?;
        self.chat_calls.set(self.chat_calls.get() + 1);
        let started = Instant::now();
        let stop = || {
            interrupted()
                || self.started.get().elapsed().as_secs() >= self.config.case_deadline_seconds
        };
        let response = self.inner.stream_with_control(r, delta, &stop);
        let usage = response.as_ref().ok().and_then(|r| r.usage.as_ref());
        self.meter.borrow_mut().record(&self.config,usage,reserve,(started.elapsed().as_secs_f64(),batch_id,1,0),json!({"operation":"chat","reasoning_bytes":response.as_ref().ok().and_then(|r|r.reasoning.as_ref()).map_or(0,String::len)}),if response.is_ok(){"stop"}else{"error"})?;
        response
    }
    fn summarize(&self, r: &SummaryRequest) -> Result<SummaryResponse, String> {
        self.summarize_with_control(r, &|| false)
    }
    fn summarize_with_control(
        &self,
        r: &SummaryRequest,
        interrupted: &dyn Fn() -> bool,
    ) -> Result<SummaryResponse, String> {
        self.summarize_batch_with_control(std::slice::from_ref(r), interrupted)
            .remove(0)
    }
    fn summarize_batch_with_control(
        &self,
        requests: &[SummaryRequest],
        interrupted: &dyn Fn() -> bool,
    ) -> Vec<Result<SummaryResponse, String>> {
        let stop = || {
            interrupted()
                || self.started.get().elapsed().as_secs() >= self.config.case_deadline_seconds
        };
        if stop() {
            return requests
                .iter()
                .map(|_| Err("Evaluation case deadline reached or interrupted".into()))
                .collect();
        }
        let reserve: Result<Vec<_>, String> = requests
            .iter()
            .map(|r| {
                self.reserve(
                    &ModelRequest {
                        memory_blocks: &[],
                        max_output_tokens: Some(r.max_output_tokens),
                        system_prompt: r.system_prompt,
                        user_prompt: r.content,
                        history: &[],
                        activity_context: None,
                        tools: &[],
                        images: &[],
                        temperature: None,
                        top_p: None,
                    },
                    r.max_output_tokens,
                )
            })
            .collect();
        let reserve = match reserve.and_then(|r| {
            self.meter.borrow().admit(&self.config, &r)?;
            Ok(r)
        }) {
            Ok(r) => r,
            Err(e) => return requests.iter().map(|_| Err(e.clone())).collect(),
        };
        let batch_id = match self
            .meter
            .borrow_mut()
            .reserve_batch(&self.config, &reserve)
        {
            Ok(id) => id,
            Err(e) => return requests.iter().map(|_| Err(e.clone())).collect(),
        };
        let started = Instant::now();
        let replies = self.inner.summarize_batch_with_control(requests, &stop);
        let seconds = started.elapsed().as_secs_f64();
        for (i, (request, reply)) in requests.iter().zip(&replies).enumerate() {
            let query: Value = serde_json::from_str(request.content).unwrap_or(Value::Null);
            let body = reply
                .as_ref()
                .ok()
                .and_then(|r| serde_json::from_str::<Value>(&r.content).ok());
            let shape = json!({"operation":query["operation"],"source_turn_id":query["sourceTurnId"],"request_index":query["requestIndex"],"source_count":query["sources"].as_array().map(Vec::len),"signal":body.as_ref().map(|b|&b["signal"]),"missing_signal":body.as_ref().is_some_and(|b|b.is_object()&&b.get("signal").is_none()),"records_count":body.as_ref().and_then(|b|b["records"].as_array()).map(Vec::len),"invalid_json":reply.is_ok()&&body.is_none()});
            if let Err(e) = self.meter.borrow_mut().record(
                &self.config,
                reply.as_ref().ok().and_then(|r| r.usage.as_ref()),
                reserve[i],
                (seconds, batch_id, requests.len(), i),
                shape,
                reply
                    .as_ref()
                    .map(|r| r.finish_reason.as_str())
                    .unwrap_or("error"),
            ) {
                return requests.iter().map(|_| Err(e.clone())).collect();
            }
        }
        replies
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn expired_case_blocks_chat_and_summary_before_reserving_or_contacting_provider() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg: Config = toml::from_str(include_str!("config.toml")).unwrap();
        cfg.case_deadline_seconds = 1;
        let meter = Rc::new(RefCell::new(
            Meter::open(dir.path().join("ledger.json")).unwrap(),
        ));
        let started = Rc::new(Cell::new(
            Instant::now() - std::time::Duration::from_secs(2),
        ));
        let provider = Provider::new(
            DeepSeekProvider::new(atlas_agentic::models::deepseek::DeepSeekConfig {
                api_key: "fake".into(),
                base_url: "http://127.0.0.1:1".into(),
                model: "fake".into(),
            }),
            meter.clone(),
            cfg,
            started,
        );
        let summary = SummaryRequest {
            system_prompt: "test",
            content: "test",
            max_output_tokens: 1,
        };
        assert!(provider
            .summarize(&summary)
            .err()
            .unwrap()
            .contains("deadline"));
        let request = ModelRequest {
            memory_blocks: &[],
            max_output_tokens: Some(1),
            system_prompt: "test",
            user_prompt: "test",
            history: &[],
            activity_context: None,
            tools: &[],
            images: &[],
            temperature: None,
            top_p: None,
        };
        assert!(provider
            .stream_with_control(&request, &mut |_| {}, &|| false)
            .err()
            .unwrap()
            .contains("deadline"));
        assert!(meter.borrow().current_rows().is_empty());
    }
    #[test]
    fn interrupted_batch_keeps_its_conservative_reservation_after_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("ledger.json");
        let cfg: Config = toml::from_str(include_str!("config.toml")).unwrap();
        {
            let mut meter = Meter::open(p.clone()).unwrap();
            meter.reserve_batch(&cfg, &[0.4, 0.4]).unwrap();
        }
        let meter = Meter::open(p).unwrap();
        assert!(meter.admit(&cfg, &[0.3]).is_err());
        assert_eq!(meter.rows.len(), 2);
    }
    #[test]
    fn whole_outbound_batch_must_fit_both_remaining_caps() {
        let dir = tempfile::tempdir().unwrap();
        let mut meter = Meter::open(dir.path().join("ledger.json")).unwrap();
        let mut cfg: Config = toml::from_str(include_str!("config.toml")).unwrap();
        meter.rows.push(json!({"usd_peak_uncached_upper":0.9}));
        assert!(meter.admit(&cfg, &[0.06, 0.06]).is_err());
        assert!(meter.admit(&cfg, &[0.06]).is_ok());
        cfg.max_total_calls = 2;
        assert!(meter.admit(&cfg, &[0.01, 0.01]).is_err());
        assert_eq!(
            meter.rows.len(),
            1,
            "rejected work must not mutate the ledger"
        );
    }
    #[test]
    fn malformed_ledger_never_resets_spending_to_zero() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("ledger.json");
        fs::write(&p, b"invalid JSON").unwrap();
        assert!(Meter::open(p.clone()).is_err());
        fs::write(&p, b"[{\"usd_peak_uncached_upper\":null}]").unwrap();
        assert!(Meter::open(p).is_err());
    }
}
