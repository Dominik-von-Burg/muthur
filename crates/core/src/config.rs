//! `mu config get|set|unset|add|remove` and `mu project remove`: read and change every setting of projects.yaml.
//! A change parses the file, changes the value and writes the whole document back in a standard layout: every setting
//! survives, comments and formatting do not. A file that cannot be written back without loss is never overwritten.
mod keys;
mod plan;

use crate::cmd;
use crate::provider::without_secrets;
use crate::refuse;
use crate::status;
use crate::store;
use keys::{key_list, operand, resolve, Kind, Scope, Target};
pub(crate) use keys::{DEFAULT_CONTEXT_HARD_LIMIT, DEFAULT_CONTEXT_LIMIT};
use plan::{apply, check_cross, current, parse_cfg, project_entries, unknown_project};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

fn diff(old: &str, new: &str) -> Vec<String> {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let pre = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suf = a[pre..].iter().rev().zip(b[pre..].iter().rev()).take_while(|(x, y)| x == y).count();
    a[pre..a.len() - suf].iter().map(|l| format!("- {l}")).chain(b[pre..b.len() - suf].iter().map(|l| format!("+ {l}"))).collect()
}

/// projects.yaml: the saved text and what it says.
pub(crate) struct Projects {
    pub text: String,
    pub cfg: Value,
}

impl Projects {
    fn of(text: String) -> Result<Projects, String> {
        Ok(Projects { cfg: parse_cfg(&text)?, text })
    }
}

/// projects.yaml as MUTHUR has it: read at the start; a file changed by hand meanwhile is read at the next one.
pub(crate) fn held(home: &Path) -> Result<Arc<Projects>, String> {
    let p = home.join("projects.yaml");
    // before `get`: it asks the store about the same file
    if let Some(lost) = status::projects_lost(home) {
        return Err(refuse(lost));
    }
    store::get(&p, || Projects::of(std::fs::read_to_string(&p).map_err(|e| format!("cannot read {}: {e} - check the workspace in the MUTHUR installation", p.display()))?))
}

/// The parsed projects.yaml.
pub(crate) fn load(home: &Path) -> Result<Value, String> {
    Ok(held(home)?.cfg.clone())
}

/// `config set KEY VALUE`, or without a value `config unset KEY`, where one that is not set stays so.
pub(crate) fn put(home: &Path, project: Option<&str>, key: &str, value: Option<&str>, dry: bool) -> Result<Value, String> {
    if value.is_none() {
        let (cfg, t) = (held(home)?, resolve(project, key)?);
        project.map(|id| entry(&cfg.cfg, id)).transpose()?;
        if !plan::present(&cfg.cfg, &t) {
            return Ok(json!({"setting": t.shown, "project": project, "changed": false}));
        }
    }
    change(home, project, key, if value.is_some() { "set" } else { "unset" }, value, dry)
}

/// The agent provider, once the user was told what it means for the sessions (`agents::change_provider`).
pub(crate) fn set_agent_provider(home: &Path, id: &str) -> Result<Value, String> {
    let t = resolve(None, crate::provider::AGENT_KEY)?;
    write_change(home, false, &|cfg| apply(cfg, &t, &keys::Op::Set(json!(id))).map(|()| json!({})))
}

/// The switch of a provider; None: as it comes.
pub(crate) fn switch(home: &Path, provider: &str, on: Option<bool>, dry: bool) -> Result<Value, String> {
    let t = Target { scope: Scope::Provider(provider.into()), key: crate::provider::ENABLED.into(), kind: Kind::Bool, shown: provider.into() };
    write_change(home, dry, &|cfg| {
        let old = cfg.clone();
        match on {
            Some(on) => apply(cfg, &t, &keys::Op::Set(json!(on)))?,
            None if plan::present(&old, &t) => apply(cfg, &t, &keys::Op::Unset)?,
            None => {}
        }
        check_cross(&old, cfg, &t)?;
        Ok(json!({}))
    })
}

/// The entry of project `id`.
pub(crate) fn entry<'a>(cfg: &'a Value, id: &str) -> Result<&'a Value, String> {
    project_entries(cfg).find(|p| p["id"] == id).ok_or_else(|| unknown_project(id, &cfg["projects"]))
}

/// The first line of every file MUTHUR writes.
const HEADER: &str = "# MUTHUR's settings: change them with `mu config` (see mu config --help). A change rewrites this file without comments.\n";

