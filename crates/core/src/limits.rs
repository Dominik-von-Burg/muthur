//! The limits of the user's plan (5-hour session, 7-day weekly) reported by its agent CLI. The app and
//! `mu usage --limits` read the latest values from state/limits.json.
use crate::status::state_dir;
use crate::store;
use serde_json::{json, Value};
use std::path::Path;

pub const FILE: &str = "limits.json";
pub const SESSION_SECS: i64 = 5 * 3600;
pub const WEEK_SECS: i64 = 7 * 86400;

#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    pub name: &'static str,
    pub used_pct: f64,
    pub resets_at: Option<i64>,
    pub len_secs: i64,
}

/// What a CLI says about the plan. None: it did not say it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub session: Option<Used>,
    pub week: Option<Used>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Used {
    pub percent: f64,
    /// Unix time.
    pub resets_at: Option<i64>,
}

impl Window {
    pub fn left_pct(&self) -> f64 {
        (100.0 - self.used_pct).clamp(0.0, 100.0)
    }
    pub fn active(&self, now: i64) -> bool {
        self.resets_at.is_none_or(|at| at > now)
    }
    /// Where usage should be (percent of the window elapsed), 0..100.
    pub fn pace_pct(&self, now: i64) -> Option<f64> {
        let left = self.resets_at?.saturating_sub(now).clamp(0, self.len_secs);
        Some(100.0 * (1.0 - left as f64 / self.len_secs as f64))
    }
    pub fn resets_in(&self, now: i64) -> Option<String> {
        Some(reset_text(self.resets_at?.saturating_sub(now).max(0)))
    }
    pub fn line(&self, now: i64) -> String {
        let mut line = format!("{}: {:.0}% left", self.name, self.left_pct());
        if let (Some(pace), Some(reset)) = (self.pace_pct(now), self.resets_in(now)) {
            line += &format!(", pace {pace:.0}% used, resets in {reset}");
        }
        line
    }
}

/// "3h 22m", "1d 1h", "12m".
pub fn reset_text(secs: i64) -> String {
    let (d, h, m) = (secs / 86400, secs % 86400 / 3600, secs % 3600 / 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}

/// Windows in the stored file; windows that already reset (or are malformed) are left out.
pub fn windows(rl: &Value, now: i64) -> Vec<Window> {
    [("Session", "five_hour", SESSION_SECS), ("Weekly", "seven_day", WEEK_SECS)]
        .iter()
        .filter_map(|(name, key, len)| {
            let w = &rl[*key];
            let window = Window { name, used_pct: w["used_percentage"].as_f64()?, resets_at: w["resets_at"].as_i64(), len_secs: *len };
            window.active(now).then_some(window)
        })
        .collect()
}

/// Keep what the CLI said last.
pub fn store(home: &Path, plan: &Plan, now: i64) {
    let window = |u: &Option<Used>| u.map(|u| json!({"used_percentage": u.percent, "resets_at": u.resets_at}));
    let v = json!({"five_hour": window(&plan.session), "seven_day": window(&plan.week), "recorded_at": now});
    let bytes = v.to_string().into_bytes();
    store::later(&state_dir(home).join(FILE), v, bytes);
}

/// (windows still running, age in seconds of the stored values); None when nothing was stored yet.
pub fn load(home: &Path, now: i64) -> Option<(Vec<Window>, i64)> {
    let v = store::read(&state_dir(home).join(FILE), |t| Ok(t.and_then(|t| serde_json::from_str(t).ok()).unwrap_or(Value::Null))).ok()?;
    if v.is_null() {
        return None;
    }
    Some((windows(&v, now), (now - v["recorded_at"].as_i64().unwrap_or(now)).max(0)))
}

pub fn text(home: &Path, now: i64) -> String {
    match load(home, now) {
        Some((w, _)) if w.is_empty() => "limits: no active windows reported".into(),
        Some((w, age)) => {
            let mut s = w.iter().map(|w| w.line(now)).collect::<Vec<_>>().join("\n");
            s += &format!("\n(as of {} ago)", reset_text(age));
            s
        }
        None => "limits: none reported yet".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored() -> Value {
        json!({"five_hour": {"used_percentage": 21.0, "resets_at": 10_000 + 12_000}, "seven_day": {"used_percentage": 54.0, "resets_at": 10_000 + 90_000}})
    }

    #[test]
    fn windows_pace_and_countdown() {
        let w = windows(&stored(), 10_000);
        assert_eq!(w.len(), 2);
        assert_eq!(w[0].left_pct(), 79.0);
        assert_eq!(w[0].resets_in(10_000).as_deref(), Some("3h 20m"));
        assert!((w[0].pace_pct(10_000).unwrap() - 100.0 * 6000.0 / 18000.0).abs() < 1e-9);
        assert_eq!(w[1].resets_in(10_000).as_deref(), Some("1d 1h"));
        assert_eq!(w[1].left_pct(), 46.0);
    }

    #[test]
    fn expired_or_missing_windows_are_dropped() {
        assert!(windows(&stored(), 200_000).is_empty());
        assert!(windows(&json!({"five_hour": {"resets_at": 100}}), 0).is_empty());
    }

    #[test]
    fn store_and_load_roundtrip() {
        let d = std::env::temp_dir().join(format!("mu-limits-{}", std::process::id()));
        std::fs::remove_dir_all(&d).ok();
        assert!(load(&d, 0).is_none());
        store(&d, &Plan { session: Some(Used { percent: 21.0, resets_at: Some(22_000) }), week: Some(Used { percent: 54.0, resets_at: Some(100_000) }) }, 10_000);
        let (w, age) = load(&d, 10_060).unwrap();
        assert_eq!((w.len(), age), (2, 60));
        assert!(text(&d, 10_060).contains("Session: 79% left"));
        std::fs::remove_dir_all(&d).ok();
    }
}
