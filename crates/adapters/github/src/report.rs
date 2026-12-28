//! The JSON of `gh pr view --json ...` in MUTHUR's terms.
use mu_core::code_host::{Checks, PrState};
use serde_json::Value;

pub fn state(v: &Value) -> Option<PrState> {
    match v["state"].as_str()? {
        "OPEN" => Some(PrState::Open),
        "MERGED" => Some(PrState::Merged),
        "CLOSED" => Some(PrState::Closed),
        _ => None,
    }
}

/// Count `statusCheckRollup` entries (check runs and commit statuses) as passed / failed / pending.
pub fn checks(rollup: &Value) -> Checks {
    let mut c = Checks::default();
    for e in rollup.as_array().into_iter().flatten() {
        let name = e["name"].as_str().or(e["context"].as_str()).unwrap_or("?").to_string();
        let result = e["conclusion"].as_str().filter(|s| !s.is_empty()).or(e["state"].as_str()).unwrap_or("");
        match result {
            "SUCCESS" | "NEUTRAL" | "SKIPPED" => c.passed += 1,
            "FAILURE" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE" | "ERROR" => c.failed.push(name),
            _ => c.pending.push(name),
        }
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn checks_summary() {
        let r = json!([{"name": "build", "conclusion": "SUCCESS"}, {"name": "lint", "conclusion": "FAILURE"}, {"name": "slow", "conclusion": "", "status": "IN_PROGRESS"},
                       {"context": "ci/x", "state": "PENDING"}, {"name": "skipped", "conclusion": "SKIPPED"}]);
        let c = checks(&r);
        assert_eq!((c.passed, c.failed.as_slice(), c.pending.as_slice()), (2, &["lint".to_string()][..], &["slow".to_string(), "ci/x".to_string()][..]));
        assert_eq!(checks(&Value::Null), Checks::default());
    }
}
