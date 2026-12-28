//! Motion: the preview's fade and rise, the Answered highlight and the Running dot's pulse, all off when the
//! system is set to show no animations (Windows: Settings > Accessibility > Visual effects > Animation effects).
use crate::platform::reduced_motion;
use std::time::{Duration, Instant};

/// The preview fades in and rises 4 px.
pub const PREVIEW: f32 = 0.14;
pub const RISE: f32 = 4.0;
/// The Answered header's highlight after a decision.
pub const FLASH: Duration = Duration::from_millis(2400);
/// The Running dot's pulse period.
pub const PULSE: f32 = 1.2;

/// Fast at first, then settling: `t` and the result run from 0 to 1.
pub fn ease(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

/// The reduced-motion setting, re-read every few seconds (it can change while the app runs).
pub struct Motion {
    reduced: bool,
    read_at: Instant,
}

impl Default for Motion {
    fn default() -> Self {
        Motion { reduced: reduced_motion() || forced(), read_at: Instant::now() }
    }
}

/// MU_REDUCED_MOTION=1 forces it (for checks without changing the setting of the system).
fn forced() -> bool {
    std::env::var("MU_REDUCED_MOTION").is_ok_and(|v| v == "1")
}

impl Motion {
    pub fn reduced(&mut self) -> bool {
        if self.read_at.elapsed() > Duration::from_secs(5) {
            self.reduced = reduced_motion() || forced();
            self.read_at = Instant::now();
        }
        self.reduced
    }
}

/// Strength of the highlight `since` ago: 1 at the start, fading to 0 over `FLASH`; 0 when motion is reduced (no fade).
pub fn flash_alpha(since: Duration, reduced: bool) -> f32 {
    if reduced || since >= FLASH {
        return 0.0;
    }
    1.0 - since.as_secs_f32() / FLASH.as_secs_f32()
}

/// The pulse ring at `t` seconds: (radius growth 0..6 px, alpha 0.45..0).
pub fn pulse(t: f32) -> (f32, f32) {
    let f = (t % PULSE) / PULSE;
    (6.0 * f, 0.45 * (1.0 - f))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_highlight_fades_and_is_off_with_reduced_motion() {
        assert_eq!(flash_alpha(Duration::ZERO, false), 1.0);
        assert!((flash_alpha(Duration::from_millis(1200), false) - 0.5).abs() < 1e-3);
        assert_eq!(flash_alpha(FLASH, false), 0.0);
        assert_eq!(flash_alpha(Duration::ZERO, true), 0.0);
    }

    #[test]
    fn the_pulse_repeats() {
        assert_eq!(pulse(0.0), (0.0, 0.45));
        let (r, a) = pulse(0.6);
        assert!((r - 3.0).abs() < 1e-3 && (a - 0.225).abs() < 1e-3);
        assert_eq!(pulse(1.2).0, pulse(0.0).0);
    }
}
