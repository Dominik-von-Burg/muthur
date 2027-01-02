//! Before the window closes, and when MUTHUR finished a shutdown (`mu shutdown done`): ask the user when MUTHUR or a worker is
//! busy, then let the core stop the workers, and name those that did not end. What a worker is and how it is stopped is the
//! core's (`mu_core::agents::closing`); this follows its answers.
use crate::client::{self, Instruction};
use crate::theme::{big_button, card_frame, semi, Pal, BODY, SMALL};
use eframe::egui::{self, Id, RichText};
use mu_core::agents::closing::{Left, Running, Stopped};
use std::sync::mpsc::{channel, Receiver};

/// At most this many workers are named; the rest is counted.
const NAMED: usize = 8;

/// What closes once the workers are stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Window,
    /// The MUTHUR session alone; the window stays.
    Session,
}

#[derive(Debug, PartialEq)]
enum Step {
    /// The core looks which workers run.
    Looking,
    /// The user decides. The error: it could not be found out.
    Asking(Result<Vec<Running>, String>),
    Stopping,
    /// These may still run: the user decides.
    Remaining(Vec<Left>),
    /// The user keeps MUTHUR open; the core is being told.
    Staying,
}

/// The core's answer to a step.
enum Answer {
    Looked(Result<Vec<Running>, String>),
    Stopped(Result<Stopped, String>),
    Stayed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// `now`: the user does not wait for what still runs.
    Close { what: What, now: bool },
    /// The user keeps it open.
    Stay,
}

pub struct Closing {
    pub what: What,
    /// MUTHUR was in the middle of a turn when the user closed the window.
    working: bool,
    step: Step,
    rx: Receiver<Answer>,
}

fn ask(ctx: &egui::Context, work: impl FnOnce() -> Answer + Send + 'static) -> Receiver<Answer> {
    let (tx, rx) = channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(work());
        ctx.request_repaint();
    });
    rx
}

impl Closing {
    pub fn begin(ctx: &egui::Context, what: What, working: bool) -> Closing {
        let rx = ask(ctx, || Answer::Looked(client::read(Instruction::Closing)));
        Closing { what, working, step: Step::Looking, rx }
    }

    /// The window is to close too, after a closing that began with the session alone.
    pub fn window_too(&mut self) {
        self.what = What::Window;
    }

    fn stop(&mut self, ctx: &egui::Context) {
        self.step = Step::Stopping;
        self.rx = ask(ctx, || Answer::Stopped(client::read(Instruction::StopWorkers)));
    }

    fn stay(&mut self, ctx: &egui::Context) {
        self.step = Step::Staying;
        self.rx = ask(ctx, || {
            let _ = client::submit(Instruction::KeepOpen);
            Answer::Stayed
        });
    }

    /// Take the core's answer. Some: it is over. Called for a minimized window too.
    pub fn poll(&mut self, ctx: &egui::Context) -> Option<Outcome> {
        match self.rx.try_recv().ok()? {
            Answer::Looked(l) => {
                if self.working || l.as_ref().map_or(true, |l| l.iter().any(|w| w.busy)) {
                    self.step = Step::Asking(l);
                } else {
                    self.stop(ctx);
                }
                None
            }
            Answer::Stopped(r) => {
                let left = r.map_or_else(|why| vec![Left { project: String::new(), task: "The workers".into(), why }], |s| s.left);
                if left.is_empty() {
                    return Some(Outcome::Close { what: self.what, now: false });
                }
                self.step = Step::Remaining(left);
                None
            }
            Answer::Stayed => Some(Outcome::Stay),
        }
    }

    /// The user has to decide something: the window must be seen.
    pub fn asks(&self) -> bool {
        matches!(self.step, Step::Asking(_) | Step::Remaining(_))
    }

