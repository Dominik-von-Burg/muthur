//! The embedded terminal: egui_xterm over a pseudo terminal (portable-pty; a ConPTY on Windows). We spawn the child ourselves (and hand the pieces to
//! `PtyBackend::from_parts`) because the crate's own spawn hides the child's process id, which we need to kill the whole
//! process tree when the session is stopped or the window closes.
use eframe::egui;
use egui_xterm::pty::{PtyBackend, PtyMaster, RepaintCallback};
use egui_xterm::{TerminalConfig, TerminalRuntime, TerminalSize};
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use std::path::PathBuf;

/// Environment of the launching Claude Code session that would make the child think it is nested.
const DROP_ENV: &[&str] = &["CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT"];

/// The terminal's colours for the app theme: the app's own background and text colour (so the two halves read as one
/// window), with egui_xterm's dark or high-contrast light ANSI palette.
pub fn scheme_for(dark: bool) -> egui_xterm::ColorScheme {
    let (bg, fg) = term_colors(dark);
    let rgb = |c: egui::Color32| [c.r(), c.g(), c.b()];
    let mut s = if dark { egui_xterm::ColorScheme::dark() } else { egui_xterm::ColorScheme::light() };
    s.background = rgb(bg);
    s.foreground = rgb(fg);
    s.cursor = rgb(fg);
    s.cursor_text = rgb(bg);
    s
}

/// The terminal's (background, text): the colours it has always had. The redesign changes only the layout around the
/// CLI, never the CLI itself, so these do not follow the app palette.
pub fn term_colors(dark: bool) -> (egui::Color32, egui::Color32) {
    let c = egui::Color32::from_rgb;
    if dark {
        (c(0x0F, 0x11, 0x15), c(0xE6, 0xE8, 0xEB))
    } else {
        (c(0xF7, 0xF8, 0xFA), c(0x1F, 0x23, 0x28))
    }
}

pub struct Term {
    pub rt: TerminalRuntime<PtyBackend>,
    pub cfg: TerminalConfig,
    pub exit_code: Option<u32>,
    pub pid: Option<u32>,
    killed: bool,
}

impl Term {
    /// Start `program args...` in a pseudo terminal. `repaint` runs on the reader thread when output arrives or the child exits.
    pub fn spawn(program: &str, args: &[String], cwd: Option<PathBuf>, env: Vec<(String, String)>, (cols, rows): (u16, u16), repaint: Option<RepaintCallback>) -> Result<Self, String> {
        if let Some(c) = &cwd {
            if !c.is_dir() {
                return Err(format!("working directory does not exist: {}", c.display()));
            }
        }
        let mut cmd = CommandBuilder::new(program);
        cmd.args(args);
        for k in DROP_ENV {
            cmd.env_remove(k);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        for (k, v) in env {
            cmd.env(k, v);
        }
        if let Some(c) = cwd {
            cmd.cwd(c);
        }
        let pair = native_pty_system().openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }).map_err(|e| format!("cannot open a terminal: {e}"))?;
        let reader = pair.master.try_clone_reader().map_err(|e| format!("pty reader: {e}"))?;
        let writer = pair.master.take_writer().map_err(|e| format!("pty writer: {e}"))?;
        let child = pair.slave.spawn_command(cmd).map_err(|e| format!("cannot start {program}: {e}"))?;
        let pid = child.process_id();
        drop(pair.slave); // so the terminal is torn down when the child ends
        let master: Box<dyn PtyMaster> = Box::new(pair.master);
        let pty = PtyBackend::from_parts(reader, writer, child, master, TerminalSize::new(cols, rows), repaint).map_err(|e| e.to_string())?;
        let mut cfg = TerminalConfig { font_size: 14.0, ..TerminalConfig::default() };
        cfg.theme.scheme = scheme_for(true);
        Ok(Term { rt: TerminalRuntime::with_config(pty, cfg.clone()), cfg, exit_code: None, pid, killed: false })
    }

    /// Draw into `ui` (fills the space; the PTY is resized by the widget, debounced).
    pub fn show(&mut self, ui: &mut egui::Ui) -> egui_xterm::TerminalResponse {
        let r = under_windows(ui, |ui| self.rt.show_with_config(ui, &mut self.cfg));
        self.poll_exit();
        r
    }

    pub fn poll_exit(&mut self) {
        if self.exit_code.is_none() {
            self.exit_code = self.rt.input_mut().try_wait().ok().flatten();
        }
    }

    pub fn alive(&self) -> bool {
        self.exit_code.is_none() && !self.killed
    }

    /// Raw bytes to the child's stdin.
    pub fn write(&mut self, bytes: &[u8]) {
        use egui_xterm::TerminalInput;
        let _ = self.rt.input_mut().write_bytes(bytes);
    }

    pub fn visible_lines(&self) -> Vec<String> {
        self.rt.terminal().visible_lines()
    }

    /// Cursor (col, row) in the visible grid.
    pub fn cursor(&self) -> (u16, u16) {
        self.rt.terminal().cursor_pos()
    }

    /// Lines the view is scrolled up from the live bottom (0 = at the bottom).
    pub fn scrolled_up(&self) -> usize {
        self.rt.terminal().display_offset()
    }

    pub fn has_selection(&self) -> bool {
        self.rt.terminal().has_non_empty_selection()
    }

    /// Kill the child and everything it started (claude spawns helpers). Safe to call twice.
    pub fn kill(&mut self) {
        if self.killed {
            return;
        }
        self.killed = true;
        self.poll_exit();
        if self.exit_code.is_none() {
            if let Some(pid) = self.pid {
                mu_core::process::kill_tree(pid);
            }
        }
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Is `pos` over a window or popup that lies on top of `ui`'s layer?
pub fn covered(ui: &egui::Ui, pos: egui::Pos2) -> bool {
    ui.ctx().layer_id_at(pos).is_some_and(|l| l != ui.layer_id())
}

/// Does the terminal in `rect` take the keyboard now? It does while the pointer is over it and nothing lies on top.
pub fn takes_keyboard(ui: &egui::Ui, rect: egui::Rect) -> bool {
    ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| rect.contains(p) && !covered(ui, p))
}

