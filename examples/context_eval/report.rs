use serde_json::{json, Value};
fn rows<'a>(report: &'a Value, key: &str) -> Vec<&'a Value> {
    report[key].as_array().into_iter().flatten().collect()
}
fn sum_int(rows: &[&Value], key: &str) -> u64 {
    rows.iter().filter_map(|r| r[key].as_u64()).sum()
}
fn sum_float(rows: &[&Value], key: &str) -> f64 {
    rows.iter().filter_map(|r| r[key].as_f64()).sum()
}
pub fn summary(report: &Value) -> Value {
    let replay = rows(report, "replay");
    let requests = rows(report, "requests");
    let continuation = rows(report, "continuation");
    let mut result = json!({"recall":{"cases":replay.len(),"completed":replay.iter().filter(|r|r["error"].is_null()).count(),"correct":sum_int(&replay,"score"),"total":sum_int(&replay,"total"),"compact_seconds":sum_float(&replay,"compact_seconds")},"continuation":{},"usage":{"api_requests":requests.len(),"input_tokens":sum_int(&requests,"input_tokens"),"output_tokens":sum_int(&requests,"output_tokens"),"usd_peak_uncached_upper":sum_float(&requests,"usd_peak_uncached_upper"),"unknown_usage_requests":requests.iter().filter(|r|r["usage_reported"]!=true).count(),"missing_generation_signals":requests.iter().filter(|r|r["shape"]["operation"]=="compact_records"&&r["shape"]["missing_signal"]==true).count(),"returned_reasoning_bytes":requests.iter().filter_map(|r|r["shape"]["reasoning_bytes"].as_u64()).sum::<u64>()}});
    for arm in ["raw", "compacted"] {
        let rows = continuation
            .iter()
            .copied()
            .filter(|r| r["arm"] == arm)
            .collect::<Vec<_>>();
        result["continuation"][arm] = json!({"cases":rows.len(),"completed":rows.iter().filter(|r|r["passed"]==true).count(),"executable_checks_passed":rows.iter().filter(|r|r["tests_passed"]==true).count(),"repeated_initialization_attempts":sum_int(&rows,"repeated_completed_action_attempts"),"seconds":sum_float(&rows,"seconds"),"compact_seconds":sum_float(&rows,"compact_seconds")});
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn summary_keeps_failed_cases_and_separates_code_pass_from_task_completion() {
        let report = json!({"replay":[{"score":0,"total":7,"error":"context full"},{"score":5,"total":7,"error":null}],"continuation":[{"arm":"compacted","passed":false,"tests_passed":true,"error":"chat cap","repeated_completed_action_attempts":0}],"requests":[{"input_tokens":10,"output_tokens":2,"usd_peak_uncached_upper":0.1,"usage_reported":true,"shape":{"operation":"compact_records","missing_signal":true}}]});
        let s = summary(&report);
        assert_eq!(s["recall"]["correct"], 5);
        assert_eq!(s["recall"]["total"], 14);
        assert_eq!(s["recall"]["completed"], 1);
        assert_eq!(s["continuation"]["compacted"]["completed"], 0);
        assert_eq!(
            s["continuation"]["compacted"]["executable_checks_passed"],
            1
        );
        assert_eq!(s["usage"]["missing_generation_signals"], 1);
    }
}
