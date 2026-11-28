//! Runtime-owned inference retry policy. This never retries a tool or external action.
use serde::Deserialize;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetryPolicy {
    pub max_retries: usize,
    pub initial_delay_ms: u64,
    pub max_delay_ms: u64,
    pub jitter_percent: u64,
}
impl Default for RetryPolicy {
    fn default() -> Self {
        toml::from_str(include_str!("../../config/model-retry.toml"))
            .expect("bundled inference retry policy")
    }
}
impl RetryPolicy {
    pub(crate) fn wait(&self, retry: usize, interrupted: &dyn Fn() -> bool) -> Result<(), String> {
        let delay = self
            .initial_delay_ms
            .saturating_mul(
                1u64.checked_shl(retry.saturating_sub(1).min(63) as u32)
                    .unwrap_or(u64::MAX),
            )
            .min(self.max_delay_ms);
        let spread = delay.saturating_mul(self.jitter_percent.min(100)) / 100;
        let random = uuid::Uuid::new_v4().as_u128() as u64;
        let jitter = if spread == 0 {
            0
        } else {
            random % spread.saturating_add(1)
        };
        let deadline = Instant::now()
            + Duration::from_millis(delay.saturating_add(jitter).min(self.max_delay_ms));
        loop {
            if interrupted() {
                return Err("Inference retry interrupted".into());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(());
            }
            std::thread::sleep(remaining.min(Duration::from_millis(25)));
        }
    }
}
const TRANSIENT: &str = "Transient provider failure: ";
pub(crate) fn is_transient(error: &str) -> bool {
    error.starts_with(TRANSIENT)
}
pub(super) fn http_error(provider: &str, operation: &str, status: reqwest::StatusCode) -> String {
    let prefix = if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        TRANSIENT
    } else {
        ""
    };
    format!("{prefix}{provider} {operation} returned HTTP {status}")
}
pub(super) fn transport_error(provider: &str, operation: &str, error: &reqwest::Error) -> String {
    let prefix = if !error.is_builder()
        && (error.is_timeout()
            || error.is_connect()
            || error.is_request()
            || error.is_body()
            || error.is_decode())
    {
        TRANSIENT
    } else {
        ""
    };
    format!("{prefix}{provider} {operation} failed; check connection and endpoint")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn backoff_is_interruptible_before_sleeping() {
        let policy = RetryPolicy {
            max_retries: 5,
            initial_delay_ms: 8000,
            max_delay_ms: 8000,
            jitter_percent: 25,
        };
        let started = Instant::now();
        assert!(policy.wait(1, &|| true).is_err());
        assert!(started.elapsed() < Duration::from_millis(100));
    }
    #[test]
    fn adapters_classify_only_temporary_http_failures() {
        for code in [429, 500, 502, 503, 504] {
            assert!(is_transient(&http_error(
                "fake",
                "request",
                reqwest::StatusCode::from_u16(code).unwrap()
            )));
        }
        for code in [400, 401, 403, 404, 422] {
            assert!(!is_transient(&http_error(
                "fake",
                "request",
                reqwest::StatusCode::from_u16(code).unwrap()
            )));
        }
    }
}
