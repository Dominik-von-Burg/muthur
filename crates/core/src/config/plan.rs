//! The parsed document: applying a change to it and checking the result.
use super::keys::{Op, Scope, Target, DEFAULT_CONTEXT_HARD_LIMIT, DEFAULT_CONTEXT_LIMIT};
use crate::agents::norm_path;
use crate::refuse;
use serde_json::{json, Map, Value};

fn section_map<'a>(root: &'a mut Map<String, Value>, name: &str) -> Result<&'a mut Map<String, Value>, String> {
    let e = root.entry(name).or_insert(Value::Null);
    if e.is_null() {
        *e = json!({});
    }
    e.as_object_mut().ok_or_else(|| refuse(format!("{name} in projects.yaml is not a mapping - close MUTHUR, fix it by hand and start again")))
}

pub(super) fn apply(cfg: &mut Value, t: &Target, op: &Op) -> Result<(), String> {
    let root = cfg.as_object_mut().unwrap();
    let map: &mut Map<String, Value> = match &t.scope {
        Scope::Top => root,
        Scope::Section(s) => section_map(root, s)?,
        Scope::Project(id) => project_map(root, id)?,
        Scope::Provider(project, id) => {
            let holder = match project {
                Some(p) => project_map(root, p)?,
                None => root,
            };
            section_map(section_map(holder, "providers")?, id)?
        }
    };
    let k = t.key.as_str();
    let not_set = || refuse(format!("{} is not set - nothing to {}", t.shown, op.name()));
    match op {
        Op::Set(v) => {
            map.insert(k.into(), v.clone());
        }
        Op::Unset => {
            if !map.contains_key(k) {
                return Err(not_set());
            }
            // `remove` would move the last key into the gap
            map.retain(|x, _| x != k);
        }
        Op::Add(v) => {
            let a = map.entry(k).or_insert_with(|| json!([]));
            if a.is_null() {
                *a = json!([]);
            }
            let a = a.as_array_mut().ok_or_else(|| refuse(format!("{} is not a list in projects.yaml - close MUTHUR, fix it by hand and start again", t.shown)))?;
            if a.contains(v) {
                return Err(refuse(format!("{} already has {v}", t.shown)));
            }
            a.push(v.clone());
        }
        Op::Remove(v) => {
            let a = map.get_mut(k).and_then(Value::as_array_mut).ok_or_else(not_set)?;
            let n = a.len();
            a.retain(|x| x != v);
            if a.len() == n {
                return Err(refuse(format!("{} has no entry {v} - mu config get {} lists them", t.shown, t.shown)));
            }
            if a.is_empty() {
                map.retain(|x, _| x != k);
            }
        }
    }
    if let Scope::Provider(project, id) = &t.scope {
        let holder = match project {
            Some(p) => project_map(root, p)?,
            None => root,
        };
        drop_empty(section_map(holder, "providers")?, id);
        drop_empty(holder, "providers");
    }
    Ok(())
}

fn drop_empty(map: &mut Map<String, Value>, key: &str) {
    if map.get(key).and_then(Value::as_object).is_some_and(Map::is_empty) {
        map.retain(|k, _| k != key);
    }
}

fn project_map<'a>(root: &'a mut Map<String, Value>, id: &str) -> Result<&'a mut Map<String, Value>, String> {
    let missing = unknown_project(id, root.get("projects").unwrap_or(&Value::Null));
    let entries = root.get_mut("projects").and_then(Value::as_array_mut);
    entries.and_then(|a| a.iter_mut().find(|p| p["id"] == *id)).and_then(Value::as_object_mut).ok_or(missing)
}

