//! Codex's log of a session (`rollout-<time>-<id>.jsonl`): where it is, and the token usage in it. Codex does not promise the format
//! of this file; a line that is no record of usage is only its time.
use mu_core::agent_cli::{MessageUsage, StatusLine, UsageLine};
use mu_core::limits::{Plan, Used, SESSION_SECS, WEEK_SECS};
use mu_core::usage::Tokens;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// One `token_usage_record` for each answer of a model.
pub fn line(text: &str) -> Option<UsageLine> {
    let v: Value = serde_json::from_str(text).ok()?;
    let p = &v["payload"];
    let usage = (v["type"] == "token_usage_record").then(|| {
        let n = |k: &str| p["usage"][k].as_u64().unwrap_or(0);
        let (read, written) = (n("cached_input_tokens"), n("cache_write_input_tokens"));
        MessageUsage {
            id: p["response_id"].as_str().map(String::from),
            model: p["model"].as_str().unwrap_or("unknown").into(),
            // Codex counts what the cache read and wrote as input too
            tokens: Tokens { input: n("input_tokens").saturating_sub(read + written), output: n("output_tokens"), cache_read: read, cache_write_5m: written, requests: 1, ..Default::default() },
        }
    });
    Some(UsageLine { at: v["timestamp"].as_str().unwrap_or("").into(), usage })
}

/// Latest context and account limit snapshots, which Codex can report in separate events.
pub fn status(log: &Path) -> StatusLine {
    let mut status = StatusLine::default();
    let Ok(text) = std::fs::read_to_string(log) else { return status };
    for line in text.lines().rev().filter(|l| l.contains("\"token_count\"")) {
        let Ok(event) = serde_json::from_str::<Value>(line) else { continue };
        let payload = &event["payload"];
        if event["type"] != "event_msg" || payload["type"] != "token_count" {
            continue;
        }
        let info = &payload["info"];
        if status.tokens.is_none() {
            status.tokens = info["last_token_usage"]["total_tokens"].as_u64();
            status.window = info["model_context_window"].as_u64();
        }
        let limits = &payload["rate_limits"];
        if status.plan.is_none() && limits.is_object() && (limits["limit_id"].is_null() || limits["limit_id"] == "codex") {
            let used = |minutes| {
                [&limits["primary"], &limits["secondary"]].into_iter().find_map(|w| {
                    (w["window_minutes"].as_i64()? == minutes).then_some(Used {
                        percent: w["used_percent"].as_f64()?,
                        resets_at: w["resets_at"].as_i64(),
                    })
                })
            };
            status.plan = Some(Plan { session: used(SESSION_SECS / 60), week: used(WEEK_SECS / 60) });
        }
        if status.tokens.is_some() && status.plan.is_some() {
            break;
        }
    }
    status
}

/// The log of `session` below `<home>/sessions/<year>/<month>/<day>`, the newest folders first.
pub fn log_file(home: &Path, session: &str) -> Option<PathBuf> {
    fn find(dir: &Path, end: &str, depth: u8) -> Option<PathBuf> {
        let mut all: Vec<PathBuf> = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).collect();
        all.sort();
        all.into_iter().rev().find_map(|p| if depth > 0 { find(&p, end, depth - 1) } else { p.to_str().is_some_and(|n| n.ends_with(end)).then_some(p) })
    }
    if session.is_empty() {
        return None;
    }
    find(&home.join("sessions"), &format!("-{session}.jsonl"), 3)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cached_input_is_counted_once() {
        let l = line(r#"{"timestamp":"2026-12-27T14:46:35.104Z","type":"token_usage_record","payload":{"response_id":"r1","model":"m","usage":{"input_tokens":100,"cached_input_tokens":40,"cache_write_input_tokens":10,"output_tokens":7,"reasoning_output_tokens":2,"total_tokens":107},"turn_token_usage":{"input_tokens":900}}}"#).unwrap();
        let u = l.usage.unwrap();
        assert_eq!((l.at.as_str(), u.id.as_deref(), u.model.as_str()), ("2026-12-27T14:46:35.104Z", Some("r1"), "m"));
        assert_eq!(u.tokens, Tokens { input: 50, output: 7, cache_read: 40, cache_write_5m: 10, requests: 1, ..Default::default() });
        // the sums that Codex writes besides would count everything twice
        assert_eq!(line(r#"{"type":"event_msg","timestamp":"t","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100}}}}"#), Some(UsageLine { at: "t".into(), usage: None }));
    }

    #[test]
    fn the_context_is_that_of_the_last_answer() {
        let log = std::env::temp_dir().join(format!("mu-codex-context-{}.jsonl", std::process::id()));
        let answer = |all: u64, last: u64| json!({"type": "event_msg", "payload": {"type": "token_count", "info": {"total_token_usage": {"total_tokens": all}, "last_token_usage": {"total_tokens": last}, "model_context_window": 475000}}});
        let limits = json!({"type": "event_msg", "payload": {"type": "token_count", "info": null}});
        std::fs::write(&log, format!("{}\n{}\n{limits}\n{{half \"token_count\"", answer(100, 100), answer(400, 300))).unwrap();
        assert_eq!(status(&log), StatusLine { tokens: Some(300), window: Some(475_000), plan: None });
        std::fs::write(&log, "").unwrap();
        assert_eq!(status(&log), StatusLine::default());
        std::fs::remove_file(&log).unwrap();
    }

    #[test]
    fn plan_usage_uses_the_latest_account_snapshot() {
        use std::io::Write;
        let log = std::env::temp_dir().join(format!("mu-codex-plan-{}.jsonl", std::process::id()));
        let mut file = std::fs::File::create(&log).unwrap();
        let mut count = |limits: Value| {
            writeln!(file, "{}", json!({"type": "event_msg", "payload": {"type": "token_count", "info": null, "rate_limits": limits}})).unwrap();
        };
        let window = |minutes, percent, reset| json!({"window_minutes": minutes, "used_percent": percent, "resets_at": reset});
        count(json!({"limit_id": "codex", "primary": window(10080, 17.0, Some(200)), "secondary": window(300, 56.5, Some(100))}));
        count(json!({"limit_id": "model-only", "primary": window(300, 99.0, Some(100))}));
        count(Value::Null);
        assert_eq!(status(&log).plan, Some(Plan {
            session: Some(Used { percent: 56.5, resets_at: Some(100) }),
            week: Some(Used { percent: 17.0, resets_at: Some(200) }),
        }));
        count(json!({"primary": window(10080, 20.0, None), "secondary": null}));
        assert_eq!(status(&log).plan, Some(Plan { session: None, week: Some(Used { percent: 20.0, resets_at: None }) }));
        count(json!({"limit_id": "codex", "primary": null, "secondary": null}));
        assert_eq!(status(&log).plan, Some(Plan::default()));
        drop(file);
        std::fs::remove_file(&log).unwrap();
    }

    #[test]
    fn a_log_is_found_by_its_session() {
        let home = std::env::temp_dir().join(format!("mu-codex-logs-{}", std::process::id()));
        for (day, id) in [("2026/12/26", "a-1"), ("2026/12/27", "b-1")] {
            let d = home.join("sessions").join(day);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(format!("rollout-x-{id}.jsonl")), "").unwrap();
        }
        assert!(log_file(&home, "a-1").unwrap().ends_with("2026/12/26/rollout-x-a-1.jsonl"));
        assert!(log_file(&home, "c-1").is_none() && log_file(&home, "").is_none());
        std::fs::remove_dir_all(&home).ok();
    }
}
