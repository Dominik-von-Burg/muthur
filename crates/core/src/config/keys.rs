//! The settings vocabulary: which keys exist, what each accepts, and turning a typed key and value into a validated
//! `Target` and `Op`.
use crate::project::{check_pr, norm_path, METHODS};
use crate::provider::{self, Field};
use crate::refuse;
use serde_json::{json, Value};
use std::path::Path;

/// They count unless the window of the coordinator's model is too small for them (`hook::limits`).
pub(crate) const DEFAULT_CONTEXT_LIMIT: u64 = 250_000;
pub(crate) const DEFAULT_CONTEXT_HARD_LIMIT: u64 = 300_000;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Item {
    Label,
    Text,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Kind {
    Name,
    Workspace,
    Pr,
    Method,
    Bool,
    Int(u64, u64),
    /// The id of an agent CLI that can run MUTHUR and its workers.
    Agent,
    /// A setting of a provider, which says itself what it takes.
    Provider(&'static Field),
    Tz,
    Repo,
    /// A folder inside every project.
    Folder,
    /// A list of strings.
    List(Item),
}

/// (key, kind, what it is). Project keys: `mu config ... --project ID KEY`.
const PROJECT_KEYS: &[(&str, Kind, &str)] = &[
    ("name", Kind::Name, "what the user calls the project"),
    ("workspace", Kind::Workspace, "project root folder (absolute, must exist, not used by another project)"),
    ("pr", Kind::Pr, "'none' or '<code host> <owner/repo> <default-branch>'"),
    ("merge_method", Kind::Method, "squash | merge | rebase: how an approved PR of this project is merged"),
    ("attention_labels", Kind::List(Item::Label), "labels listed under attention in mu status (replaces the top-level list for this project)"),
    ("worktree", Kind::Bool, "true | false: start workers in a MUTHUR-made git worktree"),
    ("worktree_folder", Kind::Folder, "where in this project those worktrees are, one folder per task (else mu.worktree_folder)"),
    ("max_parallel", Kind::Int(1, 10), "concurrent workers allowed, 1 to 10, however they are started"),
    ("queue_parallel", Kind::Int(1, 10), "tasks the queue starts by itself run this many at a time, 1 to 10 (else 1: one after the other); max_parallel stays the upper limit"),
    ("workflows", Kind::List(Item::Text), "on-request procedures, e.g. 'Name: path/in/project.md'"),
];

/// Settings without --project.
const TOP_KEYS: &[(&str, Kind, &str)] = &[
    ("timezone", Kind::Tz, "IANA time zone name, e.g. America/Chicago (env TZ overrides it)"),
    ("attention_labels", Kind::List(Item::Label), "open issues with any of these labels are listed under attention"),
    ("mu_repo", Kind::Repo, "<owner>/<repo> of MUTHUR's own source"),
    ("merge_methods.<owner/repo>", Kind::Method, "merge method for a repo that is not a project: squash | merge | rebase"),
    ("mu.context_limit", Kind::Int(10_000, 100_000_000), "context tokens at which the MUTHUR session is renewed, at most 75% of its model's window"),
    ("mu.context_hard_limit", Kind::Int(10_000, 100_000_000), "hard cap, above the context_limit, at most 90% of the window"),
    ("mu.worktree_folder", Kind::Folder, "where in each project the worktrees of its workers are: a relative path, one folder per task (else .mu/worktrees). Worktrees that exist stay where they are and are still used. Some agent CLIs protect folders of their own: a worker could not write in a worktree there (mu config set --help)"),
    (provider::AGENT_KEY, Kind::Agent, "the one agent CLI that runs the MUTHUR session and every worker of every project"),
];

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Scope {
    Top,
    Section(&'static str),
    Project(String),
    /// The block of a provider, for all projects or in the entry of one.
    Provider(Option<String>, String),
}

#[derive(Clone, Debug)]
pub(super) struct Target {
    pub(super) scope: Scope,
    pub(super) key: String,
    pub(super) kind: Kind,
    /// The key as the user typed it.
    pub(super) shown: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Op {
    Set(Value),
    Unset,
    Add(Value),
    Remove(Value),
}

impl Op {
    pub(super) fn name(&self) -> &'static str {
        match self {
            Op::Set(_) => "set",
            Op::Unset => "unset",
            Op::Add(_) => "add",
            Op::Remove(_) => "remove",
        }
    }
}

pub(super) fn key_list(project: bool) -> String {
    let t = if project { PROJECT_KEYS } else { TOP_KEYS };
    let of_providers = crate::adapters::providers().flat_map(|p| p.provider().settings()).filter_map(|f| f.entry).filter(|_| project);
    t.iter().map(|k| k.0).chain(of_providers).chain(["providers.<provider>.<setting>"]).collect::<Vec<_>>().join(", ")
}

pub(super) fn resolve(project: Option<&str>, key: &str) -> Result<Target, String> {
    let key = key.trim();
    if let Some(k) = key.strip_prefix("providers.") {
        let (id, f) = of_provider(k)?;
        if f.secret() {
            return Err(refuse(format!("{key} is a secret: only the user enters it, in the app. It is not kept in projects.yaml, and no command shows or changes it")));
        }
        if let Some(k) = f.entry {
            return Err(refuse(format!("every project has its own: use --project ID {k}")));
        }
        if project.is_some() && !f.per_project {
            return Err(refuse(format!("{key} is the same for all projects - leave out --project")));
        }
        return Ok(Target { scope: Scope::Provider(project.map(String::from), id.into()), key: f.id.into(), kind: Kind::Provider(f), shown: key.into() });
    }
    if let Some(id) = project {
        if key == "id" {
            return Err(refuse(format!("id is the stable key of project {id} and cannot change - register the project again with mu project add/import and remove this one")));
        }
        if let Some((_, f)) = provider::field_of_entry(key) {
            return Ok(Target { scope: Scope::Project(id.to_string()), key: key.into(), kind: Kind::Provider(f), shown: key.into() });
        }
        let Some(&(k, kind, _)) = PROJECT_KEYS.iter().find(|k| k.0 == key) else {
            return Err(refuse(format!("unknown project setting '{key}' - known: {}", key_list(true))));
        };
        return Ok(Target { scope: Scope::Project(id.to_string()), key: k.into(), kind, shown: key.into() });
    }
    if let Some(repo) = key.strip_prefix("merge_methods.") {
        valid_repo(repo).map_err(|_| refuse(format!("'{repo}' in '{key}' must be a {} <owner>/<repo>", crate::adapters::default_host().name())))?;
        return Ok(Target { scope: Scope::Section("merge_methods"), key: repo.into(), kind: Kind::Method, shown: key.into() });
    }
    if let Some(k) = key.strip_prefix("mu.") {
        if let Some(&(_, kind, _)) = TOP_KEYS.iter().find(|t| t.0 == key) {
            return Ok(Target { scope: Scope::Section("mu"), key: k.into(), kind, shown: key.into() });
        }
    } else if let Some(&(k, kind, _)) = TOP_KEYS.iter().find(|t| t.0 == key && !t.0.contains(['.', '<'])) {
        return Ok(Target { scope: Scope::Top, key: k.into(), kind, shown: key.into() });
    }
    if PROJECT_KEYS.iter().any(|k| k.0 == key) || provider::field_of_entry(key).is_some() {
        return Err(refuse(format!("'{key}' is a project setting - add --project ID")));
    }
    Err(refuse(format!("unknown setting '{key}' - known: {}; with --project ID: {}", key_list(false), key_list(true))))
}

/// The provider and the setting of `<provider>.<setting>`.
fn of_provider(k: &str) -> Result<(&'static str, &'static Field), String> {
    let (id, setting) = k.split_once('.').unwrap_or((k, ""));
    let Some(p) = crate::adapters::provider(id).map(|p| p.provider()) else {
        let known: Vec<&str> = crate::adapters::providers().map(|p| p.provider().id()).collect();
        return Err(refuse(format!("unknown provider '{id}' - known: {}", known.join(", "))));
    };
    provider::field(p, setting).map(|f| (p.id(), f)).ok_or_else(|| {
        let known: Vec<&str> = p.settings().iter().map(|f| f.id).collect();
        refuse(if known.is_empty() { format!("{} has no settings", p.name()) } else { format!("unknown setting '{setting}' of {} - known: {}", p.name(), known.join(", ")) })
    })
}

fn valid_repo(r: &str) -> Result<(), ()> {
    crate::pr::valid_repo(r).then_some(()).ok_or(())
}

fn one_line(raw: &str, what: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() || s.contains(['\n', '\r']) || s.len() > 300 {
        return Err(refuse(format!("{what} must be one non-empty line of at most 300 characters")));
    }
    Ok(s.to_string())
}

/// Check one value of `kind` (a list item for List kinds) and return it as JSON.
fn parse_one(kind: Kind, raw: &str, key: &str) -> Result<Value, String> {
    let bad = |want: &str| refuse(format!("{key} must be {want}, got '{raw}'"));
    let s = raw.trim();
    Ok(match kind {
        Kind::Name => json!(one_line(raw, key)?),
        Kind::Workspace => {
            let ws = norm_path(s);
            if !Path::new(&ws).is_absolute() || !ws.contains('/') {
                return Err(bad("an absolute folder path"));
            }
            if !Path::new(&ws).is_dir() {
                return Err(refuse(format!("{ws} does not exist - create or move the folder first")));
            }
            json!(ws)
        }
        Kind::Pr => json!(check_pr(s)?),
        Kind::Method => METHODS.contains(&s).then(|| json!(s)).ok_or_else(|| bad("squash, merge or rebase"))?,
        Kind::Bool => match s {
            "true" => json!(true),
            "false" => json!(false),
            _ => return Err(bad("true or false")),
        },
        Kind::Int(lo, hi) => s.parse::<u64>().ok().filter(|n| (lo..=hi).contains(n)).map(|n| json!(n)).ok_or_else(|| bad(&format!("a whole number from {lo} to {hi}")))?,
        Kind::Agent => {
            let known = provider::able_agents();
            known.contains(&s).then(|| json!(s)).ok_or_else(|| bad(&format!("one of {}", known.join(", "))))?
        }
        Kind::Folder => json!(crate::agents::check_folder(s)?),
        Kind::Provider(_) if s == "null" => Value::Null,
        Kind::Provider(f) => f.parse(raw).map_err(|e| refuse(format!("{key} {e}")))?,
        Kind::Tz => {
            if s.is_empty() || s.contains(char::is_whitespace) || jiff::tz::TimeZone::get(s).is_err() {
                return Err(bad("an IANA time zone name such as America/Chicago"));
            }
            json!(s)
        }
        Kind::Repo => valid_repo(s).map(|_| json!(s)).map_err(|_| bad(&format!("a {} <owner>/<repo>", crate::adapters::default_host().name())))?,
        Kind::List(Item::Label) => {
            if s.is_empty() || s.contains(|c: char| c.is_whitespace() || ",[]{}#\"'".contains(c)) {
                return Err(bad("a label without spaces or any of , [ ] { } # quotes"));
            }
            json!(s)
        }
        Kind::List(Item::Text) => json!(one_line(raw, key)?),
    })
}

/// The operand of `op` for `t`, validated.
pub(super) fn operand(t: &Target, op: &str, raw: Option<&str>) -> Result<Op, String> {
    let list = matches!(t.kind, Kind::List(..));
    let need = || raw.ok_or_else(|| refuse(format!("missing VALUE - mu config {op} {} VALUE", t.shown)));
    match op {
        "unset" => Ok(Op::Unset),
        "set" if list => {
            let raw = need()?;
            let v: Value = serde_yaml::from_str(raw.trim()).map_err(|_| refuse(format!("{} is a list: pass a JSON array such as [\"a\", \"b\"] (or use add/remove for single entries)", t.shown)))?;
            let items = v.as_array().ok_or_else(|| refuse(format!("{} is a list: pass a JSON array such as [\"a\", \"b\"] (or use add/remove for single entries)", t.shown)))?;
            let mut out = vec![];
            for i in items {
                let s = i.as_str().ok_or_else(|| refuse(format!("{} entries must be text", t.shown)))?;
                let p = parse_one(t.kind, s, &t.shown)?;
                if out.contains(&p) {
                    return Err(refuse(format!("'{s}' is listed twice")));
                }
                out.push(p);
            }
            if out.is_empty() {
                return Err(refuse(format!("an empty list is not stored - use mu config unset {}", t.shown)));
            }
            Ok(Op::Set(Value::Array(out)))
        }
        "set" => Ok(Op::Set(parse_one(t.kind, need()?, &t.shown)?)),
        "add" | "remove" if list => {
            let v = parse_one(t.kind, need()?, &t.shown)?;
            Ok(if op == "add" { Op::Add(v) } else { Op::Remove(v) })
        }
        _ => Err(refuse(format!("{} is not a list - use mu config set/unset {}", t.shown, t.shown))),
    }
}
