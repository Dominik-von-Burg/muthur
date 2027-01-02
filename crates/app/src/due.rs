//! Scheduled tasks: Start authorizes an execution on the existing task; Skip records skipped dates.
use crate::client;
use crate::sync::{clean, Msg};
use crate::App;
use mu_core::desktop::Target;
use mu_core::rec::DueItem;

/// What a finished Due operation was.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DueOp {
    Start,
    Skip,
}

pub fn key_of(d: &DueItem) -> String {
    format!("due:{}/{}@{}", d.project, d.duty_id, d.due)
}

pub fn belongs_to(r: &mu_core::ledger::Request, d: &DueItem) -> bool {
    matches!(r.kind.as_str(), "duty-start" | "duty-skip") && r.project == d.project && r.subject["duty_id"] == d.duty_id && r.subject["due"] == d.due
}

/// The scheduled start refers directly to the ordinary task.
pub fn creates(r: &mu_core::ledger::Request, t: &mu_core::tasks::MuTask) -> bool {
    r.kind == "duty-start" && r.project == t.project && r.subject["duty_id"] == t.id
}

/// "HH:MM" of an ISO datetime ("2026-12-17T08:00:00-06:00" or "2026-12-17 08:00"); "" when there is none.
fn clock(iso: &str) -> &str {
    iso.get(11..16).filter(|t| t.as_bytes().get(2) == Some(&b':')).unwrap_or("")
}

/// "MM-DD" of a date or datetime ("2026-12-17...").
fn short_date(iso: &str) -> &str {
    iso.get(5..10).unwrap_or(iso)
}

/// "due today 08:00" / "overdue since 08:00"; a day other than today carries its date ("due 12-18 08:00").
pub fn due_text(d: &DueItem, today: &str) -> String {
    let day = iso_day(&d.due);
    let when = match (day == today || day.is_empty(), clock(&d.due)) {
        (true, "") => String::new(),
        (true, t) => t.to_string(),
        (false, "") => short_date(&d.due).to_string(),
        (false, t) => format!("{} {t}", short_date(&d.due)),
    };
    let head = if d.overdue {
        "overdue since"
    } else if day == today || day.is_empty() {
        "due today"
    } else {
        "due"
    };
    if when.is_empty() {
        head.trim_end_matches(" since").to_string()
    } else {
        format!("{head} {when}")
    }
}

/// "today 17:00", "tomorrow 08:00", "Fri 08:00" within the week, else "Fri 01-08 08:00"; the time in the schedule's own
/// time zone, left out at midnight (a schedule without one).
pub fn next_text(iso: &str, today: jiff::civil::Date) -> String {
    let Ok(day) = iso_day(iso).parse::<jiff::civil::Date>() else { return iso.to_string() };
    let away = (day - today).get_days();
    let name = match away {
        0 => "today".to_string(),
        1 => "tomorrow".to_string(),
        2..=6 => day.strftime("%a").to_string(),
        _ => day.strftime("%a %m-%d").to_string(),
    };
    match clock(iso) {
        "" | "00:00" => name,
        t => format!("{name} {t}"),
    }
}

fn iso_day(iso: &str) -> &str {
    iso.get(..10).unwrap_or("")
}

/// "missed 2 days (12-13, 12-14)"; None when nothing was missed.
pub fn missed_text(d: &DueItem) -> Option<String> {
    if d.missed.is_empty() {
        return None;
    }
    let days: Vec<&str> = d.missed.iter().map(|m| short_date(m)).collect();
    Some(format!("missed {} day{} ({})", d.missed.len(), if d.missed.len() == 1 { "" } else { "s" }, days.join(", ")))
}

/// Name the selected occurrence even when it is in the past or future.
pub fn confirm_text(d: &DueItem) -> String {
    let date = iso_day(&d.due);
    match d.missed.len() {
        0 => format!("Skip the {date} occurrence?"),
        1 => format!("Skip the {date} occurrence and 1 earlier occurrence?"),
        n => format!("Skip the {date} occurrence and {n} earlier occurrences?"),
    }
}

impl App {
    pub(crate) fn due_act(&mut self, d: &DueItem, op: DueOp) {
        let key = key_of(d);
        self.due_errors.remove(&key);
        self.due_confirm.remove(&key);
        self.due_busy.insert(key.clone(), op);
        let (target, title) = (Target::due(d), d.title.clone());
        self.spawn(move || {
            let result = match op {
                DueOp::Start => client::submit(client::StartDue(target)).map(|_| "Started".to_string()),
                DueOp::Skip => client::submit(client::SkipDue(target)).map(|_| "Skipped".to_string()),
            };
            Msg::DueAct { key, op, title, result }
        });
    }

    /// A Due operation finished.
    pub fn due_done(&mut self, key: String, _op: DueOp, _title: String, result: Result<String, String>) {
        self.due_busy.remove(&key);
        match result {
            Ok(_) => {}
            Err(e) => {
                self.due_errors.insert(key, clean(&e));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(due: &str, overdue: bool, missed: &[&str]) -> DueItem {
        DueItem {
            project: "p".into(),
            duty_id: "p-1".into(),
            title: "Morning check".into(),
            due: due.into(),
            overdue,
            missed: missed.iter().map(|s| s.to_string()).collect(),
            issue_id: None,
            running: false,
        }
    }

    #[test]
    fn due_text_in_words() {
        assert_eq!(due_text(&item("2026-12-17T08:00:00-06:00", false, &[]), "2026-12-17"), "due today 08:00");
        assert_eq!(due_text(&item("2026-12-17T08:00:00-06:00", true, &[]), "2026-12-17"), "overdue since 08:00");
        assert_eq!(due_text(&item("2026-12-16T08:00:00", true, &[]), "2026-12-17"), "overdue since 12-16 08:00");
        assert_eq!(due_text(&item("2026-12-18", false, &[]), "2026-12-17"), "due 12-18");
        assert_eq!(due_text(&item("", false, &[]), "2026-12-17"), "due today");
    }

    #[test]
    fn next_occurrence_in_words() {
        let text = |iso: &str| next_text(iso, "2026-12-30".parse().unwrap());
        assert_eq!(text("2026-12-30T17:00:00-06:00"), "today 17:00");
        assert_eq!(text("2026-12-31T08:00:00-06:00"), "tomorrow 08:00");
        assert_eq!(text("2027-01-05T00:00:00-06:00"), "Tue");
        assert_eq!(text("2027-01-06T08:00:00-06:00"), "Wed 01-06 08:00");
        assert_eq!(text("2027-02-05T08:00:00-06:00"), "Fri 02-05 08:00");
    }

    #[test]
    fn missed_days_in_words() {
        assert_eq!(missed_text(&item("x", true, &[])), None);
        assert_eq!(missed_text(&item("x", true, &["2026-12-13", "2026-12-14"])).as_deref(), Some("missed 2 days (12-13, 12-14)"));
        assert_eq!(missed_text(&item("x", true, &["2026-12-13"])).as_deref(), Some("missed 1 day (12-13)"));
    }

    #[test]
    fn skip_confirmation_names_the_selected_date() {
        let upcoming = item("2027-01-01T08:00:00+00:00", false, &["2026-12-18", "2026-12-25"]);
        let overdue = item("2026-12-25T08:00:00+00:00", true, &["2026-12-18"]);
        assert_eq!(confirm_text(&upcoming), "Skip the 2027-01-01 occurrence and 2 earlier occurrences?");
        assert_eq!(confirm_text(&overdue), "Skip the 2026-12-25 occurrence and 1 earlier occurrence?");
    }
}