/// egui_xterm reads the raw pointer events and only asks whether they are inside its rectangle, not what lies on top
/// (#106). Hide those that belong to a window over the terminal while it draws; the windows, drawn later in the frame,
/// get every event. A drag that started in the terminal carries on over a window, and a press on a window takes the
/// keyboard from the terminal, so that Ctrl+C on text selected there does not interrupt the child.
fn under_windows(ui: &mut egui::Ui, show: impl FnOnce(&mut egui::Ui) -> egui_xterm::TerminalResponse) -> egui_xterm::TerminalResponse {
    use egui::Event;
    let (all, hover, origin) = ui.input(|i| (i.events.clone(), i.pointer.hover_pos(), i.pointer.press_origin()));
    let drag_from_here = origin.is_some_and(|p| !covered(ui, p));
    let kept: Vec<Event> = all
        .iter()
        .filter(|e| match e {
            Event::PointerButton { pos, pressed: true, .. } => !covered(ui, *pos),
            Event::PointerMoved(pos) => drag_from_here || !covered(ui, *pos),
            Event::MouseWheel { .. } => !hover.is_some_and(|p| covered(ui, p)),
            _ => true,
        })
        .cloned()
        .collect();
    if kept.len() == all.len() {
        return show(ui);
    }
    let pressed_a_window = all.iter().any(|e| matches!(e, Event::PointerButton { pos, pressed: true, .. } if covered(ui, *pos)));
    ui.input_mut(|i| i.events = kept);
    let r = show(ui);
    ui.input_mut(|i| i.events = all);
    if pressed_a_window {
        ui.memory_mut(|m| m.surrender_focus(r.response.id));
    }
    r
}

