use crate::cmd;
use crate::refuse;
use crate::status::{self, lock, state_dir};
use crate::store;
use jiff::civil::Date;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

const KINDS: [&str; 4] = ["decision", "correction", "pr-review", "misrouted-escalation"];
const STATUSES: [&str; 4] = ["open", "proposed", "applied", "dismissed"];

/// state/learnings.jsonl, as it is saved.
fn read(path: &Path) -> Result<Arc<String>, String> {
    store::read(path, |t| Ok(t.unwrap_or_default().to_string()))
}

/// Number of entries per status (open, proposed, applied, dismissed), for the check-in.
pub fn counts(home: &Path) -> Result<Value, String> {
    let text = read(&state_dir(home).join("learnings.jsonl"))?;
    let all = entries(&text);
    Ok(Value::Object(STATUSES.iter().map(|s| (s.to_string(), json!(all.iter().filter(|e| e["status"] == *s).count()))).collect()))
}

fn entries(text: &str) -> Vec<Value> {
    text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|v| v.is_object()).collect()
}

fn req<'a>(v: &'a Option<String>, k: &str) -> Result<&'a str, String> {
    v.as_deref().filter(|v| !v.trim().is_empty()).ok_or_else(|| refuse(format!("{k} is required - run mu learn --help")))
}

/// Append one entry (id L-YYYYMMDD-NNN) to state/learnings.jsonl under the lock.
fn add(home: &Path, local_date: &str, c: &cmd::LearnAdd) -> Result<Value, String> {
    let project = req(&c.project, "--project")?;
    let source = req(&c.source, "--source")?;
    let kind = req(&c.kind, "--kind")?;
    let (said, rule) = (req(&c.said, "--said")?, req(&c.rule, "--rule")?);
    if !KINDS.contains(&kind) {
        return Err(refuse(format!("--kind must be one of {}", KINDS.join("|"))));
    }
    let scope = match c.scope.as_deref() {
        Some(s) if ["mu", "project"].contains(&s) => s,
        Some(_) => return Err(refuse("--scope must be mu or project")),
        None if project == "mu" => "mu",
        None => "project",
    };
    let dir = state_dir(home);
    let _lock = lock(&dir, "learnings")?;
    let path = dir.join("learnings.jsonl");
    let text = read(&path)?;
    let prefix = format!("L-{}-", local_date.replace('-', ""));
    let seq = entries(&text).iter().filter_map(|x| x["id"].as_str()?.strip_prefix(&prefix)?.parse::<u32>().ok()).max().unwrap_or(0) + 1;
    let flat = |s: &str| s.replace(['\r', '\n'], " ");
    let entry = json!({"id": format!("{prefix}{seq:03}"), "date": local_date, "project": project, "source": source, "kind": kind,
        "said": flat(said), "rule": flat(rule), "scope_guess": scope, "status": "open", "ref": Value::Null});
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut line = String::new();
    if !text.is_empty() && !text.ends_with('\n') {
        line.push_str(eol);
    }
    line += &entry.to_string();
    line.push_str(eol);
    let new = format!("{text}{line}");
    store::save(&path, new.clone(), new.as_bytes())?;
    Ok(entry)
}

fn list(home: &Path, c: &cmd::LearnList) -> Result<Value, String> {
    let status = c.status.as_deref();
    if status.is_some_and(|s| !STATUSES.contains(&s)) {
        return Err(refuse(format!("--status must be one of {}", STATUSES.join("|"))));
    }
    let since = c.since.as_deref().map(|s| s.parse::<Date>().map(|d| d.to_string()).map_err(|_| refuse("--since must be YYYY-MM-DD"))).transpose()?;
    let text = read(&state_dir(home).join("learnings.jsonl"))?;
    let out: Vec<Value> = entries(&text)
        .into_iter()
        .filter(|e| status.is_none_or(|s| e["status"] == s))
        .filter(|e| c.project.as_deref().is_none_or(|p| e["project"] == p))
        .filter(|e| since.as_deref().is_none_or(|s| e["date"].as_str().is_some_and(|d| d.get(..10).unwrap_or(d) >= s)))
        .collect();
    Ok(Value::Array(out))
}

/// Status change guard: leaving `proposed` for `open`, or re-proposing, needs --force.
fn check_transition(from: &str, to: &str, force: bool) -> Result<(), String> {
    match (from, to) {
        ("proposed", "open") if !force => Err(refuse("entry is proposed; moving it back to open needs --force (normally set applied or dismissed)")),
        ("proposed", "proposed") if !force => Err(refuse("entry is already proposed; re-proposing needs --force")),
        _ => Ok(()),
    }
}

/// Replace the line of entry `id`, keeping every line's own ending; other lines byte for byte.
fn rewrite_entry(text: &str, id: &str, f: impl FnOnce(&mut Value) -> Result<(), String>) -> Result<Option<(String, Value)>, String> {
    let mut out = String::with_capacity(text.len() + 64);
    let mut f = Some(f);
    let mut found = None;
    for seg in text.split_inclusive('\n') {
        let body = seg.trim_end_matches(['\r', '\n']);
        let ending = &seg[body.len()..];
        if found.is_none() {
            if let Ok(mut v) = serde_json::from_str::<Value>(body) {
                if v["id"] == id {
                    if let Some(f) = f.take() {
                        f(&mut v)?;
                    }
                    out += &v.to_string();
                    out += ending;
                    found = Some(v);
                    continue;
                }
            }
        }
        out += seg;
    }
    Ok(found.map(|v| (out, v)))
}

