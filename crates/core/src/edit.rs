use crate::cmd;
use crate::exec::workspace;
use crate::refuse;
use crate::status::{self, Ctx};
use crate::store;
use jiff::civil::Date;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const HEADER: &str = "# Reminders not tied to one project's recurring duties: one-off follow-ups or cross-project checks.
# Written by `mu remind add|done` (local). Surfaced by `mu status` under reminders.
#   when     date (YYYY-MM-DD) or recurrence ('weekly Fri', 'monthly 1')
#   what     plain-English reminder
#   project  optional project id
";

fn path(ctx: &Ctx) -> PathBuf {
    file(&ctx.home)
}

fn file(home: &Path) -> PathBuf {
    status::state_dir(home).join("reminders.yaml")
}

fn parse(text: &str) -> Result<Vec<Value>, String> {
    let v: Value = serde_yaml::from_str(text).map_err(|e| e.to_string())?;
    match &v["reminders"] {
        Value::Array(a) => Ok(a.clone()),
        Value::Null => Ok(vec![]),
        _ => Err("'reminders' must be a list".into()),
    }
}

fn render(list: &[Value]) -> Result<String, String> {
    Ok(format!("{HEADER}{}", serde_yaml::to_string(&json!({"reminders": list})).map_err(|e| e.to_string())?))
}

/// Entries of state/reminders.yaml; a missing file is an empty list.
pub fn load(ctx: &Ctx) -> Result<Vec<Value>, String> {
    held(&path(ctx))
}

pub(crate) fn read_saved(home: &Path) {
    let _ = held(&file(home));
}

fn held(p: &Path) -> Result<Vec<Value>, String> {
    let held = store::read(p, |t| t.map_or(Ok(vec![]), |t| parse(t).map_err(|e| format!("{}: {e}", p.display()))))?;
    Ok(held.to_vec())
}

fn save(ctx: &Ctx, list: Vec<Value>) -> Result<(), String> {
    let text = render(&list)?;
    if parse(&text).ok().as_ref() != Some(&list) {
        return Err("internal error: reminders would not read back unchanged; nothing written".into());
    }
    store::save(&path(ctx), list, text.as_bytes())
}

fn valid_when(w: &str) -> bool {
    let mut p = w.split_whitespace();
    match (p.next(), p.next(), p.next()) {
        (Some(d), None, None) => d.parse::<Date>().is_ok(),
        (Some("weekly"), Some(day), None) => status::day_index(day).is_some(),
        (Some("monthly"), Some(n), None) => n.trim_end_matches(|c: char| c.is_alphabetic()).parse::<u8>().is_ok_and(|n| (1..=31).contains(&n)),
        _ => false,
    }
}

fn required<'a>(flag: &str, v: &'a Option<String>) -> Result<&'a str, String> {
    v.as_deref().map(str::trim).filter(|v| !v.is_empty()).ok_or_else(|| refuse(format!("{flag} is required - see mu remind add --help")))
}

fn remind_add(ctx: &Ctx, c: &cmd::RemindAdd) -> Result<Value, String> {
    let (when, what) = (required("--when", &c.when)?, required("--what", &c.what)?.replace(['\r', '\n'], " "));
    if !valid_when(when) {
        return Err(refuse("--when must be YYYY-MM-DD, 'weekly Fri' or 'monthly 1' - see mu remind add --help"));
    }
    let project = c.project.as_deref();
    if let Some(p) = project {
        workspace(ctx, p)?;
    }
    let _lock = status::lock(&status::state_dir(&ctx.home), "reminders")?;
    let mut list = load(ctx)?;
    let mut e = json!({"when": when, "what": what});
    if let Some(p) = project {
        e["project"] = json!(p);
    }
    list.push(e);
    let index = list.len();
    save(ctx, list)?;
    Ok(json!({"index": index, "when": when, "what": what, "project": project}))
}

fn remind_done(ctx: &Ctx, sel: &str) -> Result<Value, String> {
    let _lock = status::lock(&status::state_dir(&ctx.home), "reminders")?;
    let mut list = load(ctx)?;
    let matches = |l: &[Value]| -> Vec<usize> { (0..l.len()).filter(|&i| l[i]["what"].as_str().is_some_and(|w| w.to_lowercase().contains(&sel.to_lowercase()))).collect() };
    let idx = match sel.parse::<usize>() {
        Ok(n) if n >= 1 && n <= list.len() => n - 1,
        Ok(_) => return Err(refuse("no reminder with that index (1-based, the index field of mu status reminders)")),
        Err(_) => match matches(&list).as_slice() {
            [i] => *i,
            [] => return Err(refuse("no reminder matches - use the index from mu status")),
            _ => return Err(refuse("several reminders match - use the index from mu status instead")),
        },
    };
    let when = list[idx]["when"].as_str().unwrap_or("").to_string();
    if when.parse::<Date>().is_err() {
        return Err(refuse(format!("'{when}' is recurring - remove it from {} while MUTHUR is closed", path(ctx).display())));
    }
    let removed = list.remove(idx);
    save(ctx, list)?;
    Ok(json!({"removed": removed}))
}

/// `mu remind add`: reminders in state/reminders.yaml (locked, written via temp file + rename).
pub fn add(c: &cmd::RemindAdd) -> Result<Value, String> {
    remind_add(&status::load()?, c)
}

pub fn done(c: &cmd::RemindDone) -> Result<Value, String> {
    let ctx = status::load()?;
    remind_done(&ctx, c.which.as_deref().ok_or_else(|| refuse("missing <n|text> - see mu remind done --help"))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_values_stay_strings() {
        let tricky = ["123", "true", "null", "~", "yes", "no", "off", "1.5", "0x1f", "- x", "a: b", "#c", "'q'", "\"dq\"", "[x]", "{y}", " lead", "2026-12-20", "R&D | x > y %PATH%", ""];
        let list: Vec<Value> = tricky.iter().map(|t| json!({"when": "2026-12-20", "what": t, "project": t})).collect();
        let text = render(&list).unwrap();
        assert_eq!(parse(&text).unwrap(), list, "{text}");
    }

    #[test]
    fn inline_and_odd_files() {
        assert_eq!(parse("reminders: [{when: 2026-12-20, what: x}]").unwrap()[0]["what"], "x");
        assert!(parse("reminders:\n").unwrap().is_empty());
        assert!(parse("reminders: 5").is_err());
        assert!(parse("reminders: [").is_err());
    }

    #[test]
    fn when_values() {
        for w in ["2026-12-20", "weekly Fri", "monthly 1", "monthly 31st"] {
            assert!(valid_when(w), "{w}");
        }
        for w in ["", "2026-13-01", "weekly", "monthly 0", "daily"] {
            assert!(!valid_when(w), "{w}");
        }
    }
}
