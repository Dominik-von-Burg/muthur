//! Token usage in Claude Code's transcripts.
use mu_core::agent_cli::{MessageUsage, UsageLine};
use mu_core::usage::Tokens;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The transcript, then its subagents' (`<session>/subagents/agent-*.jsonl`).
pub fn logs(main: &Path) -> Vec<PathBuf> {
    let mut out = vec![main.to_path_buf()];
    for e in std::fs::read_dir(main.with_extension("").join("subagents")).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("agent-") && name.ends_with(".jsonl") {
            out.push(e.path());
        }
    }
    out
}

pub fn line(text: &str) -> Option<UsageLine> {
    let v: Value = serde_json::from_str(text).ok()?;
    Some(UsageLine { at: v["timestamp"].as_str().unwrap_or("").into(), usage: message(&v) })
}

/// Assistant messages with usage only (synthetic ones left out).
fn message(v: &Value) -> Option<MessageUsage> {
    let (m, u) = (&v["message"], &v["message"]["usage"]);
    if v["type"] != "assistant" || !u.is_object() {
        return None;
    }
    let model = m["model"].as_str().unwrap_or("unknown");
    if model == "<synthetic>" {
        return None;
    }
    let n = |k: &str| u[k].as_u64().unwrap_or(0);
    let (w5, w1) = (u["cache_creation"]["ephemeral_5m_input_tokens"].as_u64(), u["cache_creation"]["ephemeral_1h_input_tokens"].as_u64());
    let total = n("cache_creation_input_tokens");
    // what the split does not cover was written for 5 minutes
    let w1 = w1.unwrap_or(0);
    let w5 = w5.unwrap_or(0) + total.saturating_sub(w5.unwrap_or(0) + w1);
    let tokens = Tokens { input: n("input_tokens"), output: n("output_tokens"), cache_read: n("cache_read_input_tokens"), cache_write_5m: w5, cache_write_1h: w1, requests: 1 };
    Some(MessageUsage { id: m["id"].as_str().map(String::from), model: model.into(), tokens })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subagent_files_belong_to_the_session() {
        let d = std::env::temp_dir().join(format!("mu-usage-logs-{}", std::process::id()));
        std::fs::create_dir_all(d.join("s1").join("subagents")).unwrap();
        std::fs::write(d.join("s1.jsonl"), "").unwrap();
        std::fs::write(d.join("s1").join("subagents").join("agent-a.jsonl"), "").unwrap();
        std::fs::write(d.join("s1").join("subagents").join("notes.txt"), "").unwrap();
        assert_eq!(logs(&d.join("s1.jsonl")), [d.join("s1.jsonl"), d.join("s1").join("subagents").join("agent-a.jsonl")]);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn cache_writes_without_a_split_count_as_short() {
        let l = line(r#"{"type":"assistant","message":{"model":"m","usage":{"cache_creation_input_tokens":50}}}"#).unwrap();
        assert_eq!(l.usage.unwrap().tokens, Tokens { cache_write_5m: 50, requests: 1, ..Default::default() });
        assert_eq!((line("{\"half"), line("{}")), (None, Some(UsageLine::default())));
    }
}
