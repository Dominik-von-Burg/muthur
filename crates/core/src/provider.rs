//! What every provider has in common, whatever it is for: who it is, how it looks and what the user can set. MUTHUR owns the
//! saving, the checks of a value's form and the generic ways to show and change it; a provider only declares its fields.
//! What a provider does is in the interface of its category (`AgentCli`, `TaskSystem`, `CodeHost`); the list of all is
//! in `adapters`.
//!
//! Saved in projects.yaml, only what differs from the default: `providers: {<id>: {<field>: <value>}}` for all projects, and the
//! same block in a project's entry for that project alone. A field that only makes sense for one project can have a key of its own
//! in the entry (`Field::in_project`). Nothing is kept twice: a value is resolved each time it is used.
use crate::refuse;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

mod manage;

pub use manage::*;

pub trait Provider {
    /// Stored with everything that belongs to it, so it never changes. Lowercase letters, digits and `-`; no two
    /// providers share one, also not in different categories.
    fn id(&self) -> &'static str;
    /// What the user calls it.
    fn name(&self) -> &'static str;
    fn icon(&self) -> Icon;
    /// What the user can set, in the order it is shown.
    fn settings(&self) -> &'static [Field] {
        &[]
    }
    /// Is it on before the user chose? One that needs an account or costs extra is not.
    fn on_at_first(&self) -> bool {
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    Agent,
    Task,
    CodeHost,
    RequestChannel,
}

impl Category {
    pub const ALL: [Category; 4] = [Category::Agent, Category::Task, Category::CodeHost, Category::RequestChannel];
    /// As commands and JSON name it.
    pub fn id(self) -> &'static str {
        match self {
            Category::Agent => "agent",
            Category::Task => "task",
            Category::CodeHost => "code-host",
            Category::RequestChannel => "request-channel",
        }
    }
    /// The heading over its providers.
    pub fn title(self) -> &'static str {
        match self {
            Category::Agent => "Agent providers",
            Category::Task => "Task providers",
            Category::CodeHost => "Code hosts",
            Category::RequestChannel => "Request channels",
        }
    }
}

/// Something a provider of a category may lack, and whether this one has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capability {
    pub id: &'static str,
    /// For the user, as a verb: "resume a parked session".
    pub label: &'static str,
    pub has: bool,
}

#[derive(Clone, Copy)]
pub struct Icon {
    /// A square PNG with a transparent background, at least 64 pixels wide.
    pub png: &'static [u8],
    /// It is a white shape, to be drawn in the colour of the text beside it.
    pub tint: bool,
}

/// The form of a field's value.
#[derive(Clone, Copy, Debug)]
pub enum Kind {
    /// One line.
    Text,
    /// One line that is never shown again. It is not kept in projects.yaml.
    Secret,
    Bool,
    /// A whole number in this range.
    Number(i64, i64),
    /// One of these; `other`: or a value that is not listed, as `Field::check` allows.
    Choice {
        options: &'static [&'static str],
        other: bool,
    },
    /// Any of these, at least one. Typed with commas between them. Without options and with `other` it is a list of texts.
    Choices {
        options: &'static [&'static str],
        other: bool,
    },
    /// An existing file, with its full path.
    File,
    /// An existing folder, with its full path.
    Folder,
}

/// One setting of a provider. Made with `new` and the methods below, so that a list of them can be a constant.
#[derive(Clone, Copy, Debug)]
pub struct Field {
    /// Lowercase letters, digits and `_`; stored.
    pub id: &'static str,
    pub label: &'static str,
    /// What it does and when it applies, in a sentence.
    pub description: &'static str,
    pub kind: Kind,
    /// As it would be typed. None: nothing is set, and the provider does what it does by itself.
    pub default: Option<&'static str>,
    /// The provider cannot be used without it.
    pub required: bool,
    /// A project can have a value of its own.
    pub per_project: bool,
    /// Each project has its own value and there is none for all: the key in the project's entry that holds it.
    pub entry: Option<&'static str>,
    /// What only the provider knows about a valid value (for `Choices`: about each). It must not repeat a secret.
    pub check: Option<fn(&str) -> Result<(), String>>,
}