fn set(home: &Path, c: &cmd::LearnSet) -> Result<Value, String> {
    let id = c.id.as_deref().ok_or_else(|| refuse("missing <id> - run mu learn --help"))?;
    let status = c.status.as_deref();
    if status.is_some_and(|s| !STATUSES.contains(&s)) {
        return Err(refuse(format!("--status must be one of {}", STATUSES.join("|"))));
    }
    let rule = c.rule.as_deref().map(|r| r.replace(['\r', '\n'], " "));
    if rule.as_deref().is_some_and(|r| r.trim().is_empty()) {
        return Err(refuse("--rule must not be empty"));
    }
    if status.is_none() && rule.is_none() && c.reference.is_none() {
        return Err(refuse("nothing to change: give --status, --rule or --ref - run mu learn --help"));
    }
    let dir = state_dir(home);
    let _lock = lock(&dir, "learnings")?;
    let path = dir.join("learnings.jsonl");
    let text = read(&path)?;
    let (out, entry) = rewrite_entry(&text, id, |v| {
        if let Some(r) = &rule {
            v["rule"] = json!(r);
        }
        if let Some(status) = status {
            check_transition(v["status"].as_str().unwrap_or(""), status, c.force)?;
            v["status"] = json!(status);
        }
        if let Some(r) = &c.reference {
            v["ref"] = json!(r);
        }
        Ok(())
    })?
    .ok_or_else(|| format!("no learning with id {id}"))?;
    store::save(&path, out.clone(), out.as_bytes())?;
    Ok(entry)
}

/// `mu learn add|list|set`: log of the user's answers and corrections.
pub fn run_add(c: &cmd::LearnAdd) -> Result<Value, String> {
    let ctx = status::load()?;
    add(&ctx.home, &ctx.now.to_zoned(ctx.local.clone()).date().to_string(), c)
}

pub fn run_list(c: &cmd::LearnList) -> Result<Value, String> {
    list(&status::load()?.home, c)
}

pub fn run_set(c: &cmd::LearnSet) -> Result<Value, String> {
    set(&status::load()?.home, c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn set_keeps_line_endings() {
        let text = "{\"id\":\"A\",\"status\":\"open\"}\r\n{\"id\":\"B\",\"status\":\"open\"}\r\nnot json\n{\"id\":\"C\",\"status\":\"open\"}";
        let (out, v) = rewrite_entry(text, "B", |v| {
            v["status"] = json!("proposed");
            Ok(())
        })
        .unwrap()
        .unwrap();
        assert_eq!(v["status"], "proposed");
        assert_eq!(out, "{\"id\":\"A\",\"status\":\"open\"}\r\n{\"id\":\"B\",\"status\":\"proposed\"}\r\nnot json\n{\"id\":\"C\",\"status\":\"open\"}");
        assert!(rewrite_entry(text, "Z", |_| Ok(())).unwrap().is_none());
    }

    #[test]
    fn proposed_guard() {
        assert!(check_transition("proposed", "open", false).is_err());
        assert!(check_transition("proposed", "proposed", false).is_err());
        assert!(check_transition("proposed", "open", true).is_ok());
        assert!(check_transition("proposed", "applied", false).is_ok());
        assert!(check_transition("proposed", "dismissed", false).is_ok());
        assert!(check_transition("open", "proposed", false).is_ok());
    }

    fn tmp_home(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("mu-learn-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn opts<T: TryFrom<cmd::Request, Error: std::fmt::Debug>>(a: &[&str]) -> T {
        cmd::parse(a).unwrap().try_into().unwrap()
    }

    #[test]
    fn add_then_set_rule_and_status() {
        let home = tmp_home("set");
        let new = opts(&["learn", "add", "--project", "web", "--source", "web-q1", "--kind", "decision", "--said", "option B\nx", "--rule", "Do X"]);
        let v = add(&home, "2026-12-16", &new).unwrap();
        assert_eq!((v["id"].as_str(), v["status"].as_str(), v["said"].as_str()), (Some("L-20261216-001"), Some("open"), Some("option B x")));
        assert_eq!(add(&home, "2026-12-16", &new).unwrap()["id"], "L-20261216-002");
        let id = "L-20261216-001";
        assert!(set(&home, &opts(&["learn", "set", id])).is_err());
        let v = set(&home, &opts(&["learn", "set", id, "--rule", "Do Y"])).unwrap();
        assert_eq!((v["rule"].as_str(), v["status"].as_str()), (Some("Do Y"), Some("open")));
        let v = set(&home, &opts(&["learn", "set", "L-20261216-002", "--status", "dismissed"])).unwrap();
        assert_eq!(v["status"], "dismissed");
        assert_eq!(list(&home, &opts(&["learn", "list", "--status", "open"])).unwrap().as_array().unwrap().len(), 1);
        let _ = fs::remove_dir_all(&home);
    }
}