/// Checks that need the whole document.
pub(super) fn check_cross(old: &Value, new: &Value, t: &Target) -> Result<(), String> {
    crate::provider::check_needs(old, new)?;
    let limit = |k: &str, d: u64| new["mu"][k].as_u64().unwrap_or(d);
    let (soft, hard) = (limit("context_limit", DEFAULT_CONTEXT_LIMIT), limit("context_hard_limit", DEFAULT_CONTEXT_HARD_LIMIT));
    if t.scope == Scope::Section("mu") && soft >= hard && (old["mu"]["context_limit"] != new["mu"]["context_limit"] || old["mu"]["context_hard_limit"] != new["mu"]["context_hard_limit"]) {
        return Err(refuse(format!("mu.context_limit ({soft}) must stay below mu.context_hard_limit ({hard}) - change the other one first")));
    }
    if let (Scope::Project(id), "workspace") = (&t.scope, t.key.as_str()) {
        let ws = new["projects"].as_array().into_iter().flatten().find(|p| p["id"] == *id).and_then(|p| p["workspace"].as_str()).unwrap_or("");
        for p in new["projects"].as_array().into_iter().flatten() {
            if p["id"] != *id && p["workspace"].as_str().is_some_and(|w| norm_path(w) == norm_path(ws)) {
                return Err(refuse(format!("{ws} is already the workspace of project {}", p["id"].as_str().unwrap_or("?"))));
            }
        }
    }
    Ok(())
}

/// The entries of the `projects:` list of a parsed document.
pub(super) fn project_entries(cfg: &Value) -> impl Iterator<Item = &Value> {
    cfg["projects"].as_array().into_iter().flatten()
}

/// The refusal for an id that is not in `projects` (a parsed `projects:` value).
pub(super) fn unknown_project(id: &str, projects: &Value) -> String {
    let ids: Vec<&str> = projects.as_array().into_iter().flatten().filter_map(|p| p["id"].as_str()).collect();
    refuse(format!("unknown project {id} - known: {}", ids.join(", ")))
}

pub(super) fn current(cfg: &Value, t: &Target) -> Value {
    match &t.scope {
        Scope::Top => cfg[t.key.as_str()].clone(),
        Scope::Section(s) => cfg[*s][t.key.as_str()].clone(),
        Scope::Project(id) => project_entries(cfg).find(|p| p["id"] == *id).map_or(Value::Null, |p| p[t.key.as_str()].clone()),
        Scope::Provider(None, id) => cfg["providers"][id][t.key.as_str()].clone(),
        Scope::Provider(Some(p), id) => project_entries(cfg).find(|e| e["id"] == *p).map_or(Value::Null, |e| e["providers"][id][t.key.as_str()].clone()),
    }
}

/// Is there anything under the key of `t`, also null?
pub(super) fn present(cfg: &Value, t: &Target) -> bool {
    let k = t.key.as_str();
    match &t.scope {
        Scope::Top => cfg.get(k),
        Scope::Section(s) => cfg[*s].get(k),
        Scope::Project(id) => project_entries(cfg).find(|p| p["id"] == *id).and_then(|p| p.get(k)),
        Scope::Provider(None, id) => cfg["providers"][id].get(k),
        Scope::Provider(Some(p), id) => project_entries(cfg).find(|e| e["id"] == *p).and_then(|e| e["providers"][id].get(k)),
    }
    .is_some()
}

