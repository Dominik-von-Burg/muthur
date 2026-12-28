//! Token usage in a session's `events.jsonl`: one `session.usage_record` for each answer of a model, also those of its subagents.
use mu_core::agent_cli::{MessageUsage, UsageLine};
use mu_core::usage::Tokens;
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// (tokens in the context after the last answer, the most the model takes), from the end of a log. MUTHUR's session has no subagents,
/// so every answer in it is its own.
pub fn context(log: &Path) -> Option<(u64, Option<u64>)> {
    let mut f = std::fs::File::open(log).ok()?;
    let start = f.metadata().ok()?.len().saturating_sub(TAIL);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut end = vec![];
    f.read_to_end(&mut end).ok()?;
    String::from_utf8_lossy(&end).lines().rev().find_map(|l| {
        let v: Value = serde_json::from_str(l).ok().filter(|v: &Value| v["type"] == "session.usage_record")?;
        let u = &v["data"]["usage"];
        Some((u["inputTokens"].as_u64()? + u["outputTokens"].as_u64().unwrap_or(0), u["maxPromptTokens"].as_u64()))
    })
}

/// The last answer stands before the output of the tools it called, which can be long.
const TAIL: u64 = 2 * 1024 * 1024;

pub fn line(text: &str) -> Option<UsageLine> {
    let v: Value = serde_json::from_str(text).ok()?;
    let usage = (v["type"] == "session.usage_record").then(|| {
        let u = &v["data"]["usage"];
        let n = |k: &str| u[k].as_u64().unwrap_or(0);
        let (read, written) = (n("cacheReadTokens"), n("cacheWriteTokens"));
        MessageUsage {
            id: u["accounting"]["usageId"].as_str().map(String::from),
            model: u["model"].as_str().unwrap_or("unknown").into(),
            // Copilot counts what the cache read and wrote as input too
            tokens: Tokens { input: n("inputTokens").saturating_sub(read + written), output: n("outputTokens"), cache_read: read, cache_write_5m: written, requests: 1, ..Default::default() },
        }
    });
    Some(UsageLine { at: v["timestamp"].as_str().unwrap_or("").into(), usage })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_context_is_that_of_the_last_answer() {
        let log = std::env::temp_dir().join(format!("mu-copilot-context-{}.jsonl", std::process::id()));
        let answer = |n: u64| format!("{{\"type\":\"session.usage_record\",\"data\":{{\"usage\":{{\"inputTokens\":{n},\"outputTokens\":7,\"cacheReadTokens\":40,\"maxPromptTokens\":128000}}}}}}\n");
        std::fs::write(&log, format!("{}{}{{\"type\":\"user.message\"}}\n{{half", answer(100), answer(300))).unwrap();
        assert_eq!(context(&log), Some((307, Some(128000))));
        std::fs::remove_file(&log).unwrap();
        assert_eq!(context(&log), None);
    }

    #[test]
    fn cached_input_is_counted_once() {
        let l = line(r#"{"type":"session.usage_record","timestamp":"2026-12-26T10:00:00Z","data":{"usage":{"accounting":{"usageId":"u1"},"model":"m","inputTokens":100,"outputTokens":7,"cacheReadTokens":40,"cacheWriteTokens":10}}}"#).unwrap();
        let u = l.usage.unwrap();
        assert_eq!(
            (l.at.as_str(), u.id.as_deref(), u.tokens),
            ("2026-12-26T10:00:00Z", Some("u1"), Tokens { input: 50, output: 7, cache_read: 40, cache_write_5m: 10, requests: 1, ..Default::default() })
        );
        assert_eq!(line(r#"{"type":"user.message","timestamp":"t"}"#), Some(UsageLine { at: "t".into(), usage: None }));
    }
}
