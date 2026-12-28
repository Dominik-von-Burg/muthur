//! Development aid for checking the window without clicking through it: `MU_APP_SCREENSHOT=<a.png>@<secs>[,<b.png>@<secs>...]`
//! saves the window's own frame at those times (seconds after start), then closes the window. Nothing else on the screen
//! is captured. `MU_APP_CLICKS=<x>,<y>@<secs>[;...]` clicks inside the window at those times (synthetic input given to
//! the window only, never the system's mouse), and `MU_APP_CLICKS=key:Escape@<secs>` presses a key and
//! `MU_APP_CLICKS=scroll:<x>,<y>,<dy>@<secs>` turns the wheel over that point (negative `dy` scrolls down);
//! `press:`, `move:` and `release:<x>,<y>` make a drag; `type:<text>` types into the field that has the keyboard (no `;` or `@` in it).
//! `MU_APP_ZOOM=1.5` draws everything larger, as display scaling does. Unset in normal use.
use eframe::egui;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub struct Shots {
    plan: Vec<(PathBuf, Duration)>,
    /// Screenshots were asked for: the window closes itself after the last one.
    planned: bool,
    clicks: Vec<(Input, Duration)>,
    zoom: Option<f32>,
    start: Instant,
}

/// One synthetic input.
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    Click(f32, f32),
    /// The parts of a drag.
    Press(f32, f32),
    Move(f32, f32),
    Release(f32, f32),
    Key(egui::Key),
    Scroll(f32, f32, f32),
    Type(String),
}

/// "710,639@10;key:Escape@12" -> [(Click(710, 639), 10 s), (Key(Escape), 12 s)].
pub fn parse_clicks(spec: &str) -> Vec<(Input, Duration)> {
    spec.split(';')
        .filter_map(|s| {
            let (what, t) = s.trim().rsplit_once('@')?;
            let t = Duration::from_secs_f32(t.parse().ok()?);
            let input = if let Some(k) = what.strip_prefix("key:") {
                Input::Key(egui::Key::from_name(k)?)
            } else if let Some(t) = what.strip_prefix("type:") {
                Input::Type(t.to_string())
            } else if let Some(s) = what.strip_prefix("scroll:") {
                let v: Vec<f32> = s.split(',').map(|n| n.trim().parse().ok()).collect::<Option<_>>()?;
                match v[..] {
                    [x, y, dy] => Input::Scroll(x, y, dy),
                    _ => return None,
                }
            } else {
                let (kind, at) = what.split_once(':').unwrap_or(("", what));
                let (x, y) = at.split_once(',')?;
                let (x, y) = (x.trim().parse().ok()?, y.trim().parse().ok()?);
                match kind {
                    "" => Input::Click(x, y),
                    "press" => Input::Press(x, y),
                    "move" => Input::Move(x, y),
                    "release" => Input::Release(x, y),
                    _ => return None,
                }
            };
            Some((input, t))
        })
        .collect()
}

/// "a.png@8,b.png@12" -> [(a.png, 8 s), (b.png, 12 s)]; a missing time means 8 s.
pub fn parse(spec: &str) -> Vec<(PathBuf, Duration)> {
    spec.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| match s.rsplit_once('@') {
            Some((p, t)) if t.parse::<f32>().is_ok() => (PathBuf::from(p), Duration::from_secs_f32(t.parse::<f32>().unwrap_or(8.0))),
            _ => (PathBuf::from(s), Duration::from_secs(8)),
        })
        .collect()
}

impl Shots {
    pub fn from_env() -> Shots {
        let plan = std::env::var("MU_APP_SCREENSHOT").map(|s| parse(&s)).unwrap_or_default();
        let clicks = std::env::var("MU_APP_CLICKS").map(|s| parse_clicks(&s)).unwrap_or_default();
        let zoom = std::env::var("MU_APP_ZOOM").ok().and_then(|z| z.parse().ok());
        Shots { planned: !plan.is_empty(), plan, clicks, zoom, start: Instant::now() }
    }

    /// Feed the due synthetic inputs to this frame (from `eframe::App::raw_input_hook`).
    pub fn input(&mut self, raw: &mut egui::RawInput) {
        if self.clicks.first().is_none_or(|(_, t)| *t > self.start.elapsed()) {
            return;
        }
        let (what, _) = self.clicks.remove(0);
        match what {
            Input::Click(x, y) => {
                let pos = egui::pos2(x, y);
                raw.events.push(egui::Event::PointerMoved(pos));
                for pressed in [true, false] {
                    raw.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() });
                }
            }
            Input::Move(x, y) => raw.events.push(egui::Event::PointerMoved(egui::pos2(x, y))),
            Input::Press(x, y) | Input::Release(x, y) => {
                let pos = egui::pos2(x, y);
                raw.events.push(egui::Event::PointerMoved(pos));
                raw.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: matches!(what, Input::Press(..)), modifiers: Default::default() });
            }
            Input::Scroll(x, y, dy) => {
                raw.events.push(egui::Event::PointerMoved(egui::pos2(x, y)));
                raw.events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, dy),
                    modifiers: Default::default(),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                });
            }
            Input::Type(text) => raw.events.push(egui::Event::Text(text)),
            Input::Key(key) => {
                for pressed in [true, false] {
                    raw.events.push(egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Default::default() });
                }
            }
        }
    }

    /// The last screenshot is taken and the window closes itself: nobody is there to be asked about it.
    pub fn closing(&self) -> bool {
        self.planned && self.plan.is_empty()
    }

    /// Call once per frame.
    pub fn tick(&mut self, ctx: &egui::Context) {
        if let Some(z) = self.zoom.take() {
            ctx.set_zoom_factor(z);
        }
        if !self.clicks.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        if self.plan.is_empty() {
            return;
        }
        if self.plan[0].1 <= self.start.elapsed() {
            let (path, _) = self.plan.remove(0);
            let last = self.plan.is_empty();
            let c = ctx.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |image| {
                let rgba: Vec<u8> = image.pixels.iter().flat_map(|px| px.to_array()).collect();
                if let Ok(png) = crate::mu::encode_png(image.size[0] as u32, image.size[1] as u32, &rgba) {
                    let _ = std::fs::write(&path, png);
                }
                if last {
                    c.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                c.request_repaint();
            })));
        }
        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plan_reads_paths_and_times() {
        let p = parse("a.png@2, C:\\x\\b.png@3.5,c.png");
        assert_eq!(p[0], (PathBuf::from("a.png"), Duration::from_secs(2)));
        assert_eq!(p[1], (PathBuf::from("C:\\x\\b.png"), Duration::from_secs_f32(3.5)));
        assert_eq!(p[2], (PathBuf::from("c.png"), Duration::from_secs(8)));
        assert!(parse("").is_empty());
    }

    #[test]
    fn clicks_and_keys_are_read_in_order() {
        let c = parse_clicks("710,639@10; key:Escape@12.5;bad@1;1,2@x;scroll:5,6,-200@13;scroll:5,6@14;press:1,2@15;hop:1,2@16;type:Why not both?@17");
        assert_eq!(
            c,
            [
                (Input::Click(710.0, 639.0), Duration::from_secs(10)),
                (Input::Key(egui::Key::Escape), Duration::from_secs_f32(12.5)),
                (Input::Scroll(5.0, 6.0, -200.0), Duration::from_secs(13)),
                (Input::Press(1.0, 2.0), Duration::from_secs(15)),
                (Input::Type("Why not both?".into()), Duration::from_secs(17))
            ]
        );
    }
}