impl Field {
    pub const fn new(id: &'static str, label: &'static str, description: &'static str, kind: Kind) -> Field {
        Field { id, label, description, kind, default: None, required: false, per_project: false, entry: None, check: None }
    }
    pub const fn default(self, value: &'static str) -> Field {
        Field { default: Some(value), ..self }
    }
    pub const fn required(self) -> Field {
        Field { required: true, ..self }
    }
    pub const fn per_project(self) -> Field {
        Field { per_project: true, ..self }
    }
    pub const fn in_project(self, key: &'static str) -> Field {
        Field { per_project: true, entry: Some(key), ..self }
    }
    pub const fn check(self, check: fn(&str) -> Result<(), String>) -> Field {
        Field { check: Some(check), ..self }
    }
    pub fn secret(&self) -> bool {
        matches!(self.kind, Kind::Secret)
    }

    /// The value of `raw` as it was typed. Err: why it cannot be used, without the name of the field; a secret is not repeated.
    pub fn parse(&self, raw: &str) -> Result<Value, String> {
        let s = raw.trim();
        let must = |what: &str| if self.secret() { format!("must be {what}") } else { format!("must be {what}, got '{s}'") };
        let one = |s: &str| -> Result<(), String> {
            if s.is_empty() || s.chars().any(char::is_control) || s.chars().count() > 1000 {
                return Err(must("one line of 1 to 1000 characters"));
            }
            self.check.map_or(Ok(()), |c| c(s))
        };
        let listed = |s: &str, options: &[&str], other: bool| {
            if !options.contains(&s) && !other {
                return Err(must(&format!("one of {}", options.join(", "))));
            }
            one(s)
        };
        let path = |there: bool, what: &str| {
            if !Path::new(s).is_absolute() || !there {
                return Err(must(what));
            }
            one(s)
        };
        match self.kind {
            Kind::Text | Kind::Secret => one(s).map(|()| json!(s)),
            Kind::Bool => match s {
                "true" => Ok(json!(true)),
                "false" => Ok(json!(false)),
                _ => Err(must("true or false")),
            },
            Kind::Number(lo, hi) => {
                let n = s.parse::<i64>().ok().filter(|n| (lo..=hi).contains(n)).ok_or_else(|| must(&format!("a whole number from {lo} to {hi}")))?;
                one(s).map(|()| json!(n))
            }
            Kind::Choice { options, other } => listed(s, options, other).map(|()| json!(s)),
            Kind::Choices { options, other } => {
                let items: Vec<&str> = s.split(',').map(str::trim).filter(|i| !i.is_empty()).collect();
                if items.is_empty() {
                    return Err(must("at least one value"));
                }
                if let Some(twice) = items.iter().enumerate().find(|(n, i)| items[..*n].contains(i)) {
                    return Err(format!("names '{}' twice", twice.1));
                }
                items.iter().try_for_each(|i| listed(i, options, other))?;
                Ok(json!(items))
            }
            Kind::File => path(Path::new(s).is_file(), "the full path of an existing file").map(|()| json!(s)),
            Kind::Folder => path(Path::new(s).is_dir(), "the full path of an existing folder").map(|()| json!(s)),
        }
    }

    /// A stored value, checked again: the file may have been edited by hand, and what it names may be gone.
    fn stored(&self, v: &Value) -> Result<Value, String> {
        if self.secret() {
            return Err("is a secret and does not belong into projects.yaml: remove it there and replace it where it was issued".into());
        }
        let text = match v {
            Value::String(s) => s.clone(),
            Value::Array(a) => a.iter().map(|i| i.as_str().map_or_else(|| i.to_string(), String::from)).collect::<Vec<_>>().join(","),
            v => v.to_string(),
        };
        self.parse(&text)
    }
}