/// Does this input event change what is typed at Claude's prompt? (Mouse and wheel events never do; Enter alone only
/// submits; Ctrl+C with a selection only copies.)
pub fn is_draft_event(e: &egui::Event, has_selection: bool) -> bool {
    use eframe::egui::{Event, ImeEvent, Key};
    match e {
        Event::Key { pressed: true, key, modifiers, .. } => {
            let copy = (modifiers.ctrl || modifiers.command) && !modifiers.alt && !modifiers.shift && *key == Key::C && has_selection;
            let lone_enter = *key == Key::Enter && !modifiers.ctrl && !modifiers.alt && !modifiers.shift && !modifiers.command;
            !(copy || lone_enter)
        }
        Event::Text(t) | Event::Paste(t) => !t.is_empty(),
        Event::Ime(ImeEvent::Commit(t)) => !t.is_empty(),
        Event::Cut => true,
        Event::Copy => !has_selection,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Event, Key, Modifiers};

    fn key(k: Key, m: Modifiers) -> Event {
        Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: m }
    }

    #[test]
    fn draft_events() {
        assert!(!is_draft_event(&key(Key::Enter, Modifiers::NONE), false), "a lone Enter only submits");
        assert!(is_draft_event(&key(Key::Enter, Modifiers::SHIFT), false), "Shift+Enter adds a line");
        assert!(is_draft_event(&key(Key::A, Modifiers::NONE), false));
        assert!(is_draft_event(&key(Key::ArrowUp, Modifiers::NONE), false), "history recall fills the prompt");
        assert!(is_draft_event(&Event::Text("x".into()), false));
        assert!(is_draft_event(&Event::Paste("x".into()), true));
        assert!(!is_draft_event(&Event::Text(String::new()), false));
        assert!(!is_draft_event(&key(Key::C, Modifiers::CTRL), true), "copy of a selection");
        assert!(is_draft_event(&key(Key::C, Modifiers::CTRL), false), "^C interrupts or clears the prompt");
        assert!(!is_draft_event(&Event::Copy, true));
        assert!(is_draft_event(&Event::Copy, false));
        assert!(!is_draft_event(&Event::Key { key: Key::A, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE }, false));
        assert!(!is_draft_event(&Event::PointerMoved(eframe::egui::pos2(0.0, 0.0)), false));
    }
}

/// Headless checks against a real ConPTY child. They spawn processes, so they only run on request:
/// `cargo test -p mu-app -- --ignored --test-threads=1`
#[cfg(all(test, windows))]
mod pty_tests {
    use super::*;
    use eframe::egui::{self, Event, Key, Modifiers, PointerButton, RawInput};
    use std::time::{Duration, Instant};

    const SCRIPT: &str = "[Console]::Out.Write([string][char]27+'[?2004h'); [Console]::Out.WriteLine('READY'); while($true){ $k=[Console]::ReadKey($true); [Console]::Out.WriteLine('KEY:'+[int]$k.KeyChar+':'+$k.Key+':'+$k.Modifiers) }";

    struct Harness {
        ctx: egui::Context,
        t: Term,
        t0: Instant,
        size: egui::Vec2,
    }

    impl Harness {
        fn new(prog: &str, args: &[&str]) -> Self {
            let t = Term::spawn(prog, &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(), None, vec![], (100, 30), None).expect("spawn");
            Harness { ctx: egui::Context::default(), t, t0: Instant::now(), size: egui::vec2(900.0, 500.0) }
        }

