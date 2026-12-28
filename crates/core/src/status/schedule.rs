//! Duty schedules, their occurrences and reminders: when things are due.
use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan, Zoned};
use serde_json::{json, Value};

use super::parse_ts;
use crate::task_system::Task;

const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
const FULL_DAYS: [&str; 7] = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];
const FMT: &str = "%Y-%m-%dT%H:%M:%S%:z";

/// Mon..Sun as 0..6; accepts 3-letter and full English names, any case.
pub fn day_index(s: &str) -> Option<usize> {
    let l = s.to_lowercase();
    DAYS.iter().position(|d| *d == l).or_else(|| FULL_DAYS.iter().position(|d| *d == l))
}

pub fn fmt(z: &Zoned) -> String {
    z.strftime(FMT).to_string()
}

pub struct Schedule {
    pub weekly: bool,
    wds: Vec<usize>,
    time: Time,
    tz: Option<TimeZone>,
}

fn parse_hhmm(t: &str) -> Option<Time> {
    let (h, m) = t.split_once(':')?;
    let digits = |s: &str, lo: usize, hi: usize| (lo..=hi).contains(&s.len()) && s.chars().all(|c| c.is_ascii_digit());
    if !digits(h, 1, 2) || !digits(m, 2, 2) {
        return None;
    }
    Time::new(h.parse().ok()?, m.parse().ok()?, 0, 0).ok()
}

/// 'weekly <Day>[,<Day>...] [HH:MM] [IANA tz]', 'weekdays [HH:MM] [IANA tz]' or 'daily [HH:MM] [IANA tz]'.
pub fn parse_schedule(s: &str) -> Result<Schedule, String> {
    let bad = |why: String| format!("invalid schedule '{s}': {why}");
    let mut w = s.split_whitespace();
    let kind = w.next().ok_or_else(|| bad("empty".into()))?.to_lowercase();
    let wds: Vec<usize> = match kind.as_str() {
        "daily" => (0..7).collect(),
        "weekdays" => (0..5).collect(),
        "weekly" => {
            let d = w.next().ok_or_else(|| bad("weekly needs a day such as Wed".into()))?;
            d.split(',').map(|x| day_index(x).ok_or_else(|| bad(format!("unknown day '{x}'")))).collect::<Result<_, _>>()?
        }
        _ => return Err(bad("must start with weekly, weekdays or daily".into())),
    };
    let rest: Vec<&str> = w.collect();
    let mut i = 0;
    let mut time = Time::midnight();
    if let Some(t) = rest.first().filter(|t| t.contains(':')) {
        time = parse_hhmm(t).ok_or_else(|| bad(format!("time '{t}' must be HH:MM between 00:00 and 23:59")))?;
        i = 1;
    }
    let tz = match rest.get(i) {
        Some(n) => Some(TimeZone::get(n).map_err(|_| bad(format!("unknown time zone '{n}', use an IANA name such as America/Chicago")))?),
        None => None,
    };
    if let Some(extra) = rest.get(i + 1) {
        return Err(bad(format!("unexpected '{extra}' after the time zone")));
    }
    Ok(Schedule { weekly: kind == "weekly", wds, time, tz })
}

/// Due times in [since, until) for the schedule.
pub fn due_dates(sched: &Schedule, since: &Timestamp, until: &Timestamp, local: &TimeZone) -> Result<Vec<Zoned>, String> {
    let tz = sched.tz.clone().unwrap_or_else(|| local.clone());
    let e = |e: jiff::Error| e.to_string();
    let mut day = since.to_zoned(tz.clone()).date().yesterday().map_err(e)?;
    let end = until.to_zoned(tz.clone()).date().tomorrow().map_err(e)?;
    let mut out = vec![];
    while day <= end {
        if sched.wds.contains(&(day.weekday().to_monday_zero_offset() as usize)) {
            let z = day.to_datetime(sched.time).to_zoned(tz.clone()).map_err(e)?;
            if z.timestamp() >= *since && z.timestamp() < *until {
                out.push(z);
            }
        }
        day = day.tomorrow().map_err(e)?;
    }
    Ok(out)
}

