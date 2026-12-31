//! "To verify" (internally Done): delivered tasks awaiting human acceptance, until the user accepts or sends them back.
//! Acceptance records are kept in the existing `state/dismissed.json` (separate from the technical closing of the task), keyed by
//! `<project>/<id>@<closed_at>`: a task that is reopened and closed again gets a new key and shows again.
use crate::status::{lock, state_dir};
use crate::store;
use crate::{refuse, text};
use serde_json::{json, Map, Value};
use std::path::Path;
use std::sync::Arc;

const FILE: &str = "dismissed.json";
const MAX_MESSAGE: usize = 400;
/// A close reason shorter than this (or a bare word like "done") is too thin: the last note is added.
const THIN: usize = 25;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DoneItem {
    pub id: String,
    pub project: String,
    pub title: String,
    /// Plain-English completion message (close reason, plus the last note when the reason is thin).
    pub message: String,
    pub closed_at: String,
    /// Dismissal key: `<project>/<id>@<closed_at>`.
    pub key: String,
}

impl DoneItem {
    pub fn to_json(&self) -> Value {
        json!({"ref": self.id, "project": self.project, "title": self.title, "message": self.message, "closed_at": self.closed_at})
    }
}

fn is_thin(reason: &str) -> bool {
    let r = reason.trim().trim_end_matches('.').to_lowercase();
    r.chars().count() < THIN || ["done", "completed", "complete", "closed", "fixed", "merged", "resolved", "delivered"].contains(&r.as_str())
}

/// A note line without its leading `YYYY-MM-DD HH:MM ` stamp.
pub fn unstamp(line: &str) -> &str {
    let b = line.as_bytes();
    let stamped = b.len() > 17 && b[4] == b'-' && b[7] == b'-' && b[10] == b' ' && b[13] == b':' && b[16] == b' ' && line[..16].chars().all(|c| c.is_ascii_digit() || "-: ".contains(c));
    if stamped {
        line[17..].trim()
    } else {
        line.trim()
    }
}

fn cut(s: &str) -> String {
    let one = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > MAX_MESSAGE {
        format!("{}...", one.chars().take(MAX_MESSAGE).collect::<String>().trim_end())
    } else {
        one
    }
}

/// The completion message: the close reason, and the last note when the reason is too thin to say what was delivered.
pub fn message(reason: &str, last_note: &str) -> String {
    let (reason, note) = (reason.trim(), unstamp(last_note));
    let msg = match (is_thin(reason), reason.is_empty(), note.is_empty()) {
        (false, _, _) | (true, false, true) => reason.to_string(),
        (true, true, false) => note.to_string(),
        (true, true, true) => "Closed (no completion note).".to_string(),
        (true, false, false) => format!("{}: {note}", reason.trim_end_matches('.')),
    };
    cut(&msg)
}

/// How the close reason of a task starts that the user dropped from the Backlog.
pub const DROP_REASON: &str = "Dropped at the user's request";

/// A close reason saying the task was removed or dropped.
pub fn closed_by_the_user(reason: &str) -> bool {
    reason == crate::task::REMOVE_REASON || reason.starts_with(DROP_REASON)
}

