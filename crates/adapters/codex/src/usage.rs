//! Codex's log of a session (`rollout-<time>-<id>.jsonl`): where it is, and the token usage in it. Codex does not promise the format
//! of this file; a line that is no record of usage is only its time.
use mu_core::agent_cli::{MessageUsage, UsageLine};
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

/// (tokens, window) of the session's context after its last answer.
pub fn context(log: &Path) -> Option<(u64, Option<u64>)> {
    let text = std::fs::read_to_string(log).ok()?;
    text.lines().rev().filter(|l| l.contains("\"token_count\"")).find_map(|l| {
        let info = &serde_json::from_str::<Value>(l).ok()?["payload"]["info"];
        Some((info["last_token_usage"]["total_tokens"].as_u64()?, info["model_context_window"].as_u64()))
    })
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
        assert_eq!(context(&log), Some((300, Some(475_000))));
        std::fs::write(&log, "").unwrap();
        assert_eq!(context(&log), None);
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