/// The field `id` of `p`.
pub fn field(p: &(impl Provider + ?Sized), id: &str) -> Option<&'static Field> {
    p.settings().iter().find(|f| f.id == id)
}

/// The registered provider `id`.
pub fn find(id: &str) -> Result<&'static dyn Provider, String> {
    crate::adapters::provider(id).map(|r| r.provider()).ok_or_else(|| {
        let known: Vec<&str> = crate::adapters::providers().map(|p| p.provider().id()).collect();
        refuse(format!("unknown provider '{id}' - known: {}", known.join(", ")))
    })
}

/// `cfg` as it may be shown: a secret somebody wrote into a provider's block by hand is hidden, and so is every value there that
/// MUTHUR does not know, since it could be one under a wrong name.
pub(crate) fn without_secrets(cfg: &Value) -> Value {
    let mut out = cfg.clone();
    let hide = |block: &mut Value| {
        let Some(blocks) = block.get_mut("providers").filter(|b| !b.is_null()) else { return };
        let Some(blocks) = blocks.as_object_mut() else {
            *blocks = json!(NOT_SHOWN);
            return;
        };
        for (id, set) in blocks {
            let p = crate::adapters::provider(id).map(|r| r.provider());
            if !set.is_object() && !set.is_null() {
                *set = json!(NOT_SHOWN);
            }
            for (k, v) in set.as_object_mut().into_iter().flatten().filter(|(k, _)| !RESERVED.contains(&k.as_str())) {
                if p.and_then(|p| field(p, k)).is_none_or(Field::secret) {
                    *v = json!(NOT_SHOWN);
                }
            }
        }
    };
    hide(&mut out);
    out.get_mut("projects").and_then(Value::as_array_mut).into_iter().flatten().for_each(hide);
    out
}

const NOT_SHOWN: &str = "(not shown: no setting that belongs here)";

/// Keys in a provider's block that are MUTHUR's own.
const RESERVED: [&str; 1] = [ENABLED];

/// Err: `p` declares something MUTHUR cannot keep its promises with. Checked when MUTHUR starts.
pub(crate) fn check_declaration(p: &(impl Provider + ?Sized)) -> Result<(), String> {
    let id = p.id();
    let plain = |s: &str, also: char| !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == also);
    if !plain(id, '-') {
        return Err(format!("provider id '{id}': lowercase letters, digits and -"));
    }
    for (n, f) in p.settings().iter().enumerate() {
        let bad = |why: String| Err(format!("setting '{}' of {id}: {why}", f.id));
        if !plain(f.id, '_') || RESERVED.contains(&f.id) || p.settings()[..n].iter().any(|o| o.id == f.id) {
            return bad("the id is not allowed or used twice".into());
        }
        if f.entry.is_some_and(|k| !plain(k, '_')) {
            return bad("the key in a project's entry is not allowed".into());
        }
        if f.secret() && (f.per_project || f.default.is_some()) {
            return bad("a secret has no default and is the same for all projects".into());
        }
        if let Some(Err(e)) = f.default.map(|d| f.parse(d)) {
            return bad(format!("the default {e}"));
        }
    }
    Ok(())
}

/// The settings of one provider as they count now. A secret is never among them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Values {
    set: BTreeMap<&'static str, Value>,
    /// Stored values that cannot be used, by field, and why: the next one in line counts instead (the project's, the one for all
    /// projects, the default).
    pub problems: Vec<(&'static str, String)>,
    /// Required fields without a value, except secrets.
    pub missing: Vec<&'static str>,
}