/// The document of `text`, when writing it back keeps every value: a mapping (or nothing yet) whose `projects` is a list.
pub(crate) fn editable(text: &str) -> Result<Value, String> {
    let mut cfg = parse_cfg(text)?;
    // the YAML parser also refuses a key written twice, which the line above reads as the last one
    let exact: serde_yaml::Value = serde_yaml::from_str(text).map_err(|e| format!("projects.yaml does not parse ({e}) - fix it by hand first"))?;
    let same = serde_yaml::to_value(&cfg).is_ok_and(|v| v == exact);
    if cfg.is_null() {
        cfg = json!({});
    } else if !same || !cfg.is_object() || !(cfg["projects"].is_null() || cfg["projects"].is_array()) {
        return Err(refuse("projects.yaml is not a mapping of settings with a projects list that MUTHUR can write back unchanged - close MUTHUR, fix it by hand and start again"));
    }
    Ok(cfg)
}

/// `cfg` as the file MUTHUR writes.
fn render(cfg: &Value) -> Result<String, String> {
    let text = format!("{HEADER}{}", serde_yaml::to_string(cfg).map_err(|e| format!("cannot write projects.yaml: {e}"))?);
    if parse_cfg(&text)? != *cfg {
        return Err("the new projects.yaml would not read back as intended - nothing written".into());
    }
    Ok(text)
}

/// Replace projects.yaml (now `old_text`) with `cfg`, keeping the old file as a backup, whose path is returned.
/// The caller holds the lock `projects`.
pub(crate) fn save(home: &Path, old_text: &str, cfg: &Value) -> Result<String, String> {
    let text = render(cfg)?;
    let backup = status::projects_backup(home);
    std::fs::create_dir_all(status::state_dir(home))
        .and_then(|_| std::fs::write(&backup, old_text))
        .map_err(|e| format!("cannot back up projects.yaml to {}: {e} - nothing written", backup.display()))?;
    store::save(&home.join("projects.yaml"), Projects { cfg: cfg.clone(), text: text.clone() }, text.as_bytes())?;
    Ok(backup.display().to_string())
}

/// Run `f` on the current document, and (unless `dry`) save what it leaves under the lock.
fn write_change(home: &Path, dry: bool, f: &dyn Fn(&mut Value) -> Result<Value, String>) -> Result<Value, String> {
    let _lock = if dry { None } else { Some(status::lock(&status::state_dir(home), "projects")?) };
    let text = held(home)?.text.clone();
    let old = editable(&text)?;
    let mut new = old.clone();
    let mut out = f(&mut new)?;
    out["changed"] = json!(old != new);
    out["diff"] = json!(diff(&render(&without_secrets(&old))?, &render(&without_secrets(&new))?));
    out["file"] = json!(home.join("projects.yaml").display().to_string());
    if dry {
        out["dry_run"] = json!(true);
    } else if old != new {
        out["backup"] = json!(save(home, &text, &new)?);
    }
    Ok(out)
}

/// `config set|unset|add|remove`.
fn change(home: &Path, project: Option<&str>, key: &str, op: &str, raw: Option<&str>, dry: bool) -> Result<Value, String> {
    let t = match resolve(project, key) {
        Err(e) if op == "unset" => left_over(home, project, key)?.ok_or(e)?,
        t => t?,
    };
    let op = operand(&t, op, raw)?;
    let _agent = (!dry && t.shown == crate::provider::AGENT_KEY).then(|| crate::agents::hold(home)).transpose()?;
    write_change(home, dry, &|cfg| {
        let old = cfg.clone();
        apply(cfg, &t, &op)?;
        check_cross(&old, cfg, &t)?;
        let agent = crate::provider::agent_in_use(cfg).id();
        if !dry && agent != crate::provider::agent_in_use(&old).id() {
            crate::agents::check_no_session_elsewhere(home, agent)?;
        }
        Ok(json!({"setting": t.shown, "project": project, "op": op.name(), "before": current(&without_secrets(&old), &t), "after": current(&without_secrets(cfg), &t)}))
    })
}

/// Keys that are no settings themselves: at the top level, and in a project's entry. The block `mu` has none.
const TOP_PARTS: &[&str] = &["mu", "projects", "providers"];
const PROJECT_PARTS: &[&str] = &["id"];
/// Settings of earlier releases that a file may still hold, at the top level and in a project's entry: without effect, and
/// not worth a warning. Who merges chooses the merge method.
const RETIRED: (&str, &str) = ("merge_methods", "merge_method");