/// Only ordinary closed tasks (including historical, unclassified occurrences); new recurring deliveries come from explicit execution records.
fn counts(t: &Value) -> bool {
    // MUTHUR's own deliveries only (#22): those it created, adopted or started, and what belongs to them (`status::is_mu`)
    if t["mu"] != true {
        return false;
    }
    let labels: Vec<&str> = t["labels"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if t["scheduled"] == true || labels.contains(&"duty") || t["issue_type"] == "decision" {
        return false;
    }
    // closed on the user's own word (removed from the queue, dropped): nothing was delivered, nothing to verify
    let reason = text(&t["close_reason"]);
    if closed_by_the_user(reason) {
        return false;
    }
    true
}

/// Delivered tasks, independent of the recent reporting window. Acceptance is applied by `pending`.
pub fn list(data: &Value) -> Vec<DoneItem> {
    let mut out = vec![];
    for (project, p) in data["projects"].as_object().into_iter().flatten() {
        let runs: Vec<crate::rec::Run> = serde_json::from_value(p["recurring_runs"].clone()).unwrap_or_default();
        for r in runs.iter().filter(|r| r.outcome == Some(crate::rec::Outcome::Delivered) && r.finished_at.is_some() && !runs.iter().any(|new| new.replaces.as_deref() == Some(&r.id))) {
            let at = r.finished_at.clone().unwrap();
            out.push(DoneItem {
                id: r.reference(),
                project: project.clone(),
                title: format!("{} ({})", r.title, r.date),
                message: r.message.clone(),
                closed_at: at.clone(),
                key: format!("{project}/{}", r.reference()),
            });
        }
        for t in p["delivered_tasks"].as_array().into_iter().flatten().filter(|t| counts(t) && t["status"].as_str().map_or(true, |s| s == "closed")) {
            let (id, closed_at) = (text(&t["id"]), text(&t["closed_at"]));
            // without closed_at the key is the ID alone (updated_at would change with every later note and undo a dismissal)
            out.push(DoneItem {
                id: id.into(),
                project: project.clone(),
                title: text(&t["title"]).into(),
                message: if t["labels"].as_array().is_some_and(|l| l.iter().any(|l| l == "recurring")) {
                    format!("Historical occurrence (outcome unclassified): {}", message(text(&t["close_reason"]), text(&t["last_note"])))
                } else {
                    message(text(&t["close_reason"]), text(&t["last_note"]))
                },
                closed_at: closed_at.into(),
                key: format!("{project}/{id}@{closed_at}"),
            });
        }
    }
    out.sort_by(|a, b| b.closed_at.cmp(&a.closed_at));
    out
}

fn load(dir: &Path) -> Result<Arc<Map<String, Value>>, String> {
    let path = dir.join(FILE);
    store::read(&path, |t| {
        let t = t.unwrap_or_default();
        if t.trim().is_empty() {
            return Ok(Map::new());
        }
        match serde_json::from_str::<Value>(t) {
            Ok(Value::Object(m)) => Ok(m),
            _ => Err(format!("{} is not a JSON object - fix or delete it", path.display())),
        }
    })
}

pub(crate) fn read_saved(home: &Path) {
    let _ = load(&state_dir(home));
}

/// The keys of the deliveries the user accepted. While they cannot be read none is known to be accepted.
pub(crate) fn accepted(home: &Path) -> Arc<Map<String, Value>> {
    load(&state_dir(home)).unwrap_or_default()
}

/// Awaiting human acceptance: exclude only the exact deliveries the user accepted.
pub fn pending(items: Vec<DoneItem>, home: &Path) -> Result<Vec<DoneItem>, String> {
    let seen = load(&state_dir(home))?;
    Ok(items.into_iter().filter(|i| !seen.contains_key(&i.key)).collect())
}

/// The one item for a ref (task ID, or `<project>/<id>`); refused when it is not in the list or the ID is in several projects.
pub fn find<'a>(items: &'a [DoneItem], reference: &str) -> Result<&'a DoneItem, String> {
    let w = reference.trim();
    let hit: Vec<&DoneItem> = items.iter().filter(|i| i.id == w || format!("{}/{}", i.project, i.id) == w).collect();
    match hit.as_slice() {
        [one] => Ok(one),
        [] => Err(refuse(format!("'{w}' is not in the To verify list - run mu inbox to see it"))),
        _ => Err(refuse(format!("'{w}' is in several projects - use <project>/<id>"))),
    }
}