impl Values {
    pub fn get(&self, field: &str) -> Option<&Value> {
        self.set.get(field)
    }
    pub fn text(&self, field: &str) -> Option<&str> {
        self.get(field)?.as_str()
    }
    pub fn flag(&self, field: &str) -> bool {
        self.get(field) == Some(&json!(true))
    }
    pub fn number(&self, field: &str) -> Option<i64> {
        self.get(field)?.as_i64()
    }
    pub fn list(&self, field: &str) -> Vec<&str> {
        self.get(field).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect()
    }
    /// Err: `p` must not be used with these, and why. For whoever would act on a value the user did not choose. `except`:
    /// fields that do not matter there.
    pub fn usable(&self, p: &(impl Provider + ?Sized), except: &[&str]) -> Result<(), String> {
        let missing = self.missing.iter().map(|f| (f, format!("{f} is not set")));
        let all: Vec<String> = self.problems.iter().map(|(f, why)| (f, why.clone())).chain(missing).filter(|(f, _)| !except.contains(f)).map(|(_, why)| why).collect();
        if all.is_empty() {
            Ok(())
        } else {
            Err(refuse(format!("the settings of {} cannot be used: {}", p.name(), all.join("; "))))
        }
    }
}

/// The settings of `p` in the document `cfg`, for `project` (its entry there) or for all.
pub fn values(p: &(impl Provider + ?Sized), cfg: &Value, project: Option<&Value>) -> Values {
    let mut out = Values::default();
    for f in p.settings() {
        let own = project.filter(|_| f.per_project).map(|e| (f.entry.map_or_else(|| &e["providers"][p.id()][f.id], |k| &e[k]), of(project)));
        let all = Some((&cfg["providers"][p.id()][f.id], String::new())).filter(|_| f.entry.is_none());
        let mut value = None;
        for (v, whose) in own.into_iter().chain(all).filter(|(v, _)| !v.is_null()) {
            match f.stored(v) {
                Ok(v) => {
                    value = Some(v);
                    break;
                }
                Err(e) => out.problems.push((f.id, format!("{}{whose} {e}", key(p, f)))),
            }
        }
        match value.or_else(|| f.default.and_then(|d| f.parse(d).ok())) {
            Some(v) => {
                out.set.insert(f.id, v);
            }
            None if f.required && !f.secret() => out.missing.push(f.id),
            None => {}
        }
    }
    out
}

/// The key of `f` as `mu config` takes it.
pub fn key(p: &(impl Provider + ?Sized), f: &Field) -> String {
    f.entry.map_or_else(|| format!("providers.{}.{}", p.id(), f.id), String::from)
}

/// The provider and the field whose value the key `k` of a project's entry holds.
pub fn field_of_entry(k: &str) -> Option<(&'static dyn Provider, &'static Field)> {
    crate::adapters::providers().map(|p| p.provider()).find_map(|p| Some((p, p.settings().iter().find(|f| f.entry == Some(k))?)))
}

/// `values` for all projects, from the settings in use. For a provider that needs its own; without readable settings the defaults.
pub fn saved(p: &(impl Provider + ?Sized)) -> Values {
    let held = crate::config::held(&crate::status::find_home());
    values(p, held.as_ref().map_or(&Value::Null, |h| &h.cfg), None)
}