/// `key`, when it is in the file although MUTHUR does not know it: such a key can only be removed. Never `id`.
fn left_over(home: &Path, project: Option<&str>, key: &str) -> Result<Option<Target>, String> {
    let mut parts = key.split('.');
    let (scope, name) = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("providers"), Some(id), Some(k), None) if project.is_none() => (Scope::Provider(id.into()), k),
        (Some("mu"), Some(k), None, None) if project.is_none() => (Scope::Section("mu"), k),
        (Some(k), None, None, None) if !(if project.is_some() { PROJECT_PARTS } else { TOP_PARTS }).contains(&k) => (project.map_or(Scope::Top, |id| Scope::Project(id.into())), k),
        _ => return Ok(None),
    };
    let t = Target { scope, key: name.into(), kind: Kind::Name, shown: key.into() };
    let there = plan::present(&held(home)?.cfg, &t);
    Ok(there.then_some(t))
}

/// Every key in `cfg` that MUTHUR does not know, a sentence each, and what to do: it has no effect, and that must not go
/// unnoticed. Those in the blocks of the providers, also in entries of projects: `provider::problems`.
pub(crate) fn unknown_keys(cfg: &Value) -> Vec<(String, String)> {
    let projects = project_entries(cfg).map(|p| (p, p["id"].as_str(), "", PROJECT_PARTS));
    let blocks = [(cfg, None, "", TOP_PARTS), (&cfg["mu"], None, "mu.", &[])].into_iter().chain(projects);
    let mut out = vec![];
    for (block, project, prefix, parts) in blocks {
        for k in block.as_object().into_iter().flat_map(|b| b.keys()).filter(|k| !parts.contains(&k.as_str())) {
            let key = format!("{prefix}{k}");
            if key == if project.is_some() { RETIRED.1 } else { RETIRED.0 } || (project.is_some() && key == "providers") {
                continue;
            }
            if resolve(project, &key).is_err() {
                let (of, flag) = project.map_or_else(Default::default, |id| (format!(" of project {id}"), format!("--project {id} ")));
                out.push((format!("projects.yaml has the unknown setting `{key}`{of}, which has no effect"), format!("mu config unset {flag}{key}; the settings there are: mu config get --help")));
            }
        }
    }
    out
}

/// `project remove`: the entry leaves the registry; nothing else is touched.
fn remove_project(home: &Path, id: &str, dry: bool) -> Result<Value, String> {
    let done = write_change(home, dry, &|cfg| {
        let entry = project_entries(&without_secrets(cfg)).find(|p| p["id"] == id).cloned().ok_or_else(|| unknown_project(id, &cfg["projects"]))?;
        if let Some(a) = cfg["projects"].as_array_mut() {
            a.retain(|p| p["id"] != id);
        }
        Ok(json!({"removed": id, "entry": entry, "note": "registry only: the project's folder, task database and state/ files are untouched; stop its workers first (mu agent list)"}))
    })?;
    if !dry {
        crate::sources::forget(id)?;
    }
    Ok(done)
}

/// `config restore`: a missing projects.yaml comes back from the copy MUTHUR keeps, or (`empty`) as in a new install.
fn restore(home: &Path, empty: bool, dry: bool) -> Result<Value, String> {
    let _agent = crate::agents::hold(home)?;
    let _lock = status::lock(&status::state_dir(home), "projects")?;
    let path = home.join("projects.yaml");
    if store::holds(&path) || path.exists() {
        return Err(refuse(format!("{} exists, so there is nothing to restore; nothing was changed", path.display())));
    }
    let backup = status::projects_backup(home);
    let (text, from) = if empty {
        (status::PROJECTS_SEED.to_string(), "the empty template of a new install".to_string())
    } else {
        let text = std::fs::read_to_string(&backup).map_err(|e| {
            refuse(format!("cannot read {}: {e} - nothing written. Put projects.yaml back from a backup of your own, or start without projects: mu config restore --empty", backup.display()))
        })?;
        (text, backup.display().to_string())
    };
    let cfg = parse_cfg(&text).map_err(|e| refuse(format!("the copy {} cannot be used: {e} - nothing written", backup.display())))?;
    if !empty && cfg["projects"].is_null() {
        return Err(refuse(format!("the copy {} lists no projects - nothing written", backup.display())));
    }
    let ids: Vec<Value> = project_entries(&cfg).map(|p| p["id"].clone()).collect();
    let mut out = json!({"file": path.display().to_string(), "from": from, "projects": ids, "settings": cfg["mu"]});
    if !empty {
        out["saved_at"] = json!(std::fs::metadata(&backup).and_then(|m| m.modified()).ok().and_then(|t| jiff::Timestamp::try_from(t).ok()).map(|t| t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()));
        out["note"] = json!("The copy is from before the last change of projects.yaml: that change is missing. Check the projects and settings with the user.");
    }
    if dry {
        out["dry_run"] = json!(true);
    } else {
        store::save(&path, Projects::of(text.clone())?, text.as_bytes())?;
    }
    Ok(out)
}

