//! Read the CLI's Agent SDK initialization catalog without sending a user prompt.
//! The wire protocol is not a stable public API; incompatible replies are discovery errors.
use mu_core::agent_cli::ModelChoice;
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

fn parse(v: &Value) -> Result<Option<Vec<ModelChoice>>, String> {
    let r = &v["response"];
    if v["type"] != "control_response" || r["request_id"] != "muthur-models" {
        return Ok(None);
    }
    if r["subtype"] != "success" {
        return Err("Claude Code rejected model discovery".into());
    }
    let models = r["response"]["models"].as_array().ok_or("Claude Code did not return a model catalog")?;
    let mut choices = Vec::new();
    for m in models {
        let model = m["value"].as_str().ok_or("Claude Code returned a model without an ID")?;
        // The unset setting already represents the provider default.
        if model == "default" { continue; }
        if let Some(index) = choices.iter().position(|c: &ModelChoice| c.model == model) {
            choices.remove(index);
        }
        let efforts = if let Some(levels) = m["supportedEffortLevels"].as_array() {
            Some(levels.iter().map(|v| v.as_str().map(str::to_string).ok_or("Invalid Claude thinking level")).collect::<Result<Vec<_>, _>>()?)
        } else if m["supportsEffort"] == false {
            Some(Vec::new())
        } else { None };
        let display_name = m["displayName"].as_str().map(str::to_string);
        choices.push(ModelChoice { model: model.into(), display_name: display_name.clone(), efforts: efforts.clone() });
        if let Some(id) = m["resolvedModel"].as_str().filter(|id| *id != model && !id.is_empty()) {
            if !choices.iter().any(|c| c.model == id) {
                choices.push(ModelChoice { model: id.into(), display_name, efforts });
            }
        }
    }
    Ok(Some(choices))
}

pub fn discover(program: &str) -> Result<Vec<ModelChoice>, String> {
    let (exe, pre) = mu_core::resolve(program)?;
    let mut child = Command::new(exe).args(pre)
        .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose",
            "--no-session-persistence", "--strict-mcp-config", "--mcp-config", "{\"mcpServers\":{}}",
            "--settings", "{\"disableAllHooks\":true}"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().map_err(|e| format!("Cannot start Claude model discovery: {e}"))?;
    let process = mu_core::process::Process::of(child.id());
    let emitted_stderr = Arc::new(AtomicBool::new(false));
    if let Some(mut stderr) = child.stderr.take() {
        let emitted = Arc::clone(&emitted_stderr);
        std::thread::spawn(move || {
            let mut chunk = [0u8; 1024];
            while let Ok(n) = stderr.read(&mut chunk) {
                if n == 0 { break; }
                emitted.store(true, Ordering::Relaxed);
            }
        });
    }
    let result = (|| {
        let mut input = child.stdin.take().ok_or("Missing Claude discovery input")?;
        let output = child.stdout.take().ok_or("Missing Claude discovery output")?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = (|| {
                for line in BufReader::new(output).lines() {
                    let line = line.map_err(|e| e.to_string())?;
                    if let Ok(v) = serde_json::from_str::<Value>(&line) {
                        if let Some(models) = parse(&v)? { return Ok(models); }
                    }
                }
                Err("Claude Code closed discovery without a catalog".into())
            })();
            let _ = tx.send(result);
        });
        writeln!(input, "{}", serde_json::json!({"type":"control_request","request_id":"muthur-models","request":{"subtype":"initialize"}}))
            .map_err(|e| e.to_string())?;
        // Keep stdin open until the correlated response arrives.
        let result = rx.recv_timeout(Duration::from_secs(20)).map_err(|_| "Claude model discovery timed out".to_string())?;
        if let Some(p) = process { p.kill(); }
        drop(input);
        result
    })();
    // Only this discovery-owned process is terminated, on every exit path.
    if let Some(p) = process { p.kill(); }
    let _ = child.kill();
    let status = child.wait().ok();
    result.map_err(|e: String| {
        // Raw provider stderr may contain private configuration.
        format!("{e} (exit: {}; provider stderr: {})", status.map_or_else(|| "unknown".into(), |s| s.to_string()), if emitted_stderr.load(Ordering::Relaxed) { "present" } else { "none" })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn catalog_ignores_unrelated_messages_and_reports_errors() {
        assert!(parse(&json!({"type":"system"})).unwrap().is_none());
        assert!(parse(&json!({"type":"control_response","response":{"request_id":"other"}})).unwrap().is_none());
        assert!(parse(&json!({"type":"control_response","response":{"request_id":"muthur-models","subtype":"error"}})).is_err());
        assert!(parse(&json!({"type":"control_response","response":{"request_id":"muthur-models","subtype":"success","response":{}}})).is_err());
        assert!(parse(&json!({"type":"control_response","response":{"request_id":"muthur-models","subtype":"success","response":{"models":[]}}})).unwrap().unwrap().is_empty());
    }

    #[test]
    fn explicit_model_metadata_wins_over_resolved_alias() {
        let v = json!({"type":"control_response","response":{"request_id":"muthur-models","subtype":"success","response":{"models":[
            {"value":"opus","resolvedModel":"claude-example","supportedEffortLevels":["high"]},
            {"value":"claude-example","supportedEffortLevels":["medium"]}
        ]}}});
        let models = parse(&v).unwrap().unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[1].model, "claude-example");
        assert_eq!(models[1].efforts, Some(vec!["medium".into()]));
    }

    #[test]
    fn catalog_preserves_aliases_and_unknown_effort() {
        let v = json!({"type":"control_response","response":{"request_id":"muthur-models","subtype":"success","response":{"models":[
            {"value":"default"}, {"value":"opus","displayName":"Opus","supportedEffortLevels":["high"]},
            {"value":"future"}, {"value":"plain","supportsEffort":false}
        ]}}});
        let models = parse(&v).unwrap().unwrap();
        assert_eq!(models.len(), 3);
        assert_eq!(models[0].model, "opus");
        assert_eq!(models[0].efforts, Some(vec!["high".into()]));
        assert_eq!(models[1].efforts, None);
        assert_eq!(models[2].efforts, Some(vec![]));
    }
}
