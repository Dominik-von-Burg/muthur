//! Live token counts per task, for the Running column: once a second the core says each task's total. Each task keeps 20 one-second buckets of new tokens: the activity graph, the rate and the pulse of its dot.
use eframe::egui;
use mu_core::observe::TaskKey;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

/// Buckets kept per task (one per second).
pub const BUCKETS: usize = 20;
/// The rate is the average of the newest buckets, per minute.
const RATE_OF: usize = 10;
/// Tokens in one of the newest buckets make the dot pulse.
const LIVE_OF: usize = 3;

/// One task's numbers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TaskLive {
    /// Tokens processed over all its worker sessions.
    pub total: u64,
    /// New tokens per second, oldest first, at most `BUCKETS`.
    pub hist: VecDeque<u64>,
    /// Its agent CLI reports no usage: there is no number, not even 0.
    pub unknown: bool,
}

impl TaskLive {
    /// Tokens a minute over the last `RATE_OF` seconds (0 when nothing arrived).
    pub fn rate(&self) -> f64 {
        let n = self.hist.len().min(RATE_OF);
        if n == 0 {
            return 0.0;
        }
        self.hist.iter().rev().take(n).sum::<u64>() as f64 / n as f64 * 60.0
    }

    /// Tokens arrived in the last few seconds.
    pub fn live(&self) -> bool {
        self.hist.iter().rev().take(LIVE_OF).any(|v| *v > 0)
    }

    /// The total for the row: a number, or a dash when there is none.
    pub fn total_text(&self) -> String {
        match self.total {
            _ if self.unknown => "–".into(),
            0 => "0".into(),
            n => fmt_k(n as f64),
        }
    }

    /// Add one second: `total` is the new count. The first reading adds no bucket of its own history.
    pub fn push(&mut self, total: u64, first: bool) {
        let delta = if first { 0 } else { total.saturating_sub(self.total) };
        self.total = total;
        self.hist.push_back(delta);
        while self.hist.len() > BUCKETS {
            self.hist.pop_front();
        }
    }
}

pub type Shared = Arc<Mutex<HashMap<TaskKey, TaskLive>>>;

/// "45.9k", "385k", "1.2M"; tokens under 100k keep one decimal (the reference's format).
pub fn fmt_k(n: f64) -> String {
    if n >= 1e6 {
        format!("{:.1}M", n / 1e6)
    } else if n >= 1e5 {
        format!("{}k", (n / 1000.0).round())
    } else {
        format!("{:.1}k", n / 1000.0)
    }
}

/// Follow the tokens of the workers until the app ends.
pub fn start(ctx: egui::Context) -> Shared {
    let shared: Shared = Arc::default();
    let out = shared.clone();
    if let Some(core) = crate::client::observe() {
        core.follow_usage(move |totals| {
            let mut g = out.lock().unwrap_or_else(|e| e.into_inner());
            let old = g.clone();
            for (key, (total, unknown)) in totals {
                let first = !g.contains_key(key);
                let t = g.entry(key.clone()).or_default();
                t.push(*total, first);
                t.unknown = *unknown;
            }
            let changed = *g != old;
            drop(g);
            if changed {
                ctx.request_repaint();
            }
        });
    }
    shared
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_rate_and_pulse() {
        let mut t = TaskLive::default();
        t.push(50_000, true);
        assert_eq!((t.total, t.hist.iter().sum::<u64>()), (50_000, 0), "the first reading is no burst");
        assert!(!t.live() && t.rate() == 0.0);
        t.push(50_600, false);
        assert!(t.live());
        assert_eq!(t.rate(), 600.0 / 2.0 * 60.0);
        for _ in 0..30 {
            t.push(50_600, false);
        }
        assert_eq!(t.hist.len(), BUCKETS, "20 one-second buckets");
        assert!(!t.live() && t.rate() == 0.0);
    }

    #[test]
    fn token_format_follows_the_reference() {
        assert_eq!(fmt_k(45_210.0), "45.2k");
        assert_eq!(fmt_k(385_000.0), "385k");
        assert_eq!(fmt_k(2_100.0), "2.1k");
        assert_eq!(fmt_k(1_250_000.0), "1.2M");
    }

    #[test]
    fn no_usage_is_not_zero() {
        let t = |total, unknown| TaskLive { total, unknown, ..Default::default() }.total_text();
        assert_eq!((t(0, false), t(45_210, false), t(0, true)), ("0".into(), "45.2k".into(), "–".into()));
    }
}