/// End of the look-ahead: the start of the local day after `days` days from today (exclusive bound).
pub fn window_end(now: &Timestamp, days: i64, local: &TimeZone) -> Result<Timestamp, String> {
    let d = now.to_zoned(local.clone()).date().checked_add((days + 1).days()).map_err(|e| e.to_string())?;
    d.to_zoned(local.clone()).map(|z| z.timestamp()).map_err(|e| e.to_string())
}

/// The open duties among `issues` that are MUTHUR's `own`: labelled `duty`. Issues labelled `recurring` are occurrences, never duties, even when they
/// also carry `duty` (a task system may copy a parent's labels onto its children: `NewTask::inherit_labels`).
pub fn duties<'a>(issues: &'a [Task], own: &crate::queue::Own) -> Vec<&'a Task> {
    issues.iter().filter(|i| own.contains(&i.id) && !i.closed() && i.has("duty") && !i.has("recurring")).collect()
}

/// Is `i` an occurrence of `duty`: its child, by its ID (`<duty>.<n>`) or its parent.
pub fn is_occurrence(i: &Task, duty: &str) -> bool {
    i.id.strip_prefix(duty).is_some_and(|r| r.starts_with('.')) || i.parent.as_deref() == Some(duty)
}

pub fn occurrences(duty: &Task, issues: &[Task], since: &Timestamp, now: &Timestamp, days: i64, local: &TimeZone) -> Vec<Value> {
    let (id, title) = (duty.id.as_str(), duty.title.as_str());
    let schedule = duty.meta("schedule").unwrap_or("");
    let err = |e: String| vec![json!({"duty_id": id, "title": title, "error": e})];
    let sched = match parse_schedule(schedule) {
        Ok(s) => s,
        Err(e) => return err(e),
    };
    let dues = match window_end(now, days, local).and_then(|until| due_dates(&sched, since, &until, local)) {
        Ok(d) => d,
        Err(e) => return err(e),
    };
    // prep window: weekly duties with prepare_from open on that weekday; everything else on the due day itself
    let prep = if sched.weekly { duty.meta("prepare_from").and_then(day_index) } else { None };
    let born = duty.created_at.as_deref().and_then(|c| parse_ts(c, local).ok());
    let mut out = vec![];
    for due in dues.into_iter().filter(|d| born.is_none_or(|b| d.timestamp() >= b)) {
        let suffix = format!(" {}", due.date());
        let hits: Vec<&Task> = issues.iter().filter(|i| is_occurrence(i, id) && i.title.ends_with(&suffix)).collect();
        let hit = hits.iter().find(|i| i.closed()).or(hits.first()).copied();
        let closed = hit.is_some_and(|i| i.closed());
        let today = now.to_zoned(due.time_zone().clone()).date();
        let state = if closed {
            "done"
        } else if due.date() < today {
            "missed"
        } else if hit.is_some() {
            "open"
        } else {
            "missing"
        };
        let opens = match prep {
            Some(p) => {
                let back = (due.weekday().to_monday_zero_offset() as i64 - p as i64).rem_euclid(7);
                due.date().checked_sub(back.days()).ok()
            }
            None => Some(due.date()),
        };
        let window = !closed && opens.is_some_and(|o| today >= o);
        out.push(json!({"duty_id": id, "title": title, "due": fmt(&due), "state": state,
            "issue_id": hit.map(|i| i.id.as_str()), "prep_window_open": window}));
    }
    out
}

/// Next due date of a reminder 'when' (YYYY-MM-DD, 'weekly Fri', 'monthly 1'), from today on.
fn next_due(when: &str, today: Date) -> Option<Date> {
    let lw = when.to_lowercase();
    if let Ok(d) = when.parse::<Date>() {
        return Some(d);
    }
    if lw.starts_with("weekly") {
        let wd = when.split_whitespace().nth(1).and_then(day_index)?;
        let add = (wd as i64 - today.weekday().to_monday_zero_offset() as i64).rem_euclid(7);
        return today.checked_add(add.days()).ok();
    }
    if lw.starts_with("monthly") {
        let n: i8 = when.chars().filter(char::is_ascii_digit).collect::<String>().parse().ok().filter(|n| (1..=31).contains(n))?;
        let mut d = today.first_of_month();
        for _ in 0..2 {
            let c = d.with().day(n.min(d.days_in_month())).build().ok()?;
            if c >= today {
                return Some(c);
            }
            d = d.checked_add(1.month()).ok()?;
        }
    }
    None
}