    /// Over everything else. Some: the user does not wait for the workers.
    /// `title`: of a task, by project and id.
    pub fn ui(&mut self, ctx: &egui::Context, p: &Pal, title: impl Fn(&str, &str) -> Option<String>) -> Option<Outcome> {
        let name = |task: &str, project: &str| name(task, project, title(project, task));
        let session = self.what == What::Session;
        let (keep, anyway) = if session { ("Keep working", "Stop anyway") } else { ("Keep open", "Close anyway") };
        let (head, text, names, buttons) = match &self.step {
            Step::Looking => (LOOKING.to_string(), String::new(), vec![], vec![]),
            Step::Asking(l) => {
                let (title, text) = question(self.working, l, session);
                let busy = l.iter().flatten().filter(|w| w.busy).map(|w| name(&w.task, &w.project)).collect();
                (title, text, busy, vec![(keep, true), (anyway, false)])
            }
            Step::Stopping => (STOPPING.to_string(), STOPPING_TEXT.to_string(), vec![], vec![(if session { "Stop now" } else { "Close now" }, false)]),
            Step::Remaining(l) => (
                REMAINING.to_string(),
                REMAINING_TEXT.to_string(),
                l.iter().map(|w| format!("{}: {}", name(&w.task, &w.project), w.why.replace('`', ""))).collect(),
                vec![(keep, true), (anyway, false)],
            ),
            Step::Staying => return None,
        };
        let mut clicked = None;
        let frame = card_frame(p).inner_margin(egui::Margin::same(22));
        let modal = egui::Modal::new(Id::unique("closing")).frame(frame).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.spacing_mut().item_spacing.y = 10.0;
            ui.label(semi(head).size(BODY).color(p.text));
            for n in names.iter().take(NAMED) {
                ui.label(RichText::new(n).size(SMALL).color(p.text));
            }
            if names.len() > NAMED {
                ui.label(RichText::new(format!("and {} more", names.len() - NAMED)).size(SMALL).color(p.text));
            }
            if !text.is_empty() {
                ui.label(RichText::new(text).size(SMALL).color(p.weak));
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                for (label, primary) in buttons {
                    if big_button(ui, p, label, primary, true).clicked() {
                        clicked = Some(primary);
                    }
                }
            });
        });
        if self.asks() && modal.should_close() {
            clicked = clicked.or(Some(true));
        }
        match clicked? {
            true => self.stay(ctx),
            false if matches!(self.step, Step::Asking(_)) => self.stop(ctx),
            false => return Some(Outcome::Close { what: self.what, now: self.step == Step::Stopping }),
        }
        None
    }
}

fn name(task: &str, project: &str, title: Option<String>) -> String {
    match title {
        Some(t) => format!("{t} ({task})"),
        None if project.is_empty() => task.into(),
        None => format!("{task} ({project})"),
    }
}

const LOOKING: &str = "Checking which workers run\u{2026}";
const STOPPING: &str = "Stopping the workers\u{2026}";
const STOPPING_TEXT: &str = "This takes less than a minute. If you do not wait, a worker may go on running without MUTHUR.";
const REMAINING: &str = "Not every worker stopped";
const REMAINING_TEXT: &str = "They may go on running without MUTHUR and use tokens. MUTHUR shows them again when it starts.";

/// Title and text of the question. `session`: MUTHUR finished a shutdown, so its own turn is no reason to ask.
fn question(working: bool, workers: &Result<Vec<Running>, String>, session: bool) -> (String, String) {
    let kept = "They keep their files and their conversation, and MUTHUR can go on with them after the next start.";
    let busy = match workers {
        Err(e) => return ("MUTHUR cannot tell which workers run".into(), format!("{e}. It tries to stop them all. {kept}")),
        Ok(l) => l.iter().filter(|w| w.busy).count(),
    };
    let title = match (working && !session, busy) {
        (true, 0) => "MUTHUR is working".into(),
        (true, n) => format!("MUTHUR and {} are working", count(n)),
        (false, n) => format!("{} {} working", count(n), if n == 1 { "is" } else { "are" }),
    };
    let mut text = vec![];
    if working && !session {
        text.push("Closing the window now stops MUTHUR in the middle of a turn. What it was doing stays unfinished.");
    }
    if workers.as_ref().is_ok_and(|l| !l.is_empty()) {
        text.push(if session { "The shutdown stops all workers." } else { "Closing stops all workers." });
        text.push(kept);
    }
    (title, text.join(" "))
}