        fn frame(&mut self, events: Vec<Event>) {
            let raw =
                RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), self.size)), time: Some(self.t0.elapsed().as_secs_f64()), events, focused: true, ..Default::default() };
            let t = &mut self.t;
            let out = self.ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().frame(egui::Frame::new()).show(ui, |ui| {
                    t.show(ui);
                });
            });
            out.drop_without_applying_deltas();
        }

        fn pump(&mut self, ms: u64) {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                self.frame(vec![]);
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        fn until(&mut self, ms: u64, f: impl Fn(&Term) -> bool) -> bool {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                self.pump(100);
                if f(&self.t) {
                    return true;
                }
            }
            false
        }

        fn click(&mut self) {
            let pos = egui::pos2(100.0, 100.0);
            self.frame(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.frame(vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }]);
            }
            self.pump(200);
        }

        fn key(&mut self, key: Key, modifiers: Modifiers) {
            for pressed in [true, false] {
                self.frame(vec![Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers }]);
            }
            self.pump(400);
        }

        fn text(&self) -> String {
            self.t.visible_lines().join("\n")
        }
    }

    fn has(h: &Harness, s: &str) -> bool {
        h.text().contains(s)
    }

    fn keyd() -> Harness {
        let mut h = Harness::new("powershell.exe", &["-NoProfile", "-NoLogo", "-Command", SCRIPT]);
        assert!(h.until(20000, |t| t.visible_lines().iter().any(|l| l.contains("READY"))), "child did not start:\n{}", h.text());
        h.click();
        h
    }

    #[test]
    #[ignore = "spawns a ConPTY child"]
    fn keys_reach_the_child() {
        let mut h = keyd();
        h.key(Key::Escape, Modifiers::NONE);
        assert!(has(&h, "KEY:27:Escape"), "Escape:\n{}", h.text());
        h.key(Key::V, Modifiers::ALT);
        // Alt+V arrives as ESC followed by v (or as v with the Alt modifier)
        let t = h.text();
        assert!(t.contains("KEY:118:V:Alt") || (t.matches("KEY:27:Escape").count() >= 2 && t.contains("KEY:118:V")), "Alt+V:\n{t}");
        // (Ctrl+C is checked on the wire, see wire_tests: a console child swallows ^C as a signal)
    }

    #[test]
    #[ignore = "spawns a ConPTY child"]
    fn paste_reaches_the_child() {
        let mut h = keyd();
        h.frame(vec![Event::Paste("hi".into())]);
        h.pump(600);
        let t = h.text();
        assert!(t.contains("KEY:104:H") && t.contains("KEY:105:I"), "pasted text:\n{t}");
        println!("ConPTY passes DEC 2004 (bracketed paste) through to the terminal: {}", h.t.rt.terminal().active_modes().bracketed_paste);
    }

    #[test]
    #[ignore = "spawns a ConPTY child"]
    fn scrollback_and_selection_copy() {
        let mut h = Harness::new("cmd.exe", &["/c", "for /L %i in (1,1,200) do @echo line-%i"]);
        assert!(h.until(20000, |t| t.exit_code.is_some()), "no exit");
        h.pump(500);
        assert!(has(&h, "line-200"));
        assert!(!has(&h, "line-1\n"), "early lines are scrolled off");
        h.t.rt.terminal_mut().scroll_display(50);
        h.pump(200);
        assert!(h.t.scrolled_up() > 0, "wheel scroll moves the view into the scrollback");
        assert!(!has(&h, "line-200"));
        h.t.rt.terminal_mut().scroll_to_bottom();
        // drag-select a row, then Ctrl+C copies instead of sending ^C
        h.click();
        let (a, b) = (egui::pos2(10.0, 30.0), egui::pos2(200.0, 30.0));
        h.frame(vec![Event::PointerMoved(a)]);
        h.frame(vec![Event::PointerButton { pos: a, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
        h.frame(vec![Event::PointerMoved(b)]);
        h.frame(vec![Event::PointerButton { pos: b, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
        h.pump(200);
        assert!(h.t.has_selection(), "dragging selects text");
    }

    #[test]
    #[ignore = "spawns a ConPTY child"]
    fn resize_and_exit() {
        let mut h = Harness::new("cmd.exe", &[]);
        assert!(h.until(10000, |t| t.visible_lines().iter().any(|l| l.contains('>'))));
        let before = h.t.rt.terminal().size();
        h.size = egui::vec2(600.0, 300.0);
        h.pump(1500);
        assert_ne!(before, h.t.rt.terminal().size(), "viewport change resizes the grid");
        h.t.write(b"exit\r\n");
        assert!(h.until(10000, |t| t.exit_code.is_some()), "exit detected");
    }

    #[test]
    #[ignore = "spawns a ConPTY child"]
    fn kill_takes_the_whole_tree() {
        // cmd starts a ping child; killing the tree must end both
        let mut h = Harness::new("cmd.exe", &["/c", "ping -n 60 127.0.0.1 >nul"]);
        h.pump(1500);
        let pid = h.t.pid.expect("pid");
        let alive = |name: &str| String::from_utf8_lossy(&std::process::Command::new("tasklist").args(["/FI", &format!("IMAGENAME eq {name}"), "/NH"]).output().unwrap().stdout).contains(name);
        let ping_before = alive("PING.EXE");
        h.t.kill();
        std::thread::sleep(Duration::from_millis(1500));
        assert!(ping_before, "the child's child was running");
        let out = std::process::Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"]).output().unwrap();
        assert!(!String::from_utf8_lossy(&out.stdout).contains(&pid.to_string()), "cmd.exe gone");
    }
}

/// The wire bytes for the keys that matter to Claude Code, checked without a child: a recording input.
#[cfg(test)]
mod wire_tests {
    use eframe::egui::{self, Event, Key, Modifiers, RawInput};
    use egui_xterm::{TerminalInput, TerminalIoError, TerminalRuntime};
    use std::sync::{Arc, Mutex};

    struct Rec {
        feed: Vec<u8>,
        sent: Arc<Mutex<Vec<u8>>>,
    }

    impl TerminalInput for Rec {
        fn poll_read(&mut self, buf: &mut [u8]) -> Result<usize, TerminalIoError> {
            let n = self.feed.len().min(buf.len());
            buf[..n].copy_from_slice(&self.feed[..n]);
            self.feed.drain(..n);
            Ok(n)
        }

        fn write_bytes(&mut self, b: &[u8]) -> Result<(), TerminalIoError> {
            self.sent.lock().unwrap().extend_from_slice(b);
            Ok(())
        }
    }

    fn run(feed: &str, frames: Vec<Vec<Event>>) -> Vec<u8> {
        let sent = Arc::new(Mutex::new(vec![]));
        let mut rt = TerminalRuntime::new(Rec { feed: feed.as_bytes().to_vec(), sent: sent.clone() });
        let ctx = egui::Context::default();
        let mut pos = egui::pos2(100.0, 100.0);
        let mut all: Vec<Vec<Event>> = vec![
            vec![Event::PointerMoved(pos)],
            vec![Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }],
            vec![Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }],
            vec![],
        ];
        all.extend(frames);
        for (i, events) in all.into_iter().enumerate() {
            let raw =
                RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 400.0))), time: Some(i as f64 * 0.05), events, focused: true, ..Default::default() };
            ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().frame(egui::Frame::new()).show(ui, |ui| {
                    rt.show(ui);
                });
            })
            .drop_without_applying_deltas();
            pos = egui::pos2(100.0, 100.0);
        }
        let _ = pos;
        let v = sent.lock().unwrap().clone();
        v
    }

    fn key(k: Key, m: Modifiers) -> Vec<Event> {
        vec![Event::Key { key: k, physical_key: Some(k), pressed: true, repeat: false, modifiers: m }]
    }

    fn has(hay: &[u8], needle: &[u8]) -> bool {
        hay.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn ctrl_v_text_is_a_bracketed_paste() {
        let sent = run("\x1b[?2004h", vec![vec![Event::Paste("hello".into())]]);
        assert!(has(&sent, b"\x1b[200~hello\x1b[201~"), "{:?}", String::from_utf8_lossy(&sent));
        let plain = run("", vec![vec![Event::Paste("hello".into())]]);
        assert!(has(&plain, b"hello") && !has(&plain, b"\x1b[200~"), "without DEC 2004 the text goes plain");
    }

    #[test]
    fn alt_v_and_escape_are_forwarded() {
        assert!(has(&run("", vec![key(Key::V, Modifiers::ALT)]), b"\x1bv"), "Alt+V is ESC v");
        assert!(has(&run("", vec![key(Key::Escape, Modifiers::NONE)]), b"\x1b"));
    }

    /// A terminal with 100 lines of output and, when `window`, a window over its left part.
    struct Covered {
        rt: TerminalRuntime<Rec>,
        ctx: egui::Context,
        sent: Arc<Mutex<Vec<u8>>>,
        frames: u32,
        window: bool,
    }

    const IN_WINDOW: egui::Pos2 = egui::pos2(100.0, 100.0);
    const BESIDE_WINDOW: egui::Pos2 = egui::pos2(600.0, 100.0);

    impl Covered {
        fn new(window: bool, modes: &str) -> Self {
            let sent = Arc::new(Mutex::new(vec![]));
            let lines: String = (0..100).map(|i| format!("line {i} of the output, long enough to select\r\n")).collect();
            let rt = TerminalRuntime::new(Rec { feed: format!("{modes}{lines}").into_bytes(), sent: sent.clone() });
            let mut c = Covered { rt, ctx: egui::Context::default(), sent, frames: 0, window };
            for _ in 0..3 {
                c.frame(vec![]);
            }
            c
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.frames += 1;
            let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 400.0));
            let raw = RawInput { screen_rect: Some(screen), time: Some(f64::from(self.frames) * 0.05), events, focused: true, ..Default::default() };
            let (rt, window) = (&mut self.rt, self.window);
            self.ctx
                .run_ui(raw, |ui| {
                    egui::CentralPanel::default().frame(egui::Frame::new()).show(ui, |ui| {
                        super::under_windows(ui, |ui| rt.show(ui));
                    });
                    crate::chrome::resize_edges(ui.ctx()); // always there in the app, on top of everything
                    if window {
                        egui::Area::new(egui::Id::unique("window")).order(egui::Order::Foreground).fixed_pos(egui::pos2(20.0, 20.0)).show(ui.ctx(), |ui| {
                            ui.allocate_exact_size(egui::vec2(400.0, 300.0), egui::Sense::click_and_drag());
                        });
                    }
                })
                .drop_without_applying_deltas();
        }

        fn button(&mut self, pos: egui::Pos2, button: egui::PointerButton, pressed: bool) {
            self.frame(vec![Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE }]);
        }

        fn drag(&mut self, from: egui::Pos2, to: egui::Pos2) {
            self.frame(vec![Event::PointerMoved(from)]);
            self.button(from, egui::PointerButton::Primary, true);
            self.frame(vec![Event::PointerMoved(to)]);
            self.button(to, egui::PointerButton::Primary, false);
        }

        fn wheel(&mut self, pos: egui::Pos2) {
            self.frame(vec![Event::PointerMoved(pos)]);
            let wheel =
                Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: egui::vec2(0.0, 3.0), modifiers: Modifiers::NONE, phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel };
            self.frame(vec![wheel]);
            self.frame(vec![]);
        }

        fn selected(&self) -> bool {
            self.rt.terminal().has_non_empty_selection()
        }

        fn scrolled(&self) -> usize {
            self.rt.terminal().display_offset()
        }
    }

    #[test]
    fn a_window_over_the_terminal_keeps_the_mouse() {
        let mut c = Covered::new(true, "");
        for to in [egui::pos2(300.0, 130.0), egui::pos2(700.0, 200.0)] {
            c.drag(IN_WINDOW, to);
            assert!(!c.selected(), "a drag from the window to {to:?} selects nothing behind it");
        }
        for _ in 0..2 {
            c.button(IN_WINDOW, egui::PointerButton::Primary, true);
            c.button(IN_WINDOW, egui::PointerButton::Primary, false);
        }
        assert!(!c.selected(), "double-click");
        c.wheel(IN_WINDOW);
        assert_eq!(c.scrolled(), 0, "wheel over the window");

        // beside the window the terminal is itself again, and its own drag carries on over the window
        c.drag(BESIDE_WINDOW, IN_WINDOW);
        assert!(c.selected(), "drag from beside the window");
        c.wheel(BESIDE_WINDOW);
        assert!(c.scrolled() > 0, "wheel beside the window");
    }

    #[test]
    fn a_window_over_the_terminal_hides_the_mouse_from_the_child() {
        // with mouse reporting on, as Claude Code may turn it, presses and the wheel would be typed to the child
        let mut c = Covered::new(true, "\x1b[?1003h\x1b[?1006h");
        c.sent.lock().unwrap().clear();
        for button in [egui::PointerButton::Primary, egui::PointerButton::Secondary] {
            c.frame(vec![Event::PointerMoved(IN_WINDOW)]);
            c.button(IN_WINDOW, button, true);
            c.button(IN_WINDOW, button, false);
        }
        c.wheel(IN_WINDOW);
        let sent = c.sent.lock().unwrap().clone();
        assert!(!has(&sent, b"\x1b[<"), "{:?}", String::from_utf8_lossy(&sent));
        c.wheel(BESIDE_WINDOW);
        assert!(has(&c.sent.lock().unwrap(), b"\x1b[<"), "beside the window the child gets the mouse");
    }

    #[test]
    fn without_a_window_the_terminal_selects() {
        let mut c = Covered::new(false, "");
        c.drag(IN_WINDOW, egui::pos2(300.0, 130.0));
        assert!(c.selected());
    }

    #[test]
    fn copying_from_a_window_sends_no_interrupt() {
        let mut c = Covered::new(true, "");
        // the terminal had the keyboard before the user turned to the window
        c.drag(BESIDE_WINDOW, BESIDE_WINDOW);
        c.drag(IN_WINDOW, egui::pos2(300.0, 130.0));
        c.sent.lock().unwrap().clear();
        let mut ctrl = Modifiers::CTRL;
        ctrl.command = true;
        c.frame(vec![Event::Key { key: Key::C, physical_key: Some(Key::C), pressed: true, repeat: false, modifiers: ctrl }, Event::Copy]);
        assert!(!has(&c.sent.lock().unwrap(), b"\x03"), "Ctrl+C on the window's selection must not reach the child");
    }

    #[test]
    fn ctrl_c_without_selection_is_etx() {
        let mut m = Modifiers::CTRL;
        m.command = true;
        assert!(has(&run("", vec![key(Key::C, m), vec![Event::Copy]]), b"\x03"), "^C reaches the child");
    }
}
