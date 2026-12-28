//! The decision logic for typing into the MUTHUR terminal.

/// Without hooks: the screen must have been still for this long.
pub const QUIET_SECS: f32 = 3.0;

/// What the app knows when it considers typing into the terminal.
#[derive(Clone, Debug, Default)]
pub struct Gate<'a> {
    pub alive: bool,
    /// MUTHUR session state in sessions.json: starting | busy | idle | waiting | ended ("" = none registered).
    pub state: &'a str,
    /// The user typed or pasted since the session last went busy.
    pub draft_dirty: bool,
    /// The cursor stands right behind Claude's prompt glyph with nothing typed (and the view is at the bottom).
    pub prompt_empty: bool,
    /// Seconds the terminal grid has not changed.
    pub quiet_secs: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Send,
    NotRunning,
    /// A permission prompt or other dialog waits for the user.
    Waiting,
    /// The user has typed since the last prompt submit.
    Draft,
    Busy,
    /// No hooks yet and the screen does not show an empty prompt at rest.
    NotIdle,
}

/// (a) idle (hooks; else an empty prompt line at rest for 3 s), (b) no keystrokes from the user since the last submit,
/// (c) no permission or dialog wait.
pub fn decide(g: &Gate) -> Verdict {
    if !g.alive || g.state == "ended" {
        return Verdict::NotRunning;
    }
    if g.state == "waiting" {
        return Verdict::Waiting;
    }
    if g.draft_dirty {
        return Verdict::Draft;
    }
    match g.state {
        // hooks say idle, but text on the prompt line is somebody's draft the app may not have seen (paste, drop, older typing)
        "idle" if g.prompt_empty => Verdict::Send,
        "idle" => Verdict::Draft,
        "busy" => Verdict::Busy,
        _ if g.prompt_empty && g.quiet_secs >= QUIET_SECS => Verdict::Send,
        _ => Verdict::NotIdle,
    }
}

/// Is the cursor line Claude's prompt with nothing typed? The text before the cursor (box border removed) must be only
/// the prompt glyph; placeholder hints stand after the cursor and do not count.
pub fn prompt_line_empty(lines: &[String], (col, row): (u16, u16), scrolled_up: usize) -> bool {
    if scrolled_up > 0 {
        return false;
    }
    let Some(line) = lines.get(row as usize) else {
        return false;
    };
    let before: String = line.chars().take(col as usize).collect();
    let t = before.trim_matches(|c: char| c.is_whitespace() || "│┃║|".contains(c));
    ["❯", ">", "›"].contains(&t)
}

/// A response MUTHUR has not been told about.
#[derive(Clone, Debug, PartialEq)]
pub struct Pending {
    pub id: String,
    pub age_secs: u64,
}

/// Ids to announce: all pending ones once the oldest has waited `after` seconds (ignoring ids already sent).
pub fn due_ids(pending: &[Pending], sent: &[String], after: u64) -> Vec<String> {
    let open: Vec<&Pending> = pending.iter().filter(|p| !sent.contains(&p.id)).collect();
    if open.iter().any(|p| p.age_secs >= after) {
        open.iter().map(|p| p.id.clone()).collect()
    } else {
        vec![]
    }
}

pub fn notify_line(ids: &[String]) -> String {
    format!("[mu-app] New responses waiting: {}. Steps: mu help requests.", ids.join(", "))
}

pub fn age_secs(recorded_at: &str, now: i64) -> Option<u64> {
    recorded_at.parse::<jiff::Timestamp>().ok().map(|t| (now - t.as_second()).max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(state: &'static str) -> Gate<'static> {
        Gate { alive: true, state, ..Default::default() }
    }
    #[test]
    fn idle_hook_state_allows_sending() {
        let idle = Gate { prompt_empty: true, ..g("idle") };
        assert_eq!(decide(&idle), Verdict::Send);
        assert_eq!(decide(&g("idle")), Verdict::Draft, "idle by the hooks, but the prompt line holds text");
        assert_eq!(decide(&g("busy")), Verdict::Busy);
        assert_eq!(decide(&g("waiting")), Verdict::Waiting);
        assert_eq!(decide(&g("ended")), Verdict::NotRunning);
        assert_eq!(decide(&Gate { alive: false, state: "idle", ..Default::default() }), Verdict::NotRunning);
    }
    #[test]
    fn a_draft_or_a_permission_wait_always_blocks() {
        assert_eq!(decide(&Gate { draft_dirty: true, ..g("idle") }), Verdict::Draft);
        assert_eq!(decide(&Gate { draft_dirty: true, prompt_empty: true, quiet_secs: 99.0, ..g("starting") }), Verdict::Draft);
        assert_eq!(decide(&Gate { prompt_empty: true, quiet_secs: 99.0, ..g("waiting") }), Verdict::Waiting);
    }
    #[test]
    fn without_hooks_the_screen_decides() {
        for state in ["", "starting"] {
            assert_eq!(decide(&g(state)), Verdict::NotIdle);
            assert_eq!(decide(&Gate { prompt_empty: true, quiet_secs: 2.9, ..g(state) }), Verdict::NotIdle, "not still long enough");
            assert_eq!(decide(&Gate { prompt_empty: false, quiet_secs: 9.0, ..g(state) }), Verdict::NotIdle, "no empty prompt");
            assert_eq!(decide(&Gate { prompt_empty: true, quiet_secs: 3.0, ..g(state) }), Verdict::Send);
        }
    }

    fn lines(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }
    #[test]
    fn prompt_line_detection() {
        let l = lines(&["welcome", "│ ❯ Try \"fix lint errors\"", "? for shortcuts"]);
        assert!(prompt_line_empty(&l, (4, 1), 0), "cursor right behind the glyph; the placeholder is after it");
        assert!(!prompt_line_empty(&lines(&["│ ❯ hello"]), (9, 0), 0), "something typed");
        assert!(prompt_line_empty(&lines(&["> "]), (2, 0), 0));
        assert!(!prompt_line_empty(&l, (4, 1), 3), "scrolled up: the grid is not the live screen");
        assert!(!prompt_line_empty(&l, (0, 9), 0), "cursor outside the grid");
        assert!(!prompt_line_empty(&lines(&["C:\\x>"]), (5, 0), 0), "a shell prompt is not Claude's");
    }
    #[test]
    fn announce_after_sixty_seconds() {
        let p = |id: &str, a| Pending { id: id.into(), age_secs: a };
        assert!(due_ids(&[p("r1", 59)], &[], 60).is_empty());
        assert_eq!(due_ids(&[p("r1", 61), p("r2", 5)], &[], 60), ["r1", "r2"], "all pending ones, once the oldest is due");
        assert!(due_ids(&[p("r1", 90)], &["r1".into()], 60).is_empty(), "already typed");
        assert_eq!(notify_line(&["r12".into(), "r13".into()]), "[mu-app] New responses waiting: r12, r13. Steps: mu help requests.");
    }
}