fn count(n: usize) -> String {
    if n == 1 {
        "1 worker".into()
    } else {
        format!("{n} workers")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{vec2, Event, Pos2, RawInput, Rect};

    fn worker(task: &str, busy: bool) -> Running {
        Running { project: "demo".into(), task: task.into(), busy }
    }

    /// A closing whose core answered with `answers`, one per step.
    fn closing(what: What, working: bool, answer: Answer) -> Closing {
        let (tx, rx) = channel();
        tx.send(answer).unwrap();
        Closing { what, working, step: Step::Looking, rx }
    }

    /// Every text on the screen, with its place.
    fn texts(shape: &egui::Shape, out: &mut Vec<(String, Rect)>) {
        match shape {
            egui::Shape::Text(t) => out.push((t.galley.text().into(), Rect::from_min_size(t.pos, t.galley.size()))),
            egui::Shape::Vec(v) => v.iter().for_each(|s| texts(s, out)),
            _ => {}
        }
    }

    /// Draw it, click the button `click`, and say what was seen and what came of the click.
    fn shown(c: &mut Closing, click: &str) -> (Vec<String>, Option<Outcome>) {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let p = Pal::get(true);
        let mut seen = vec![];
        let mut outcome = None;
        let mut frame = |events: Vec<Event>, seen: &mut Vec<(String, Rect)>| {
            let input = RawInput { events, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0))), ..Default::default() };
            let mut out = ctx.clone().run_ui(input, |ui| outcome = c.ui(ui.ctx(), &p, |_, id| (id == "d-1").then(|| "Tidy up".into())).or(outcome));
            out.textures_delta.clear();
            seen.clear();
            out.shapes.iter().for_each(|s| texts(&s.shape, seen));
        };
        (0..3).for_each(|_| frame(vec![], &mut seen));
        let all: Vec<String> = seen.iter().map(|(t, _)| t.clone()).collect();
        if let Some(at) = seen.iter().find(|(t, _)| t == click).map(|(_, r)| r.center()) {
            let press = |pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            frame(vec![Event::PointerMoved(at), press(true)], &mut seen);
            frame(vec![press(false)], &mut seen);
        }
        (all, outcome)
    }

    #[test]
    fn busy_workers_are_named_before_anything_stops() {
        let ctx = egui::Context::default();
        let running = || Answer::Looked(Ok(vec![worker("d-1", true), worker("d-2", false)]));
        let mut c = closing(What::Window, false, running());
        assert_eq!((c.poll(&ctx), c.asks()), (None, true));
        let (seen, over) = shown(&mut c, "Keep open");
        assert!(seen.iter().any(|t| t == "1 worker is working") && seen.iter().any(|t| t == "Tidy up (d-1)"), "{seen:?}");
        assert!(!seen.iter().any(|t| t.contains("d-2")), "an idle one needs no warning");
        assert_eq!((over, &c.step), (None, &Step::Staying), "the core is told first");

        let mut c = closing(What::Window, false, running());
        c.poll(&ctx);
        shown(&mut c, "Close anyway");
        assert_eq!(c.step, Step::Stopping);
    }

    #[test]
    fn nobody_is_asked_about_idle_workers() {
        let ctx = egui::Context::default();
        let mut c = closing(What::Session, false, Answer::Looked(Ok(vec![worker("d-2", false)])));
        assert_eq!((c.poll(&ctx), &c.step), (None, &Step::Stopping));
        // MUTHUR's own turn is a reason to ask when the user closes the window
        let mut c = closing(What::Window, true, Answer::Looked(Ok(vec![])));
        c.poll(&ctx);
        assert!(shown(&mut c, "").0.iter().any(|t| t == "MUTHUR is working"));
        // which ones run is not known: that is no "none"
        let mut c = closing(What::Window, false, Answer::Looked(Err("broken".into())));
        c.poll(&ctx);
        assert!(shown(&mut c, "").0.iter().any(|t| t.contains("broken")));
    }

    #[test]
    fn a_worker_that_did_not_end_is_named() {
        let ctx = egui::Context::default();
        let mut c = closing(What::Window, false, Answer::Stopped(Ok(Stopped::default())));
        assert_eq!(c.poll(&ctx), Some(Outcome::Close { what: What::Window, now: false }));
        let left = || Answer::Stopped(Ok(Stopped { stopped: vec![], left: vec![Left { project: "demo".into(), task: "d-3".into(), why: "it hangs. Check `x status`".into() }] }));
        let mut c = closing(What::Window, false, left());
        assert_eq!((c.poll(&ctx), c.asks()), (None, true));
        let (seen, over) = shown(&mut c, "Close anyway");
        assert!(seen.iter().any(|t| t == "d-3 (demo): it hangs. Check x status"), "{seen:?}");
        assert_eq!(over, Some(Outcome::Close { what: What::Window, now: false }));
        // the core failed altogether: that is said too
        let mut c = closing(What::Session, false, Answer::Stopped(Err("no list".into())));
        c.poll(&ctx);
        assert!(shown(&mut c, "").0.iter().any(|t| t.contains("no list")));
    }

    #[test]
    fn a_window_closed_during_a_shutdown_closes_too() {
        let ctx = egui::Context::default();
        let mut c = closing(What::Session, false, Answer::Stopped(Ok(Stopped::default())));
        c.window_too();
        assert_eq!(c.poll(&ctx), Some(Outcome::Close { what: What::Window, now: false }));
    }
}