pub(super) fn reminders(entries: &[(Value, Value)], now: &Timestamp, days: i64, local: &TimeZone) -> Vec<Value> {
    let today = now.to_zoned(local.clone()).date();
    let end = today.checked_add(days.days()).unwrap_or(today);
    let mut out = vec![];
    for (index, r) in entries {
        let when = r["when"].as_str().unwrap_or("").trim().to_string();
        if let Some(n) = next_due(&when, today).filter(|n| *n <= end) {
            out.push(json!({"index": index, "when": when, "what": r["what"], "project": r["project"],
                "next_due": n.to_string(), "overdue": n < today}));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_system::task;

    fn run(sched: &str, from: &str, to: &str) -> Vec<String> {
        let (a, b) = (from.parse::<Timestamp>().unwrap(), to.parse::<Timestamp>().unwrap());
        let s = parse_schedule(sched).unwrap();
        due_dates(&s, &a, &b, &TimeZone::UTC).unwrap().iter().map(|z| z.strftime("%a %m-%d %H:%M").to_string()).collect()
    }

    #[test]
    fn weekly_unchanged() {
        // 2026-12-14 is a Monday
        assert_eq!(run("weekly Wed 10:00", "2026-12-14T00:00:00Z", "2026-12-28T00:00:00Z"), ["Wed 12-16 10:00", "Wed 12-23 10:00"]);
    }

    #[test]
    fn weekly_list() {
        assert_eq!(run("weekly Mon,Fri 07:00", "2026-12-14T00:00:00Z", "2026-12-21T12:00:00Z"), ["Mon 12-14 07:00", "Fri 12-18 07:00", "Mon 12-21 07:00"]);
    }

    #[test]
    fn weekdays_skip_weekend() {
        assert_eq!(run("weekdays 07:00", "2026-12-17T00:00:00Z", "2026-12-22T00:00:00Z"), ["Thu 12-17 07:00", "Fri 12-18 07:00", "Mon 12-21 07:00"]);
    }

    #[test]
    fn daily_every_day() {
        assert_eq!(run("daily 07:00", "2026-12-18T00:00:00Z", "2026-12-21T00:00:00Z").len(), 3);
        assert_eq!(run("daily", "2026-12-18T00:00:00Z", "2026-12-19T01:00:00Z"), ["Fri 12-18 00:00", "Sat 12-19 00:00"]);
    }

    #[test]
    fn bad_schedules() {
        for s in [
            "",
            "monthly 1",
            "weekly",
            "weekly Foo",
            "weekly Mon,Foo",
            "weekly Mon 25:00",
            "daily 7:5",
            "daily 12:60",
            "daily 24:00",
            "weekly Mon 10:00 Mars/Base",
            "daily Nowhere/City",
            "daily 10:00 UTC extra",
            "weekly We",
        ] {
            assert!(parse_schedule(s).is_err(), "{s}");
        }
        for s in ["weekly Wed 10:00 America/Chicago", "weekdays 7:00", "daily Europe/Zurich", "weekly monday,FRI 23:59 UTC"] {
            assert!(parse_schedule(s).is_ok(), "{s}");
        }
    }

    fn duty(sched: &str, prep: Option<&str>) -> Value {
        json!({"id": "x-1", "title": "Duty", "status": "open", "labels": ["duty"], "created_at": "2026-01-01T00:00:00Z",
            "metadata": {"schedule": sched, "prepare_from": prep}})
    }

    fn occ(d: &Value, issues: &[Value], now: &str, days: i64) -> Vec<Value> {
        let now: Timestamp = now.parse().unwrap();
        let since = now.checked_sub((14 * 86400).seconds()).unwrap();
        occurrences(&task(d), &issues.iter().map(task).collect::<Vec<_>>(), &since, &now, days, &TimeZone::UTC)
    }

    #[test]
    fn today_past_time_is_missing_not_missed() {
        // Wed 2026-12-16 at 12:00; the 07:00 occurrence today is past its time but the day has not ended
        let o = occ(&duty("daily 07:00", None), &[], "2026-12-16T12:00:00Z", 0);
        let today: Vec<&Value> = o.iter().filter(|r| r["due"].as_str().unwrap().starts_with("2026-12-16")).collect();
        assert_eq!(today.len(), 1);
        assert_eq!(today[0]["state"], "missing");
        assert_eq!(today[0]["prep_window_open"], true);
        // yesterday's is missed; nothing beyond today with --days 0
        assert!(o.iter().any(|r| r["due"].as_str().unwrap().starts_with("2026-12-15") && r["state"] == "missed"));
        assert!(!o.iter().any(|r| r["due"].as_str().unwrap() > "2026-12-17"));
    }

    #[test]
    fn window_ends_at_end_of_local_day() {
        let o = occ(&duty("daily 23:30", None), &[], "2026-12-16T00:10:00Z", 1);
        let dues: Vec<&str> = o.iter().filter(|r| r["state"] != "missed").map(|r| r["due"].as_str().unwrap()).collect();
        assert_eq!(dues, ["2026-12-16T23:30:00+00:00", "2026-12-17T23:30:00+00:00"]);
    }

    #[test]
    fn weekly_without_prepare_from_opens_on_due_day() {
        // Wed 2026-12-16: a Wed duty without prepare_from is open today; a Fri duty is not yet
        let at = |o: Vec<Value>, d: &str| o.into_iter().find(|r| r["due"].as_str().unwrap().starts_with(d)).unwrap()["prep_window_open"].clone();
        assert_eq!(at(occ(&duty("weekly Wed 10:00", None), &[], "2026-12-16T08:00:00Z", 7), "2026-12-16"), true);
        assert_eq!(at(occ(&duty("weekly Fri 10:00", None), &[], "2026-12-16T08:00:00Z", 7), "2026-12-18"), false);
        assert_eq!(at(occ(&duty("weekly Fri 10:00", Some("Mon")), &[], "2026-12-16T08:00:00Z", 7), "2026-12-18"), true);
    }

    #[test]
    fn bad_duty_schedule_is_an_error_entry() {
        let o = occ(&duty("weekly Mon 25:00", None), &[], "2026-12-16T08:00:00Z", 7);
        assert_eq!(o.len(), 1);
        assert!(o[0]["error"].as_str().unwrap().contains("25:00"));
    }

    #[test]
    fn existing_child_counts() {
        let kid = json!({"id": "x-1.3", "title": "Duty 2026-12-16", "status": "open"});
        let o = occ(&duty("daily 07:00", None), &[kid], "2026-12-16T12:00:00Z", 0);
        let t = o.iter().find(|r| r["due"].as_str().unwrap().starts_with("2026-12-16")).unwrap();
        assert_eq!(t["state"], "open");
        assert_eq!(t["issue_id"], "x-1.3");
        // a task system without dotted IDs says it with the parent; x-10.1 is another duty's
        let t = |id: &str, parent: &str| task(&json!({"id": id, "parent": parent}));
        assert!(is_occurrence(&t("77", "x-1"), "x-1") && !is_occurrence(&t("x-10.1", "x-10"), "x-1") && !is_occurrence(&t("x-1", ""), "x-1"));
    }

    #[test]
    fn duties_skip_occurrences() {
        let issues = [
            duty("daily", None),
            json!({"id": "x-1.1", "title": "Duty 2026-12-16", "status": "open", "labels": ["duty", "recurring"], "metadata": null}),
            json!({"id": "x-1.2", "title": "Duty 2026-12-17", "status": "open", "labels": ["recurring"]}),
            json!({"id": "x-2", "title": "Old", "status": "closed", "labels": ["duty"]}),
            json!({"id": "x-3", "title": "Of another MUTHUR", "status": "open", "labels": ["duty"]}),
        ]
        .map(|i| task(&i));
        let ids: Vec<&str> = duties(&issues, &["x-1", "x-1.1", "x-1.2", "x-2"].map(String::from).into()).iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["x-1"]);
    }

    #[test]
    fn reminder_next_due() {
        let today: Date = "2026-12-16".parse().unwrap();
        assert_eq!(next_due("monthly 0", today), None);
        assert_eq!(next_due("monthly 31", today).unwrap().to_string(), "2026-12-31");
        assert_eq!(next_due("weekly Fri", today).unwrap().to_string(), "2026-12-18");
    }
}