fn get(home: &Path, project: Option<&str>, key: Option<&str>) -> Result<Value, String> {
    let cfg = without_secrets(&load(home)?);
    let file = home.join("projects.yaml").display().to_string();
    match (project, key) {
        (None, None) => {
            let mut s = cfg.clone();
            let ids: Vec<Value> = project_entries(&cfg).map(|p| p["id"].clone()).collect();
            if let Some(o) = s.as_object_mut() {
                o.remove("projects");
            }
            Ok(json!({"file": file, "settings": s, "projects": ids, "keys": key_list(false), "project_keys": key_list(true)}))
        }
        (Some(id), None) => {
            let p = project_entries(&cfg).find(|p| p["id"] == id).ok_or_else(|| unknown_project(id, &cfg["projects"]))?;
            Ok(json!({"file": file, "project": id, "settings": p}))
        }
        (_, Some(k)) => {
            let t = resolve(project, k)?;
            if let Scope::Project(id) = &t.scope {
                if !project_entries(&cfg).any(|p| p["id"] == *id) {
                    return Err(unknown_project(id, &cfg["projects"]));
                }
            }
            let v = current(&cfg, &t);
            Ok(json!({"setting": t.shown, "project": project, "value": v, "set": !v.is_null()}))
        }
    }
}

pub fn show(c: &cmd::ConfigGet) -> Result<Value, String> {
    get(&status::find_home(), c.project.as_deref(), c.key.as_deref())
}

pub fn put_back(c: &cmd::ConfigRestore) -> Result<Value, String> {
    restore(&status::find_home(), c.empty, c.dry_run)
}

/// `config set|unset|add|remove`: `op` says which.
pub fn write(op: &str, project: Option<&str>, key: Option<&str>, value: Option<&str>, dry: bool) -> Result<Value, String> {
    let Some(key) = key else {
        return Err(refuse(format!("usage: mu config {op} [--project ID] KEY{} - see mu config {op} --help", if op == "unset" { "" } else { " VALUE" })));
    };
    change(&status::find_home(), project, key, op, value, dry)
}