/// Accept one delivery (by task ID, or `<project>/<id>`) or all selected deliveries. WRITES state/dismissed.json only,
/// with who recorded it.
pub fn dismiss(home: &Path, by: crate::ledger::By, items: &[DoneItem], which: Option<&str>) -> Result<Value, String> {
    let chosen: Vec<&DoneItem> = match which.map(str::trim) {
        None => items.iter().collect(),
        Some(w) => {
            let hit: Vec<&DoneItem> = items.iter().filter(|i| i.id == w || format!("{}/{}", i.project, i.id) == w).collect();
            if hit.is_empty() {
                return Err(refuse(format!("'{w}' is not in the To verify list - run mu inbox to see it")));
            }
            hit
        }
    };
    let dir = state_dir(home);
    let _guard = lock(&dir, "dismissed")?;
    let mut seen = Map::clone(&*load(&dir)?);
    let at = jiff::Timestamp::now().to_string();
    for i in &chosen {
        seen.insert(i.key.clone(), json!({"at": at, "by": by.key()}));
    }
    let body = serde_json::to_string_pretty(&seen).map_err(|e| e.to_string())?;
    store::save(&dir.join(FILE), seen, body.as_bytes())?;
    Ok(json!({"result": "dismissed", "recorded_by": by.key(), "dismissed": chosen.iter().map(|i| i.id.clone()).collect::<Vec<_>>()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::By;

    #[test]
    fn removed_and_dropped_need_no_verification() {
        let data = json!({"projects": {"p": {"delivered_tasks": [
            {"id": "p-1", "title": "a", "mu": true, "close_reason": crate::task::REMOVE_REASON, "closed_at": "2026-12-16T10:00:00Z"},
            {"id": "p-2", "title": "b", "mu": true, "close_reason": "Dropped at the user's request: not needed.", "closed_at": "2026-12-16T10:00:00Z"},
            {"id": "p-3", "title": "c", "mu": true, "close_reason": "Merged p#4: the page shows totals.", "closed_at": "2026-12-16T10:00:00Z"}
        ]}}});
        assert_eq!(list(&data).iter().map(|d| d.id.as_str()).collect::<Vec<_>>(), ["p-3"]);
    }

    #[test]
    fn messages() {
        assert_eq!(message("Merged chief#16: the app is in bin\\mu-app.exe.", ""), "Merged chief#16: the app is in bin\\mu-app.exe.");
        assert_eq!(message("done", "2026-12-16 10:00 Report saved to C:/x/report.xlsx"), "done: Report saved to C:/x/report.xlsx");
        assert_eq!(message("", "2026-12-16 10:00 PR o/r#5 merged"), "PR o/r#5 merged");
        assert_eq!(message("", ""), "Closed (no completion note).");
        assert_eq!(message("Completed.", ""), "Completed.");
        assert!(message(&"word ".repeat(200), "").ends_with("..."));
    }

    #[test]
    fn only_tasks_count() {
        let data = json!({"projects": {"p": {"delivered_tasks": [
            {"id": "p-1", "title": "Task", "close_reason": "Shipped the report to Confluence page X", "closed_at": "2026-12-15T10:00:00Z", "labels": [], "mu": true},
            {"id": "p-3", "title": "Weekly 2026-12-15", "close_reason": "done", "closed_at": "2026-12-15T12:00:00Z", "labels": ["recurring"], "mu": true},
            {"id": "p-4", "title": "Weekly 2026-12-16", "close_reason": "Posted the weekly KPI summary to Teams", "closed_at": "2026-12-16T12:00:00Z", "labels": ["recurring"], "mu": true},
            {"id": "p-5", "title": "Duty", "close_reason": "retired", "closed_at": "2026-12-16T12:00:00Z", "labels": ["duty"], "mu": true},
            {"id": "p-7", "title": "Question", "close_reason": "the user chose option B, relayed to the thread", "closed_at": "2026-12-16T13:00:00Z", "labels": [], "issue_type": "decision", "mu": true},
            {"id": "p-8", "title": "Sprint review 2026-12-16", "close_reason": "No sprint end this week, nothing to prepare", "closed_at": "2026-12-16T14:00:00Z", "labels": ["recurring"], "mu": true},
            {"id": "p-9", "title": "Sprint review 2026-12-09", "close_reason": "Skipped by the user: holiday week.", "closed_at": "2026-12-16T14:00:00Z", "labels": ["recurring"], "mu": true},
            {"id": "p-11", "title": "Someone else's task", "close_reason": "Shipped something MUTHUR never started", "closed_at": "2026-12-16T15:00:00Z", "labels": [], "mu": false},
            {"id": "p-10", "title": "Bug", "close_reason": "Fixed the login crash, PR repo#12 merged", "closed_at": "2026-12-14T09:00:00Z", "labels": [], "issue_type": "bug", "mu": true}]}}});
        let l = list(&data);
        assert_eq!(l.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["p-8", "p-9", "p-4", "p-3", "p-1", "p-10"]);
        assert_eq!(l[4].key, "p/p-1@2026-12-15T10:00:00Z");
    }

    #[test]
    fn acceptance_has_no_reporting_window_and_reopened_tasks_are_not_delivered() {
        let data = json!({"projects": {"p": {
            "delivered_tasks": [
                {"id":"p-old","title":"Old delivery","mu":true,"status":"closed","closed_at":"2020-01-01T00:00:00Z","close_reason":"Delivered report for review."},
                {"id":"p-open","title":"Reopened","mu":true,"status":"open","closed_at":"2020-01-01T00:00:00Z","close_reason":"Previous delivery."}
            ]
        }}});
        let rows = list(&data);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "p-old");
    }

    #[test]
    fn dismiss_and_reclose() {
        if std::env::var("MU_STATE_DIR").is_ok_and(|s| !s.is_empty()) {
            return; // would write to that real state folder
        }
        let home = std::env::temp_dir().join(format!("mu-done-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let mk = |id: &str, at: &str| DoneItem { id: id.into(), project: "p".into(), title: "t".into(), message: "m".into(), closed_at: at.into(), key: format!("p/{id}@{at}") };
        let items = vec![mk("p-1", "a"), mk("p-2", "b")];
        assert!(dismiss(&home, By::App, &items, Some("p-9")).is_err_and(|e| e.starts_with('\u{2}')));
        dismiss(&home, By::Muthur, &items, Some("p-1")).unwrap();
        assert_eq!(load(&state_dir(&home)).unwrap()["p/p-1@a"]["by"], "muthur");
        assert_eq!(pending(items.clone(), &home).unwrap(), vec![mk("p-2", "b")]);
        // reopened and closed again: new closed_at, shows again
        assert_eq!(pending(vec![mk("p-1", "c")], &home).unwrap().len(), 1);
        dismiss(&home, By::App, &items, None).unwrap();
        assert!(pending(items, &home).unwrap().is_empty());
        std::fs::remove_dir_all(&home).ok();
    }
}