/// What is wrong with the saved settings of any provider: (what, what to do about it).
pub fn problems(cfg: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = check_agent(cfg).err().into_iter().collect();
    let projects = cfg["projects"].as_array().into_iter().flatten().map(|p| (Some(p), format!("--project {} ", p["id"].as_str().unwrap_or("?"))));
    for (project, flag) in std::iter::once((None, String::new())).chain(projects) {
        for (p, f) in crate::adapters::providers().map(|p| p.provider()).flat_map(|p| p.settings().iter().map(move |f| (p, f))) {
            let Some((v, k)) = project.zip(f.entry).map(|(e, k)| (&e[k], k)).filter(|(v, _)| !v.is_null()) else { continue };
            if let Err(e) = f.stored(v) {
                out.push((format!("{k}{} {e} ({})", of(project), p.name()), format!("mu config set {flag}{k} <value>")));
            }
        }
        let by_hand = || "correct it by hand while MUTHUR is closed: `<setting>: <value>` lines under `providers:` and the provider's id".to_string();
        let blocks = &project.unwrap_or(cfg)["providers"];
        if !blocks.is_null() && !blocks.is_object() {
            out.push((format!("providers{} in projects.yaml has no effect: it holds no blocks of providers", of(project)), by_hand()));
        }
        let blocks = blocks.as_object();
        for (id, block) in blocks.into_iter().flatten() {
            let Some(p) = crate::adapters::provider(id) else {
                out.push((format!("providers.{id}{} in projects.yaml: this MUTHUR has no such provider", of(project)), "update MUTHUR, or remove the block by hand while MUTHUR is closed".into()));
                continue;
            };
            let p = p.provider();
            if !block.is_null() && !block.is_object() {
                out.push((format!("providers.{id}{} in projects.yaml has no effect: it holds no settings", of(project)), by_hand()));
            }
            let agent = crate::adapters::agent(id).is_some();
            for key in block.as_object().into_iter().flatten().map(|(k, _)| k) {
                let remove = format!("mu config unset {flag}providers.{id}.{key}");
                match field(p, key) {
                    None if RESERVED.contains(&key.as_str()) => {}
                    None if agent && matches!(key.as_str(), "model" | "effort") => {} // obsolete worker defaults
                    Some(f) if f.entry.is_none() && (project.is_none() || f.per_project) => {}
                    Some(Field { entry: Some(k), .. }) => out.push((format!("providers.{id}.{key}{} in projects.yaml has no effect: it is `{k}` in the entry of a project", of(project)), remove)),
                    Some(_) => out.push((format!("providers.{id}.{key}{} in projects.yaml has no effect: it is the same for all projects", of(project)), remove)),
                    None => out.push((format!("providers.{id}.{key}{} in projects.yaml: {} has no such setting", of(project), p.name()), remove)),
                }
            }
            let switch = &block[ENABLED];
            if agent {
                if !switch.is_null() {
                    out.push((
                        format!("providers.{id}.{ENABLED}{} in projects.yaml has no effect: {AGENT_KEY} says which agent program MUTHUR uses", of(project)),
                        format!("mu config unset {flag}providers.{id}.{ENABLED}"),
                    ));
                }
            } else if project.is_some() && !switch.is_null() {
                out.push((
                    format!("providers.{id}.{ENABLED}{} in projects.yaml has no effect: a provider is on or off for all projects", of(project)),
                    "remove it by hand while MUTHUR is closed".into(),
                ));
            } else if !switch.is_null() && !switch.is_boolean() {
                out.push((format!("providers.{id}.{ENABLED} in projects.yaml must be true or false"), format!("mu provider enable {id}, or disable")));
            }
            // those of all projects are reported once, not again with every project that has a block
            let here = |f: &str, why: &str| field(p, f).is_some_and(|f| f.entry.is_none()) && (project.is_none() || why.contains(&of(project)));
            let wrong = values(p, cfg, project).problems.into_iter().filter(|(f, why)| here(f, why));
            if project.is_none() && !agent && !enabled(p, cfg) {
                let r = crate::adapters::provider(id).map(|r| needed_by(r, cfg)).unwrap_or_default();
                if !r.is_empty() {
                    out.push((format!("{} is switched off, but {}", p.name(), r.join("; ")), format!("mu provider enable {id}, or choose another provider there")));
                }
            }
            out.extend(wrong.map(|(f, why)| (why, format!("mu config set {flag}providers.{id}.{f} <value>, or unset it"))));
        }
    }
    out
}