/// `mu project remove`.
pub fn project_remove(c: &cmd::ProjectRemove) -> Result<Value, String> {
    let Some(id) = c.id.as_deref() else {
        return Err(refuse("usage: mu project remove <id> - see mu project remove --help"));
    };
    remove_project(&status::find_home(), id, c.dry_run)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(home: &Path, key: &str, value: &str) -> Result<Value, String> {
        put(home, None, key, Some(value), false)
    }

    fn home(tag: &str, yaml: &[u8]) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("mu-config-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("projects.yaml"), yaml).unwrap();
        d
    }

    #[test]
    fn a_change_keeps_every_other_setting_in_order() {
        let yaml = plan::tests::YAML;
        let d = home("save", yaml.as_bytes());
        let read = || std::fs::read_to_string(d.join("projects.yaml")).unwrap();
        assert_eq!(remove_project(&d, "b", true).unwrap()["dry_run"], true);
        assert_eq!(set(&d, "timezone", "America/Chicago").unwrap()["changed"], false);
        assert_eq!(read(), yaml, "a dry run and a change to nothing leave the file alone");
        set(&d, "timezone", "UTC").unwrap();
        let mut expect = parse_cfg(yaml).unwrap();
        expect["timezone"] = json!("UTC");
        assert_eq!(parse_cfg(&read()).unwrap(), expect);
        assert!(read().starts_with(HEADER) && !read().contains("# about b"), "{}", read());
        assert_eq!(std::fs::read_to_string(d.join("state/projects.yaml.bak")).unwrap(), yaml);
        change(&d, Some("a"), "max_parallel", "unset", None, false).unwrap();
        let at = |k: &str| read().find(k).unwrap();
        assert!(at("name:") < at("workspace:") && at("workspace:") < at("workflows:"), "{}", read());
        remove_project(&d, "b", false).unwrap();
        assert!(remove_project(&d, "b", false).unwrap_err().contains("unknown project"));
        assert_eq!(project_entries(&load(&d).unwrap()).count(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_setting_mu_does_not_know_is_reported_and_can_only_be_removed() {
        let d = home("unknown", plan::tests::YAML.as_bytes());
        let old = load(&d).unwrap();
        let fixes = |cfg: &Value| unknown_keys(cfg).into_iter().map(|(_, fix)| fix.split(';').next().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(fixes(&old), ["mu config unset --project a approvals"]);
        let cfg = json!({"timezone": "UTC", "colour": 1, "mu": {"context_limit": 1, "speed": null}, "merge_methods": {"a/b": "merge"}, "providers": {"x": {}}, "projects": [{"id": "a", "beads_prefix": "a", "merge_method": "squash", "providers": {}}]});
        // also the settings of earlier versions about where a project's tasks are
        assert_eq!(fixes(&cfg), ["mu config unset colour", "mu config unset mu.speed", "mu config unset --project a beads_prefix"]);
        // a block in the wrong place has no effect either, and can be removed
        let misplaced = home("misplaced", b"id: x\nmu:\n  providers: {}\n  id: 1\nprojects:\n  - id: a\n    mu: {context_limit: 1}\n    projects: []\n    merge_methods: {}\n");
        let said = fixes(&load(&misplaced).unwrap());
        assert_eq!(
            said,
            [
                "mu config unset id",
                "mu config unset mu.providers",
                "mu config unset mu.id",
                "mu config unset --project a mu",
                "mu config unset --project a projects",
                "mu config unset --project a merge_methods"
            ]
        );
        for fix in &said {
            let w: Vec<&str> = fix.split(' ').skip(3).collect();
            let (p, k) = if w[0] == "--project" { (Some(w[1]), w[2]) } else { (None, w[0]) };
            change(&misplaced, p, k, "unset", None, false).unwrap();
        }
        assert_eq!(load(&misplaced).unwrap()["projects"], json!([{"id": "a"}]));
        let _ = std::fs::remove_dir_all(&misplaced);
        for op in ["set", "add", "remove"] {
            assert!(change(&d, Some("a"), "approvals", op, Some("old rule"), false).unwrap_err().contains("unknown project setting"), "{op}");
        }
        assert!(get(&d, Some("a"), Some("approvals")).unwrap_err().contains("unknown project setting"));
        // only what is there: not in b, not without a project, and never what identifies a project or holds them all
        for (p, k) in [(Some("b"), "approvals"), (None, "approvals"), (None, "projects"), (Some("a"), "id")] {
            assert!(change(&d, p, k, "unset", None, false).is_err(), "{p:?} {k}");
        }
        assert_eq!(load(&d).unwrap(), old);
        change(&d, Some("a"), "approvals", "unset", None, false).unwrap();
        let mut expect = old;
        expect["projects"][0].as_object_mut().unwrap().remove("approvals");
        assert_eq!(load(&d).unwrap(), expect, "nothing else goes");
        assert!(unknown_keys(&expect).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_secret_written_into_the_file_is_never_shown() {
        let yaml = "providers:\n  claude: {permission_mode: auto, tokn: hush-1}\n  nobody: {token: hush-2}\n  github: hush-3\nprojects:\n  - id: a\n    providers:\n      claude: {key: hush-4, permission_mode: plan}\n";
        let d = home("by-hand", yaml.as_bytes());
        let shown = [get(&d, None, None), get(&d, Some("a"), None), set(&d, "timezone", "UTC"), change(&d, None, "providers.claude.tokn", "unset", None, false), remove_project(&d, "a", true)];
        for (n, s) in shown.into_iter().enumerate() {
            let s = s.unwrap().to_string();
            assert!(!s.contains("hush") && (n != 0 || s.contains("auto")) && (n != 1 || s.contains("plan")), "{n}: {s}");
        }
        assert!(std::fs::read_to_string(d.join("projects.yaml")).unwrap().contains("hush-4"), "hidden, not changed");
        assert!(!format!("{:?}", crate::provider::problems(&load(&d).unwrap())).contains("hush"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn what_a_project_holds_of_providers_loads_and_can_be_removed() {
        let d = home("of-project", b"projects:\n  - id: a\n    providers:\n      claude: {permission_mode: plan}\n");
        assert!(unknown_keys(&load(&d).unwrap()).is_empty(), "provider::problems says it, with the values");
        assert!(change(&d, Some("a"), "providers.claude.permission_mode", "unset", None, false).unwrap_err().contains("leave out --project"));
        change(&d, Some("a"), "providers", "unset", None, false).unwrap();
        assert!(load(&d).unwrap()["projects"][0].get("providers").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_unreadable_or_invalid_file_is_not_overwritten() {
        for bad in [&b"projects: ["[..], b"just text\n", b"projects: alpha\n", b"timezone: UTC\ntimezone: UTC\n", b"x: .nan\n", b"# \xff\n"] {
            let d = home("bad", bad);
            assert!(set(&d, "timezone", "UTC").is_err(), "{bad:?}");
            assert!(remove_project(&d, "a", false).is_err(), "{bad:?}");
            assert_eq!(std::fs::read(d.join("projects.yaml")).unwrap(), bad);
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}