pub(super) fn parse_cfg(text: &str) -> Result<Value, String> {
    serde_yaml::from_str(text).map_err(|e| format!("projects.yaml does not parse ({e}) - fix it by hand first"))
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::keys::{operand, resolve};
    use super::*;

    pub(crate) const YAML: &str = "# registry\ntimezone: America/Chicago\nattention_labels: [jira-intake]\nmu:\n  context_limit: 150000\n  context_hard_limit: 200000\nmerge_methods:\n  o/r: merge\nprojects:\n  - id: a\n    name: Alpha\n    workspace: C:/w/a\n    max_parallel: 2\n    workflows:\n      - keep me\n      - \"drop: me\"\n    approvals:\n      - old rule\n\n  # about b\n  - id: b\n    workspace: C:/w/b\n    workflows: [x]\n";

    /// (the changed document, the value before, the value after)
    fn ch(project: Option<&str>, key: &str, op: &str, raw: Option<&str>) -> Result<(Value, Value, Value), String> {
        let t = resolve(project, key)?;
        let op = operand(&t, op, raw)?;
        let old = parse_cfg(YAML)?;
        let mut new = old.clone();
        apply(&mut new, &t, &op)?;
        check_cross(&old, &new, &t)?;
        let (before, after) = (current(&old, &t), current(&new, &t));
        Ok((new, before, after))
    }

    #[test]
    fn a_change_sets_adds_and_removes_values() {
        let (_, before, after) = ch(Some("a"), "max_parallel", "set", Some("5")).unwrap();
        assert_eq!((before, after), (json!(2), json!(5)));
        assert_eq!(ch(None, "merge_methods.x/y", "set", Some("squash")).unwrap().0["merge_methods"], json!({"o/r": "merge", "x/y": "squash"}));
        assert_eq!(ch(Some("a"), "workflows", "add", Some("new one")).unwrap().2, json!(["keep me", "drop: me", "new one"]));
        assert_eq!(ch(Some("a"), "workflows", "remove", Some("drop: me")).unwrap().2, json!(["keep me"]));
        assert_eq!(ch(Some("b"), "attention_labels", "add", Some("x1")).unwrap().2, json!(["x1"]));
        // removing the last entry removes the key
        assert!(ch(Some("b"), "workflows", "remove", Some("x")).unwrap().0["projects"][1].get("workflows").is_none());
        assert!(ch(Some("a"), "worktree_folder", "unset", None).unwrap_err().contains("not set"));
        assert!(ch(Some("a"), "id", "set", Some("z")).unwrap_err().contains("stable key"));
        for (k, op, v) in [("workflows", "add", "keep me"), ("workflows", "remove", "nope"), ("attention_labels", "add", "has space"), ("workflows", "add", "two\nlines")] {
            assert!(ch(Some("a"), k, op, Some(v)).is_err(), "{k} {op} {v}");
        }
        assert!(ch(Some("a"), "max_parallel", "add", Some("1")).unwrap_err().contains("not a list"));
    }

    #[test]
    fn a_providers_setting_has_a_block_for_all_projects_and_one_in_a_project() {
        let cli = crate::adapters::default_agent().id();
        let (all, before, after) = ch(None, "providers.claude.permission_mode", "set", Some("auto")).unwrap();
        assert_eq!((before, after, &all["providers"]), (Value::Null, json!("auto"), &json!({cli: {"permission_mode": "auto"}})));
        let (one, _, after) = ch(Some("a"), "providers.claude.permission_mode", "set", Some("plan")).unwrap();
        assert_eq!((after, &one["projects"][0]["providers"], &one["providers"]), (json!("plan"), &json!({cli: {"permission_mode": "plan"}}), &Value::Null));
        // the last one takes its block along
        let t = resolve(Some("a"), "providers.claude.permission_mode").unwrap();
        let mut back = one;
        apply(&mut back, &t, &Op::Unset).unwrap();
        assert_eq!(back, parse_cfg(YAML).unwrap());
        assert!(apply(&mut back, &t, &Op::Unset).unwrap_err().contains("not set"));
    }

    #[test]
    fn invalid_values_and_keys_are_refused() {
        for (p, k, v) in [
            (None, "timezone", "Mars/Base"),
            (None, "merge_methods.o/r", "fast-forward"),
            (None, "merge_methods.nonsense", "merge"),
            (None, "providers.claude.permission_mode", "yolo"),
            (None, "providers.claude.coordinator_model", "gpt"),
            (None, "providers.claude.colour", "red"),
            (None, "providers.claude", "red"),
            (None, "providers.beads.x", "1"),
            (None, "providers.nobody.model", "opus"),
            (Some("a"), "providers.claude.coordinator_model", "opus"),
            (Some("a"), "providers.beads.prefix", "x"),
            (Some("zzz"), "providers.claude.permission_mode", "auto"),
            (None, "mu.context_limit", "250000"),
            (None, "mu.context_limit", "many"),
            (None, "mu_repo", "no-slash"),
            (Some("a"), "max_parallel", "0"),
            (Some("a"), "max_parallel", "11"),
            (Some("a"), "worktree", "yes"),
            (Some("a"), "pr", "github o/r"),
            (Some("a"), "merge_method", "ff"),
            (Some("a"), "workspace", "relative/dir"),
            (Some("a"), "workspace", "C:/definitely/not/there"),
            (Some("zzz"), "name", "x"),
            (Some("a"), "colour", "red"),
            (None, "colour", "red"),
            (None, "max_parallel", "3"),
        ] {
            let e = ch(p, k, "set", Some(v)).unwrap_err();
            assert!(e.starts_with('\u{2}'), "{k}={v}: {e}");
        }
        assert!(ch(Some("a"), "max_parallel", "set", None).unwrap_err().contains("missing VALUE"));
        assert_eq!(ch(Some("a"), "pr", "set", Some("github o/r main")).unwrap().2, json!("github o/r main"));
    }
}