fn of(project: Option<&Value>) -> String {
    project.map_or_else(String::new, |p| format!(" of project {}", p["id"].as_str().unwrap_or("?")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn short(s: &str) -> Result<(), String> {
        if s.len() <= 5 {
            Ok(())
        } else {
            Err("is too long".into())
        }
    }

    const FIELDS: &[Field] = &[
        Field::new("text", "Text", "", Kind::Text).required().check(short),
        Field::new("token", "Token", "", Kind::Secret).required().check(short),
        Field::new("on", "On", "", Kind::Bool).default("true"),
        Field::new("count", "Count", "", Kind::Number(1, 9)).default("3").per_project(),
        Field::new("one", "One", "", Kind::Choice { options: &["a", "b"], other: false }).per_project(),
        Field::new("open", "Open", "", Kind::Choice { options: &["a"], other: true }).check(short),
        Field::new("some", "Some", "", Kind::Choices { options: &["a", "b"], other: false }).default("a, b"),
        Field::new("users", "Users", "", Kind::Choices { options: &[], other: true }).check(short),
        Field::new("file", "File", "", Kind::File),
        Field::new("folder", "Folder", "", Kind::Folder),
        Field::new("board", "Board", "", Kind::Text).in_project("made_board"),
    ];

    struct Made(&'static str, &'static [Field]);
    impl Provider for Made {
        fn id(&self) -> &'static str {
            self.0
        }
        fn name(&self) -> &'static str {
            "Made up"
        }
        fn icon(&self) -> Icon {
            Icon { png: &[], tint: false }
        }
        fn settings(&self) -> &'static [Field] {
            self.1
        }
    }
    const P: Made = Made("made", FIELDS);

    #[test]
    fn a_value_is_checked_in_the_form_of_its_kind() {
        let parse = |id: &str, raw: &str| field(&P, id).unwrap().parse(raw);
        let exe = std::env::current_exe().unwrap();
        let (exe, dir) = (exe.to_str().unwrap(), exe.parent().unwrap().to_str().unwrap());
        for (id, raw, is) in [
            ("text", " abc ", json!("abc")),
            ("token", "abc", json!("abc")),
            ("on", "false", json!(false)),
            ("count", "9", json!(9)),
            ("one", "b", json!("b")),
            ("open", "xyz", json!("xyz")),
            ("some", "b", json!(["b"])),
            ("users", "U1, U2,", json!(["U1", "U2"])),
            ("file", exe, json!(exe)),
            ("folder", dir, json!(dir)),
        ] {
            assert_eq!(parse(id, raw), Ok(is), "{id}");
        }
        for (id, raw) in [
            ("text", ""),
            ("text", "a\nb"),
            ("text", "toolong"),
            ("on", "yes"),
            ("count", "0"),
            ("count", "10"),
            ("count", "1.5"),
            ("one", "c"),
            ("one", ""),
            ("open", "toolong"),
            ("some", "a,c"),
            ("some", "a,a"),
            ("some", ","),
            ("users", "U1,toolong"),
            ("file", dir),
            ("file", "rel.exe"),
            ("folder", exe),
            ("folder", "."),
        ] {
            assert!(parse(id, raw).is_err(), "{id}: {raw}");
        }
        for raw in ["hush-hush", "hush\nhush"] {
            assert!(!parse("token", raw).unwrap_err().contains("hush"), "a refused secret is not repeated");
        }
    }

    #[test]
    fn a_project_comes_before_all_projects_and_they_before_the_default() {
        let cfg = json!({"providers": {"made": {"text": "t", "count": 5, "one": null}}, "projects": [{"id": "a", "providers": {"made": {"count": 7, "one": "b", "text": "no"}}}, {"id": "b"}]});
        let of = |n: usize| values(&P, &cfg, Some(&cfg["projects"][n]));
        let (all, a, b) = (values(&P, &cfg, None), of(0), of(1));
        assert_eq!((all.number("count"), a.number("count"), b.number("count")), (Some(5), Some(7), Some(5)));
        assert_eq!((all.text("one"), a.text("one"), b.text("one")), (None, Some("b"), None), "null is not set");
        assert_eq!(a.text("text"), Some("t"), "not a setting of one project");
        assert_eq!((all.flag("on"), all.list("some")), (true, vec!["a", "b"]), "the defaults");
        let cfg = json!({"providers": {"made": {"board": "x"}}, "projects": [{"id": "a", "made_board": "b1", "providers": {"made": {"board": "y"}}}]});
        assert_eq!((values(&P, &cfg, None).text("board"), values(&P, &cfg, Some(&cfg["projects"][0])).text("board")), (None, Some("b1")), "only under its own key");
        assert_eq!(all.usable(&P, &[]), Ok(()), "a missing secret is not known here");
        let none = values(&P, &Value::Null, None);
        assert_eq!((none.missing.as_slice(), none.number("count")), (&["text"][..], Some(3)));
        assert!(none.usable(&P, &[]).unwrap_err().contains("text is not set"));
    }

    #[test]
    fn a_stored_value_that_cannot_be_used_is_said_and_not_used() {
        let cfg = json!({"providers": {"made": {"text": "t", "count": 5, "token": "abc", "on": "perhaps"}}, "projects": [{"id": "a", "providers": {"made": {"count": 70}}}]});
        let v = values(&P, &cfg, Some(&cfg["projects"][0]));
        assert_eq!((v.number("count"), v.flag("on"), v.get("token")), (Some(5), true, None));
        assert_eq!(v.usable(&P, &["count", "on", "token"]), Ok(()));
        let e = v.usable(&P, &[]).unwrap_err();
        assert!(e.contains("providers.made.count of project a must be") && e.contains("providers.made.on must be") && e.contains("providers.made.token is a secret") && !e.contains("abc"), "{e}");
    }

    #[test]
    fn a_declaration_mu_cannot_keep_is_refused() {
        assert_eq!(check_declaration(&P), Ok(()));
        const BAD: [&[Field]; 6] = [
            &[Field::new("enabled", "", "", Kind::Bool)],
            &[Field::new("a", "", "", Kind::Bool), Field::new("a", "", "", Kind::Text)],
            &[Field::new("a.b", "", "", Kind::Bool)],
            &[Field::new("a", "", "", Kind::Number(1, 2)).default("3")],
            &[Field::new("a", "", "", Kind::Secret).default("x")],
            &[Field::new("a", "", "", Kind::Secret).per_project()],
        ];
        for fields in BAD {
            assert!(check_declaration(&Made("made", fields)).is_err(), "{fields:?}");
        }
        assert!(check_declaration(&Made("Made up", &[])).is_err());
    }

    #[test]
    fn what_is_wrong_in_the_file_is_reported_once_with_a_way_out() {
        let agent = crate::adapters::default_agent().id();
        let block = json!({"model": "no such; model", "effort": false, "colour": "red"});
        let cfg = json!({"providers": {agent: block, "gone": {}}, "projects": [{"id": "a", "providers": {agent: {"model": "opus", "coordinator_model": "opus"}}}]});
        let all = problems(&cfg);
        assert_eq!(all.len(), 3, "{all:#?}");
        let has = |what: &str, fix: &str| all.iter().any(|(w, f)| w.contains(what) && f.contains(fix));
        assert!(has("no such provider", "remove"), "{all:#?}");
        assert!(has(".colour in", &format!("unset providers.{agent}.colour")), "{all:#?}");
        assert!(has(".coordinator_model of project a", &format!("unset --project a providers.{agent}.coordinator_model")), "{all:#?}");
        assert!(problems(&json!({"projects": [{"id": "a"}]})).is_empty());
        let no_blocks = problems(&json!({"providers": {agent: "opus"}, "projects": [{"id": "a", "providers": "x"}, {"id": "b", "providers": {agent: null}}]}));
        let said: Vec<&str> = no_blocks.iter().map(|(w, _)| w.split(" in projects.yaml").next().unwrap()).collect();
        assert_eq!(said, [format!("providers.{agent}").as_str(), "providers of project a"]);
    }
}
