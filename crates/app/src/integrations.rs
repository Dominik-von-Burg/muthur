//! The titlebar's Integrations: every provider MUTHUR has, one row each, and one dialog that sets any of them up. Both are drawn
//! from what the core says about a provider (`provider::View`), so nothing here knows one of them: a new provider, a new
//! setting or a new category shows by itself.
//!
//! What shows is the core's last answer. It is asked again after each change here and whenever the core's view is a new one,
//! which is also how a change made with the command line arrives.
use crate::columns::{padded, POPUP_PAD};
use crate::sync::{clean, Msg};
use crate::theme::{big_button, card_frame, danger_text, item_row, muted, primary_button, secondary_button, semi, text_button, text_w, Pal, BODY, META, ROW_TITLE, SMALL};
use crate::{client, icons, App};
use eframe::egui::{self, Id, Label, RichText, TextEdit, Ui};
use mu_core::agents::Change;
use mu_core::channel::Connection;
use mu_core::credentials::Secret;
use mu_core::provider::{Category, Setting, View};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const DIALOG_W: f32 = 480.0;

/// None: all projects.
type Project = Option<String>;
type Key = (Project, String);

/// What the core said last.
pub struct State {
    all: Vec<View>,
    /// The providers as they are for the project the dialog shows.
    of_project: Option<(String, Result<Vec<View>, String>)>,
}

/// What a change was about, to show what became of it in its place.
#[derive(Clone, Debug, PartialEq)]
pub enum About {
    Provider(String),
    /// Another agent program for all of MUTHUR.
    Agent(String),
    Setting(Key),
}

pub struct Answer {
    /// The number of the question.
    n: u64,
    done: Vec<(About, Result<Value, String>)>,
    state: Result<State, String>,
}

#[derive(Default)]
pub struct Panel {
    state: Option<State>,
    /// Why it could not be read.
    error: Option<String>,
    /// The number of the core's view it was last asked at.
    seen: u64,
    /// The numbers of the last question and of the newest one whose answer shows: an older answer may come later.
    asks: u64,
    shows: u64,
    /// A change is being carried out. Until then nothing else can be changed.
    saving: bool,
    /// The provider whose Disable was clicked and waits for a word: what depends on it.
    asked: Option<String>,
    /// A change of a row that was refused: (what, why).
    refused: Option<(About, String)>,
    /// The agent program that was chosen, and what the user must know before it is used.
    change: Option<(String, Change)>,
    pub dialog: Option<Dialog>,
}

/// The dialog of one provider. Nothing in it is saved before Save.
pub struct Dialog {
    provider: String,
    project: Project,
    /// Settings the user changed: the new value as typed, None to go back to what counts without one.
    edits: BTreeMap<Key, Option<String>>,
    errors: BTreeMap<Key, String>,
    /// Lists whose value was typed: the field keeps the text, also while it is the same as one of the list.
    typed: BTreeSet<Key>,
    /// Text fields the user typed in, to forget what they hold when the dialog closes.
    fields: Vec<Id>,
}

/// What a click asks for.
#[derive(Debug, PartialEq)]
enum Act {
    Switch(String, bool),
    /// Say what depends on this provider; None: no more.
    Ask(Option<String>),
    Configure(String),
    Project(Project),
    /// This agent program for all of MUTHUR; true: also after what was said about it.
    Use(String, bool),
    Save,
    Close,
}

impl Dialog {
    fn new(provider: String) -> Dialog {
        Dialog { provider, project: None, edits: BTreeMap::new(), errors: BTreeMap::new(), typed: BTreeSet::new(), fields: vec![] }
    }

    /// The requests that save the edits.
    fn changes(&self, all: &[View]) -> Vec<(About, client::Instruction)> {
        let settings = all.iter().find(|v| v.id == self.provider).map_or(&[][..], |v| &v.settings);
        let change = |((project, setting), value): (&Key, &Option<String>)| {
            let provider = self.provider.clone();
            let secret = settings.iter().any(|s| s.id == *setting && s.kind == "secret");
            let request = if secret {
                client::SetSecret { provider, setting: setting.clone(), value: value.clone().map(Secret::new) }
            } else {
                client::SetForProvider { provider, setting: setting.clone(), value: value.clone(), project: project.clone() }
            };
            (About::Setting((project.clone(), setting.clone())), request)
        };
        self.edits.iter().map(change).collect()
    }

    /// What became of one saved setting: one that was refused stays as it was typed, with the reason.
    fn saved(&mut self, key: Key, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.edits.remove(&key);
                self.errors.remove(&key);
            }
            Err(e) => {
                self.errors.insert(key, clean(&e));
            }
        }
    }

    /// Forget what was typed, a secret above all: a text field keeps its history.
    fn forget(self, ctx: &egui::Context) {
        self.fields.into_iter().for_each(|id| ctx.data_mut(|d| d.remove::<egui::text_edit::TextEditState>(id)));
    }
}

impl Panel {
    fn answered(&mut self, a: Answer, ctx: &egui::Context) {
        self.saving &= a.done.is_empty();
        if a.n > self.shows {
            self.shows = a.n;
            match a.state {
                Ok(s) => (self.state, self.error) = (Some(s), None),
                Err(e) => self.error = Some(clean(&e)),
            }
        }
        let mut saved = false;
        for (about, result) in a.done {
            match (about, &mut self.dialog) {
                (About::Setting(key), Some(d)) => {
                    d.saved(key, result.map(drop));
                    saved = d.edits.is_empty();
                }
                (About::Setting(_), None) => {}
                (About::Agent(id), _) => {
                    let result = result.and_then(|v| serde_json::from_value::<Change>(v).map_err(|e| format!("MUTHUR's answer cannot be read: {e}")));
                    match result {
                        Ok(c) => self.change = (!c.done).then_some((id, c)),
                        Err(e) => self.refused = Some((About::Agent(id), clean(&e))),
                    }
                }
                (about, _) => self.refused = result.err().map(|e| (about, clean(&e))),
            }
        }
        if saved {
            self.close_dialog(ctx);
        }
    }

    fn close_dialog(&mut self, ctx: &egui::Context) {
        if let Some(d) = self.dialog.take() {
            d.forget(ctx);
        }
    }
}

/// In the background: carry the changes out one after the other, then read everything again.
fn carry_out(n: u64, changes: Vec<(About, client::Instruction)>, shown: Project) -> Answer {
    let done = changes.into_iter().map(|(about, what)| (about, client::submit(what))).collect();
    let read = || {
        let all = client::read(client::Providers(None))?;
        let of_project = shown.map(|p| (p.clone(), client::read(client::Providers(Some(p))).map_err(|e: String| clean(&e))));
        Ok(State { all, of_project })
    };
    Answer { n, done, state: read() }
}

impl App {
    /// Ask the core, after `changes`.
    fn integrations_ask(&mut self, changes: Vec<(About, client::Instruction)>) {
        let panel = &mut self.integrations;
        panel.saving |= !changes.is_empty();
        panel.asks += 1;
        panel.seen = self.seen;
        let n = panel.asks;
        let shown = panel.dialog.as_ref().and_then(|d| d.project.clone());
        self.spawn(move || Msg::Integrations(Box::new(carry_out(n, changes, shown))));
    }

    fn project_ids(&self) -> Vec<String> {
        self.snap.iter().filter_map(|s| s.data["projects"].as_object()).flatten().map(|(id, _)| id.clone()).collect()
    }

    pub(crate) fn integrations_open(&mut self) {
        (self.integrations.asked, self.integrations.change, self.integrations.refused) = (None, None, None);
        self.integrations_ask(vec![]);
    }

    pub(crate) fn integrations_answered(&mut self, a: Answer) {
        let ctx = self.ctx.clone();
        self.integrations.answered(a, &ctx);
    }

    /// The popup's content.
    pub(crate) fn integrations_section(&mut self, ui: &mut Ui, p: &Pal) {
        if self.integrations.seen != self.seen && self.integrations.shows == self.integrations.asks {
            self.integrations_ask(vec![]);
        }
        let act = overview(ui, p, &self.integrations);
        self.integrations_act(act);
    }

    /// The open dialog, over everything else.
    pub(crate) fn integrations_dialog(&mut self, ctx: &egui::Context, p: &Pal) {
        let projects = self.project_ids();
        let panel = &mut self.integrations;
        let Some(d) = &mut panel.dialog else { return };
        let act = dialog(ctx, p, panel.state.as_ref(), d, &projects, !panel.saving);
        self.integrations_act(act);
    }

    fn integrations_act(&mut self, act: Option<Act>) {
        let Some(act) = act else { return };
        let panel = &mut self.integrations;
        let mut changes = vec![];
        match act {
            Act::Ask(id) => {
                (panel.asked, panel.change, panel.refused) = (id, None, None);
                return;
            }
            Act::Close => return panel.close_dialog(&self.ctx),
            Act::Configure(id) => {
                (panel.asked, panel.change, panel.refused) = (None, None, None);
                panel.dialog = Some(Dialog::new(id));
                return;
            }
            Act::Project(project) => {
                let Some(d) = &mut panel.dialog else { return };
                d.project = project;
            }
            Act::Save => {
                let Some((d, s)) = panel.dialog.as_ref().zip(panel.state.as_ref()) else { return };
                changes = d.changes(&s.all);
            }
            Act::Switch(id, on) => {
                (panel.asked, panel.refused) = (None, None);
                changes.push((About::Provider(id.clone()), client::SwitchProvider(id, on)));
            }
            Act::Use(id, confirmed) => {
                (panel.asked, panel.change, panel.refused) = (None, None, None);
                changes.push((About::Agent(id.clone()), client::UseAgentProvider { provider: id, confirmed }));
            }
        }
        self.integrations_ask(changes);
    }
}

fn count(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// The settings `v` cannot be used without and does not have. One that each project has for itself is not among them.
fn missing(v: &View) -> Vec<&str> {
    let lacks = |s: &&Setting| s.required && !s.project_only && if s.kind == "secret" { s.saved == Some(false) } else { s.value.is_null() };
    v.settings.iter().filter(lacks).map(|s| s.label.as_str()).collect()
}

/// The line below a provider's name, and whether it is a problem.
fn state_line(v: &View) -> (String, bool) {
    let missing = missing(v);
    let wrong = v.settings.iter().filter(|s| s.problem.is_some()).count();
    let runs = if v.sessions == 0 { String::new() } else { format!(" \u{b7} {}", count(v.sessions, "session")) };
    if v.category == Category::Agent.id() && !v.enabled {
        (format!("{}{runs}", if v.choosable { "Not in use" } else { "Cannot run MUTHUR yet" }), false)
    } else if !v.enabled {
        // where something needs it all the same, nothing new starts there
        let text = if v.needed_by.is_empty() { "Off" } else { "Off, but needed" };
        (format!("{text}{runs}"), !v.needed_by.is_empty())
    } else if wrong > 0 {
        (format!("{} cannot be used{runs}", count(wrong, "setting")), true)
    } else if !missing.is_empty() {
        (format!("Not set: {}{runs}", missing.join(", ")), true)
    } else {
        match &v.connection {
            None if v.category == Category::Agent.id() => (format!("In use for MUTHUR and all workers{runs}"), false),
            None => (format!("On{runs}"), false),
            Some(Connection::Connected) => ("On \u{b7} connected".into(), false),
            // just switched on: the channel hears of it a moment later
            Some(Connection::Connecting | Connection::Off) => ("On \u{b7} connecting\u{2026}".into(), false),
            Some(Connection::Unusable(why)) => (format!("Not connected: {}", clean(why)), true),
            Some(Connection::Trouble(why)) => (format!("Not connected: {}. MUTHUR tries again by itself.", clean(why)), true),
        }
    }
}

/// Every provider by category.
fn overview(ui: &mut Ui, p: &Pal, panel: &Panel) -> Option<Act> {
    let mut act = None;
    ui.spacing_mut().item_spacing.y = 0.0;
    if let Some(e) = &panel.error {
        padded(ui, |ui| ui.add(Label::new(RichText::new(e).size(SMALL).color(p.danger)).wrap()));
        ui.add_space(6.0);
    }
    let Some(s) = &panel.state else {
        if panel.error.is_none() {
            padded(ui, |ui| muted(ui, p, "Loading\u{2026}"));
        }
        return None;
    };
    for c in Category::ALL {
        let here: Vec<&View> = s.all.iter().filter(|v| v.category == c.id()).collect();
        if here.is_empty() {
            continue;
        }
        ui.add_space(6.0);
        padded(ui, |ui| ui.label(semi(c.title()).size(META).color(p.weak)));
        for (i, v) in here.into_iter().enumerate() {
            act = row(ui, p, v, i == 0, panel).or(act);
        }
    }
    act
}

fn row(ui: &mut Ui, p: &Pal, v: &View, first: bool, panel: &Panel) -> Option<Act> {
    let mut act = None;
    let asked = panel.asked.as_ref() == Some(&v.id) && v.enabled && !v.needed_by.is_empty();
    // the buttons of all rows stand in the same two columns
    let pad = 2.0 * ui.spacing().button_padding.x;
    let widths = ["Configure", "Disable"].map(|t| text_w(ui, t, META, true) + pad);
    let button = |ui: &mut Ui, w: f32, text: &str| {
        ui.allocate_ui_with_layout(egui::vec2(w, crate::theme::BTN_H), egui::Layout::left_to_right(egui::Align::Center).with_main_align(egui::Align::Center), |ui| {
            text_button(ui, p, text, !panel.saving)
        })
        .inner
    };
    item_row(
        ui,
        p,
        first,
        (POPUP_PAD, POPUP_PAD - 8),
        widths.iter().sum::<f32>() + 8.0,
        |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let icon = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover()).0;
                let text = ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.add(Label::new(semi(&v.name).size(ROW_TITLE).color(if v.enabled { p.text } else { p.weak })).truncate());
                    let (text, bad) = state_line(v);
                    let state = ui.add(Label::new(RichText::new(text).size(META).color(if bad { p.warn } else { p.weak })).wrap());
                    let mut say = |text: String, color| ui.add(Label::new(RichText::new(text).size(META).color(color)).wrap());
                    if asked {
                        say("It stays on, because something needs it. Choose another provider there first:".into(), p.warn);
                        v.needed_by.iter().for_each(|n| drop(say(format!("\u{2022} {}", crate::preview::capital(n)), p.body)));
                    }
                    if let Some((_, why)) = panel.refused.as_ref().filter(|(about, _)| *about == About::Provider(v.id.clone()) || *about == About::Agent(v.id.clone())) {
                        say(why.clone(), p.danger);
                    }
                    if let Some((_, c)) = panel.change.as_ref().filter(|(id, _)| *id == v.id) {
                        consequences(c, &v.name).into_iter().for_each(|t| drop(say(t, p.warn)));
                    }
                    state.rect.bottom()
                });
                // in the middle of the name and the state together; what is said below them does not move it
                let middle = (text.response.rect.top() + text.inner) / 2.0;
                icons::paint(ui, egui::Rect::from_center_size(egui::pos2(icon.center().x, middle), icon.size()), &v.id, 18.0, p.weak);
            });
        },
        // right to left
        |ui| {
            if v.category == Category::Agent.id() {
                if panel.change.as_ref().is_some_and(|(id, _)| *id == v.id) {
                    if danger_text(ui, p, "Change").clicked() && !panel.saving {
                        act = Some(Act::Use(v.id.clone(), true));
                    }
                    if text_button(ui, p, "Keep", true).clicked() {
                        act = Some(Act::Ask(None));
                    }
                    return;
                }
                // the one in use has nothing to choose, but keeps the column
                if v.enabled || !v.choosable {
                    ui.add_space(widths[1] + ui.spacing().item_spacing.x);
                } else if button(ui, widths[1], "Use").on_hover_text("For MUTHUR and all workers, in every project").clicked() {
                    act = Some(Act::Use(v.id.clone(), false));
                }
            } else if !v.enabled {
                if button(ui, widths[1], "Enable").on_hover_text("Use it again, with the settings it had").clicked() {
                    act = Some(Act::Switch(v.id.clone(), true));
                }
            } else if button(ui, widths[1], "Disable").on_hover_text("Its settings are kept").clicked() {
                act = Some(if asked {
                    Act::Ask(None)
                } else if v.needed_by.is_empty() {
                    Act::Switch(v.id.clone(), false)
                } else {
                    Act::Ask(Some(v.id.clone()))
                });
            }
            if button(ui, widths[0], "Configure").clicked() {
                act = Some(Act::Configure(v.id.clone()));
            }
        },
    );
    act
}

/// What a change of the agent program means for the sessions there are.
fn consequences(c: &Change, name: &str) -> Vec<String> {
    let mut out = vec![];
    if c.restarts {
        out.push(format!("MUTHUR's conversation ends after its current turn, and a fresh one starts on {name}. Your tasks and questions stay."));
    }
    if !c.parked.is_empty() {
        out.push(format!(
            "Resting now: {}. Their conversations end too. Their tasks go on in new sessions, from the notes on the task; what was not committed stays in its folder.",
            c.parked.join(", ")
        ));
    }
    out
}

/// What counts where nothing is chosen, with its value when that is known.
fn without(project: &Project, value: Option<&str>) -> String {
    let word = if project.is_some() { "As for all projects" } else { "Default" };
    value.map_or(word.into(), |v| format!("{word}: {v}"))
}

/// Buttons beside each other, those that are on filled. Returns the one that was clicked; one that is on only with `toggles`.
fn buttons(ui: &mut Ui, p: &Pal, options: &[(String, bool)], enabled: bool, toggles: bool) -> Option<usize> {
    let mut picked = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
        for (i, (text, on)) in options.iter().enumerate() {
            let clicked = if *on { primary_button(ui, p, text, enabled) } else { secondary_button(ui, p, text, enabled) }.clicked();
            if clicked && (toggles || !on) {
                picked = Some(i);
            }
        }
    });
    picked
}

/// "All projects" and the projects: the one that was clicked.
fn projects_bar<'a>(ui: &mut Ui, p: &Pal, list: impl Iterator<Item = &'a Project>, shown: &Project) -> Option<Project> {
    let list: Vec<&Project> = list.collect();
    let options: Vec<(String, bool)> = list.iter().map(|w| ((*w).clone().unwrap_or("All projects".into()), *w == shown)).collect();
    buttons(ui, p, &options, true, false).map(|i| list[i].clone())
}

/// A value as it would be typed. None: there is none.
fn typed(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => Some(a.iter().map(|i| typed(i).unwrap_or_default()).collect::<Vec<_>>().join(", ")),
        v => Some(v.to_string()),
    }
}

/// The same for reading.
fn shown(v: &Value) -> Option<String> {
    match v {
        Value::Bool(on) => Some(if *on { "On" } else { "Off" }.into()),
        v => typed(v),
    }
}

fn items(text: &str) -> Vec<String> {
    text.split(',').map(str::trim).filter(|i| !i.is_empty()).map(String::from).collect()
}

fn dialog(ctx: &egui::Context, p: &Pal, state: Option<&State>, d: &mut Dialog, projects: &[String], ready: bool) -> Option<Act> {
    let mut act = None;
    let modal = egui::Modal::new(Id::unique("provider-dialog")).frame(card_frame(p).inner_margin(egui::Margin::same(22))).show(ctx, |ui| {
        ui.set_width(DIALOG_W);
        ui.spacing_mut().item_spacing.y = 0.0;
        let all = state.and_then(|s| s.all.iter().find(|v| v.id == d.provider));
        let view = match &d.project {
            None => Ok(all),
            Some(p) => match state.and_then(|s| s.of_project.as_ref()).filter(|(whose, _)| whose == p) {
                Some((_, Ok(l))) => Ok(l.iter().find(|v| v.id == d.provider)),
                Some((_, Err(e))) => Err(e.as_str()),
                None => Ok(None),
            },
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            icons::show(ui, p, Some(&d.provider), 18.0, "");
            ui.label(semi(all.map_or(d.provider.as_str(), |v| &v.name)).size(BODY).color(p.text));
        });
        if let Some(v) = all {
            about(ui, p, v);
        }
        // only where a project can have a value of its own
        if all.is_some_and(|v| v.settings.iter().any(|s| s.per_project)) && !projects.is_empty() {
            ui.add_space(14.0);
            let list: Vec<Project> = std::iter::once(None).chain(projects.iter().cloned().map(Some)).collect();
            act = projects_bar(ui, p, list.iter(), &d.project).map(Act::Project);
        }
        ui.add_space(16.0);
        // what the title, the projects and the buttons leave of the window
        let height = (ctx.content_rect().height() - 330.0).max(160.0);
        egui::ScrollArea::vertical().id_salt(("provider", &d.provider, &d.project)).max_height(height).min_scrolled_height(height).auto_shrink([false, true]).show(ui, |ui| match view {
            Err(e) => drop(ui.add(Label::new(RichText::new(e).size(SMALL).color(p.danger)).wrap())),
            Ok(None) => muted(ui, p, "Reading\u{2026}"),
            Ok(Some(v)) if v.settings.is_empty() => muted(ui, p, "There is nothing to set."),
            Ok(Some(v)) => {
                // keeps the scrollbar off the fields
                egui::Frame::new().inner_margin(egui::Margin { right: 12, ..Default::default() }).show(ui, |ui| {
                    for s in &v.settings {
                        setting(ui, p, s, d, ready);
                    }
                });
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let n = d.edits.len();
            if n == 0 {
                if big_button(ui, p, "Close", false, true).clicked() {
                    act = Some(Act::Close);
                }
                return;
            }
            // changes of other projects are saved with these, so it says how many there are
            if big_button(ui, p, &if n == 1 { "Save".into() } else { format!("Save {n} changes") }, true, ready).clicked() {
                act = Some(Act::Save);
            }
            if big_button(ui, p, "Cancel", false, ready).clicked() {
                act = Some(Act::Close);
            }
            if !ready {
                crate::theme::spinner(ui, p, 0.0);
            }
        });
    });
    // a click beside the dialog does not throw away what was typed, and nothing closes it while it saves
    let escape = modal.is_top_modal && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    let away = escape || (modal.backdrop_response.clicked() && d.edits.is_empty());
    act.or((away && (ready || d.edits.is_empty())).then_some(Act::Close))
}

/// What a provider can and cannot do, of what one of its kind may lack.
fn about(ui: &mut Ui, p: &Pal, v: &View) {
    for (word, has) in [("Can", true), ("Cannot", false)] {
        let list: Vec<&str> = v.capabilities.iter().filter(|(_, h)| *h == has).map(|(l, _)| l.as_str()).collect();
        if !list.is_empty() {
            ui.add_space(6.0);
            ui.add(Label::new(RichText::new(format!("{word}: {}.", list.join("; "))).size(META).color(p.weak)).wrap());
        }
    }
}

/// One setting: its name, what it does, and the control its kind asks for.
fn setting(ui: &mut Ui, p: &Pal, s: &Setting, d: &mut Dialog, ready: bool) {
    let key = (d.project.clone(), s.id.clone());
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(semi(&s.label).size(SMALL).color(p.text));
        if s.required {
            ui.label(RichText::new("Required").size(META).color(p.weak));
        }
    });
    ui.add_space(2.0);
    ui.add(Label::new(RichText::new(&s.description).size(META).color(p.weak)).wrap());
    ui.add_space(6.0);
    if s.project_only && d.project.is_none() {
        ui.add(Label::new(RichText::new("Each project has its own. Choose the project above.").size(META).color(p.body)).wrap());
    } else {
        let id = Id::unique(("provider-field", &d.provider, &key));
        if !d.fields.contains(&id) {
            d.fields.push(id);
        }
        let mut edit = d.edits.remove(&key);
        let before = edit.clone();
        let mut own = d.typed.remove(&key);
        ui.add_enabled_ui(ready, |ui| control(ui, p, s, &d.project, id, &mut edit, &mut own));
        if own {
            d.typed.insert(key.clone());
        }
        if edit != before {
            d.errors.remove(&key);
        }
        let problem = s.problem.as_ref().filter(|_| edit.is_none()).map(|e| (e, p.warn));
        if let Some((e, color)) = d.errors.get(&key).map(|e| (e, p.danger)).or(problem) {
            ui.add_space(4.0);
            ui.add(Label::new(RichText::new(clean(e)).size(META).color(color)).wrap());
        }
        if let Some(e) = edit {
            d.edits.insert(key, e);
        }
    }
    ui.add_space(16.0);
}

/// The control of one setting. `edit`: None while it is as stored; `own`: the user typed the value instead of picking it.
fn control(ui: &mut Ui, p: &Pal, s: &Setting, project: &Project, id: Id, edit: &mut Option<Option<String>>, own: &mut bool) {
    if s.kind == "secret" {
        return secret(ui, p, s, id, edit);
    }
    let stored = typed(&s.stored);
    let mut now = edit.clone().unwrap_or(stored.clone());
    // what counts without a value of its own is known only while there is none
    let inherited = s.stored.is_null().then(|| shown(&s.value)).flatten();
    let unset = without(project, inherited.as_deref());
    // one that is required and has no default cannot go back to it
    let can_unset = !s.required || inherited.is_some() || project.is_some();
    let mut options: Vec<(String, bool)> = can_unset.then(|| (unset.clone(), now.is_none())).into_iter().collect();
    let skip = options.len();
    let field = |ui: &mut Ui, text: &mut String, hint: String| ui.add(TextEdit::singleline(text).id(id).desired_width(f32::INFINITY).hint_text(hint)).changed();
    match s.kind.as_str() {
        "bool" => {
            options.extend([("On", "true"), ("Off", "false")].map(|(word, v)| (word.to_string(), now.as_deref() == Some(v))));
            if let Some(i) = buttons(ui, p, &options, true, false) {
                now = i.checked_sub(skip).map(|i| ["true", "false"][i].to_string());
            }
        }
        "choice" => {
            options.extend(s.options.iter().map(|o| (o.clone(), now.as_ref() == Some(o))));
            if let Some(i) = buttons(ui, p, &options, true, false) {
                now = i.checked_sub(skip).map(|i| s.options[i].clone());
                *own = false;
            }
            if s.other {
                ui.add_space(6.0);
                let mut text = now.clone().filter(|v| *own || !s.options.contains(v)).unwrap_or_default();
                if field(ui, &mut text, "Another value".into()) {
                    *own = true;
                    now = Some(text).filter(|t| !t.trim().is_empty());
                }
            }
        }
        "choices" => {
            let on = items(now.as_deref().unwrap_or_default());
            if !s.options.is_empty() {
                options.extend(s.options.iter().map(|o| (o.clone(), on.contains(o))));
                match buttons(ui, p, &options, true, true).map(|i| i.checked_sub(skip)) {
                    Some(None) => now = None,
                    Some(Some(i)) => {
                        // the first click changes what counts now
                        let mut l = if now.is_none() { items(&typed(&s.value).unwrap_or_default()) } else { on };
                        let o = &s.options[i];
                        if l.contains(o) {
                            l.retain(|x| x != o)
                        } else {
                            l.push(o.clone())
                        }
                        now = Some(l.join(", ")).filter(|t| !t.is_empty());
                    }
                    None => {}
                }
            }
            if s.other {
                if !s.options.is_empty() {
                    ui.add_space(6.0);
                }
                let mut text = now.clone().unwrap_or_default();
                if field(ui, &mut text, inherited.map_or("With commas between them".into(), |_| unset)) {
                    now = Some(text).filter(|t| !t.trim().is_empty());
                }
            }
        }
        kind => {
            let form = match (kind, s.range) {
                ("number", Some((lo, hi))) => format!("{lo} to {hi}"),
                ("file" | "folder", _) => "Its full path".into(),
                _ => String::new(),
            };
            let hint = match (inherited, form.is_empty()) {
                (Some(_), _) | (None, true) => {
                    if s.required && !can_unset {
                        String::new()
                    } else {
                        unset
                    }
                }
                (None, false) => form,
            };
            let mut text = now.clone().unwrap_or_default();
            if field(ui, &mut text, hint) {
                now = Some(text).filter(|t| !t.trim().is_empty());
            }
        }
    }
    // back to what is stored is no change, unless that cannot be used
    *edit = Some(now).filter(|n| *n != stored);
}

/// A secret is never shown: only whether there is one. What is typed replaces it.
fn secret(ui: &mut Ui, p: &Pal, s: &Setting, id: Id, edit: &mut Option<Option<String>>) {
    let removes = *edit == Some(None);
    let mut text = edit.clone().flatten().unwrap_or_default();
    let hint = if removes || s.saved != Some(true) { "Not entered" } else { "Saved. Type a new one to replace it" };
    if ui.add(TextEdit::singleline(&mut text).id(id).password(true).desired_width(f32::INFINITY).hint_text(hint)).changed() {
        *edit = Some(text).filter(|t| !t.is_empty()).map(Some);
    }
    if removes {
        ui.horizontal(|ui| {
            ui.label(RichText::new("It is removed when you save.").size(META).color(p.warn));
            if text_button(ui, p, "Keep", true).clicked() {
                *edit = None;
            }
        });
    } else if s.saved == Some(true) && edit.is_none() && danger_text(ui, p, "Remove").clicked() {
        *edit = Some(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2, Event, Pos2, RawInput, Rect};
    use serde_json::json;

    /// What the core says with these settings saved.
    fn view_of(name: &str, cfg: &str, project: Project) -> Vec<View> {
        crate::install_adapters();
        let home = std::env::temp_dir().join(format!("mu-integrations-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(["projects", "yaml"].join(".")), cfg).unwrap();
        let all = mu_core::provider::views(&home, project.as_deref());
        std::fs::remove_dir_all(&home).ok();
        all.unwrap()
    }

    fn state(all: Vec<View>) -> State {
        State { all, of_project: None }
    }

    type Draw<'a> = Box<dyn FnMut(&mut Ui) -> Option<Act> + 'a>;

    /// A window without a screen: what it drew, by text, and what a click there does.
    struct Screen<'a> {
        ctx: egui::Context,
        draw: Draw<'a>,
        texts: Vec<(String, Rect)>,
        act: Option<Act>,
    }

    impl<'a> Screen<'a> {
        fn new(draw: impl FnMut(&mut Ui) -> Option<Act> + 'a) -> Screen<'a> {
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            let mut s = Screen { ctx, draw: Box::new(draw), texts: vec![], act: None };
            (0..3).for_each(|_| s.frame(vec![]));
            s
        }
        fn frame(&mut self, events: Vec<Event>) {
            let input = RawInput { events, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 2400.0))), ..Default::default() };
            let mut act = None;
            let out = self.ctx.clone().run_ui(input, |ui| act = (self.draw)(ui).or(act.take()));
            self.act = act.or(self.act.take());
            self.texts.clear();
            for s in &out.shapes {
                texts(&s.shape, &mut self.texts);
            }
        }
        fn all(&self) -> Vec<&str> {
            self.texts.iter().map(|(t, _)| t.as_str()).collect()
        }
        fn shows(&self, text: &str) -> bool {
            self.texts.iter().any(|(t, _)| t.contains(text))
        }
        /// Click the first `text` below the first `after`.
        fn click(&mut self, after: &str, text: &str) -> Option<Act> {
            let from = self.texts.iter().find(|(t, _)| t == after).unwrap_or_else(|| panic!("no '{after}' in {:?}", self.all())).1.top();
            let at = self.texts.iter().find(|(t, r)| t == text && r.top() >= from - 12.0).unwrap_or_else(|| panic!("no '{text}' below '{after}' in {:?}", self.all())).1.center();
            let press = |pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
            self.act = None;
            self.frame(vec![Event::PointerMoved(at), press(true)]);
            self.frame(vec![press(false)]);
            self.frame(vec![]);
            self.act.take()
        }
        /// Type into the field whose hint is the first `hint` below `after`.
        fn type_in(&mut self, after: &str, hint: &str, text: &str) {
            self.click(after, hint);
            self.frame(vec![Event::Text(text.into())]);
            self.frame(vec![]);
        }
    }

    fn texts(s: &egui::Shape, out: &mut Vec<(String, Rect)>) {
        match s {
            egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.visual_bounding_rect())),
            egui::Shape::Vec(l) => l.iter().for_each(|s| texts(s, out)),
            _ => {}
        }
    }

    fn edits(d: &std::cell::RefCell<Dialog>) -> Vec<(String, Option<String>)> {
        d.borrow().edits.iter().map(|((_, s), v)| (s.clone(), v.clone())).collect()
    }

    /// The provider that only the tests have declares every kind of setting there is, and this dialog was not written for it.
    #[test]
    fn one_dialog_sets_every_kind_of_setting() {
        let s = state(view_of("kinds", "projects: []\n", None));
        let view = s.all.iter().find(|v| v.id == "mock").unwrap();
        let mut kinds: Vec<&str> = view.settings.iter().map(|s| s.kind.as_str()).collect();
        kinds.sort_unstable();
        kinds.dedup();
        assert_eq!(kinds, ["bool", "choice", "choices", "file", "folder", "number", "secret", "text"]);
        let d = std::cell::RefCell::new(Dialog::new("mock".into()));
        let mut w = Screen::new(|ui| dialog(ui.ctx(), &Pal::get(false), Some(&s), &mut d.borrow_mut(), &[], true));
        for f in &view.settings {
            assert!(w.shows(&f.label) && w.shows(&f.description), "{}: {:?}", f.id, w.all());
        }
        assert!(w.shows("Default: Off") && w.shows("Default: 2") && w.shows("Default: read, write"), "what counts now: {:?}", w.all());
        assert!(!w.shows("Save"), "nothing to save");

        w.type_in("MUTHUR's model", "Another value", "tiny-9");
        w.type_in("Greeting", "Default", "Hello, you");
        w.type_in("Key", "Not entered", "hush");
        w.click("Verbose", "On");
        w.type_in("Retries", "Default: 2", "4");
        w.click("Mood", "brisk");
        w.click("Tools", "shell");
        w.type_in("Program", "Its full path", "C:/x.exe");
        w.type_in("Log folder", "Its full path", "C:/logs");
        let some = |id: &str, v: &str| (id.to_string(), Some(v.to_string()));
        let all = [
            some("coordinator_model", "tiny-9"),
            some("greeting", "Hello, you"),
            some("key", "hush"),
            some("logs", "C:/logs"),
            some("mood", "brisk"),
            some("path", "C:/x.exe"),
            some("retries", "4"),
            some("tools", "read, write, shell"),
            some("verbose", "true"),
        ];
        assert_eq!(edits(&d), all);
        assert!(!w.shows("hush"), "a secret is not shown while it is typed");
        assert!(w.shows("Save 9 changes"));
        // back to what is stored is no change
        w.click("Mood", "Default: calm");
        w.click("Verbose", "Default: Off");
        assert_eq!(edits(&d).len(), 7);
        assert_eq!(w.click("Mock Agent", "Save 7 changes"), Some(Act::Save));

        let requests: Vec<String> = d.borrow().changes(&s.all).iter().map(|(_, c)| json!(c).to_string()).collect();
        assert!(requests.iter().any(|r| r.contains("SetSecret") && r.contains("\"key\"")), "{requests:?}");
        assert_eq!(requests.iter().filter(|r| r.contains("SetForProvider")).count(), 6);
        assert!(!requests.iter().any(|r| r.contains("hush")));
    }

    #[test]
    fn typing_through_a_listed_value_loses_nothing() {
        let s = state(view_of("letters", "projects: []\n", None));
        let d = std::cell::RefCell::new(Dialog::new("mock".into()));
        let mut w = Screen::new(|ui| dialog(ui.ctx(), &Pal::get(false), Some(&s), &mut d.borrow_mut(), &[], true));
        let model = |t: &str| vec![("coordinator_model".to_string(), Some(t.to_string()))];
        w.click("MUTHUR's model", "Another value");
        for (i, c) in "tiny-1-mini".char_indices() {
            w.frame(vec![Event::Text(c.into())]);
            assert_eq!(edits(&d), model(&"tiny-1-mini"[..=i]));
        }
        // and back over it
        for _ in "-mini".chars() {
            w.frame(vec![Event::Key { key: egui::Key::Backspace, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }]);
        }
        w.frame(vec![Event::Text("0".into())]);
        assert_eq!(edits(&d), model("tiny-10"));
        // one that is picked leaves the field
        w.click("MUTHUR's model", "tiny-2");
        w.frame(vec![]);
        assert!(edits(&d) == model("tiny-2") && w.shows("Another value"), "{:?}", w.all());
    }

    /// MUTHUR's terminal takes the keyboard while the pointer is over it. A token typed into the dialog must not go there.
    #[test]
    fn the_terminal_beside_the_dialog_does_not_take_the_keyboard() {
        let s = state(view_of("keyboard", "projects: []\n", None));
        let d = std::cell::RefCell::new(Dialog::new("pager".into()));
        let (terminal, open, took) = (Id::unique("terminal"), std::cell::Cell::new(true), std::cell::Cell::new(0));
        let mut w = Screen::new(|ui| {
            // as `App::terminal` does it
            let rect = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 2400.0));
            ui.interact(rect, terminal, egui::Sense::click());
            if crate::term::takes_keyboard(ui, rect) {
                took.set(took.get() + 1);
                ui.memory_mut(|m| m.request_focus(terminal));
            }
            open.get().then(|| dialog(ui.ctx(), &Pal::get(false), Some(&s), &mut d.borrow_mut(), &[], true)).flatten()
        });
        w.click("App token", "Not entered");
        for (i, c) in "app-hush".chars().enumerate() {
            // beside the dialog, in every corner and close to its side
            let at = [pos2(5.0, 5.0), pos2(890.0, 2390.0), pos2(5.0, 1200.0), pos2(180.0, 1200.0)][i % 4];
            w.frame(vec![Event::PointerMoved(at)]);
            w.frame(vec![Event::Text(c.into())]);
        }
        assert_eq!((edits(&d), took.get()), (vec![("app_token".to_string(), Some("app-hush".to_string()))], 0));
        // without the dialog it does take it: the test sees what it is about
        open.set(false);
        w.frame(vec![Event::PointerMoved(pos2(6.0, 6.0))]);
        w.frame(vec![Event::PointerMoved(pos2(7.0, 7.0))]);
        assert!(took.get() > 0);
    }

    #[test]
    fn a_stored_value_shows_and_can_be_taken_back() {
        let cfg = "providers:\n  mock:\n    mood: angry\n    greeting: Hi\n    tools: [shell]\n    verbose: true\nprojects: []\n";
        let mut s = state(view_of("stored", cfg, None));
        let key = s.all.iter_mut().find(|v| v.id == "mock").unwrap().settings.iter_mut().find(|s| s.kind == "secret").unwrap();
        key.saved = Some(true);
        let d = std::cell::RefCell::new(Dialog::new("mock".into()));
        let mut w = Screen::new(|ui| dialog(ui.ctx(), &Pal::get(true), Some(&s), &mut d.borrow_mut(), &[], true));
        assert!(w.shows("Hi") && w.shows("providers.mock.mood must be one of calm, brisk"), "{:?}", w.all());
        assert!(w.shows("Saved. Type a new one to replace it"));
        w.click("Mood", "Default");
        w.click("Verbose", "Default");
        w.click("Key", "Remove");
        w.click("Tools", "shell");
        let none = |id: &str| (id.to_string(), None);
        assert_eq!(edits(&d), [none("key"), none("mood"), none("tools"), none("verbose")], "an unusable value can be replaced by the default, and none chosen is the default");
        assert!(w.shows("It is removed when you save."));
        w.click("Key", "Keep");
        assert_eq!(edits(&d).len(), 3);
    }

    #[test]
    fn a_project_has_its_own_values() {
        let cfg = "providers:\n  mock:\n    retries: 3\nprojects:\n  - id: beta\n    workspace: C:/beta\n    providers:\n      mock:\n        greeting: Hi\n";
        let beta = Some("beta".to_string());
        let s = State { of_project: Some(("beta".into(), Ok(view_of("project", cfg, beta.clone())))), ..state(view_of("everywhere", cfg, None)) };
        let d = std::cell::RefCell::new(Dialog::new("mock".into()));
        let mut w = Screen::new(|ui| dialog(ui.ctx(), &Pal::get(false), Some(&s), &mut d.borrow_mut(), &["beta".into(), "gone".into()], true));
        assert_eq!(w.click("Mock Agent", "beta"), Some(Act::Project(beta.clone())));
        w.type_in("Greeting", "Default", "all");
        d.borrow_mut().project = beta.clone();
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(w.shows("Hi") && w.shows("As for all projects: 3") && !w.shows("Mood"), "{:?}", w.all());
        w.type_in("Retries", "As for all projects: 3", "5");
        let keys: Vec<Key> = d.borrow().edits.keys().cloned().collect();
        assert_eq!(keys, [(None, "greeting".to_string()), (beta, "retries".to_string())], "both are saved, each in its place");
        d.borrow_mut().project = Some("gone".into());
        w.frame(vec![]);
        w.frame(vec![]);
        assert!(w.shows("Reading"));
    }

    #[test]
    fn a_refused_value_stays_with_its_reason_and_the_rest_is_saved() {
        let ctx = egui::Context::default();
        let key = |s: &str| (None, s.to_string());
        let mut d = Dialog::new("mock".into());
        d.edits = [(key("retries"), Some("9".into())), (key("greeting"), Some("Hi".into()))].into();
        let mut panel = Panel { dialog: Some(d), saving: true, asks: 2, ..Default::default() };
        let answer = |n, done| Answer { n, done, state: Ok(state(vec![])) };
        panel.answered(answer(1, vec![]), &ctx);
        assert!(panel.saving, "the answer to an earlier question");
        panel.answered(answer(2, vec![(About::Setting(key("greeting")), Ok(Value::Null)), (About::Setting(key("retries")), Err("\u{2}from 0 to 5".into()))]), &ctx);
        let d = panel.dialog.as_ref().unwrap();
        assert_eq!((d.edits.len(), d.errors[&key("retries")].as_str(), panel.saving), (1, "from 0 to 5", false));
        // saved at last: the dialog closes
        panel.answered(answer(3, vec![(About::Setting(key("retries")), Ok(Value::Null))]), &ctx);
        assert!(panel.dialog.is_none());
    }

    #[test]
    fn an_older_answer_does_not_replace_a_newer_one() {
        let ctx = egui::Context::default();
        let mut panel = Panel::default();
        panel.answered(Answer { n: 2, done: vec![], state: Ok(state(vec![])) }, &ctx);
        panel.answered(Answer { n: 1, done: vec![(About::Provider("forge".into()), Err("\u{2}no".into()))], state: Err("late".into()) }, &ctx);
        assert!(panel.error.is_none() && panel.refused == Some((About::Provider("forge".into()), "no".into())), "but what became of a change always counts");
    }

    #[test]
    fn every_provider_has_a_row_in_its_group() {
        let mut views = view_of("rows", "providers:\n  pager:\n    enabled: true\nprojects:\n  - id: beta\n    workspace: C:/beta\n", None);
        // Exercise the missing-settings row independently of the machine's credential store.
        let pager = views.iter_mut().find(|v| v.id == "pager").unwrap();
        for setting in pager.settings.iter_mut().filter(|s| s.kind == "secret") {
            setting.saved = Some(false);
            setting.problem = None;
        }
        let panel = Panel { state: Some(state(views)), ..Default::default() };
        let mut w = Screen::new(|ui| overview(ui, &Pal::get(false), &panel));
        for r in mu_core::adapters::providers() {
            assert!(w.shows(r.provider().name()) && w.shows(r.category().title()), "{:?}", w.all());
        }
        assert_eq!(w.all().iter().filter(|t| **t == "Configure").count(), mu_core::adapters::providers().count());
        assert!(w.shows("Not set: App token, Bot token, Channel ID, Authorized users"), "{:?}", w.all());
        assert_eq!(w.click("Pager", "Configure"), Some(Act::Configure("pager".into())));
        assert_eq!(w.click("Forge", "Disable"), Some(Act::Switch("forge".into(), false)), "nothing depends on it");
        assert_eq!(w.click("Beads", "Disable"), Some(Act::Switch("beads".into(), false)), "the core says what needs it");
        // a group without a provider has no heading
        drop(w);
        let mut only = panel.state.unwrap();
        only.all.retain(|v| v.category != Category::RequestChannel.id());
        let panel = Panel { state: Some(only), ..Default::default() };
        assert!(!Screen::new(|ui| overview(ui, &Pal::get(false), &panel)).shows(Category::RequestChannel.title()));
    }

    #[test]
    fn a_channel_says_whether_it_is_connected_and_why_not() {
        let mut v = view_of("connection", "providers:\n  pager:\n    enabled: true\n", None).into_iter().find(|v| v.id == "pager").unwrap();
        v.settings.clear();
        for (connection, says, bad) in [
            (Connection::Off, "On \u{b7} connecting\u{2026}", false),
            (Connection::Connecting, "On \u{b7} connecting\u{2026}", false),
            (Connection::Connected, "On \u{b7} connected", false),
            (Connection::Unusable("the token was refused".into()), "Not connected: the token was refused", true),
            (Connection::Trouble("\u{2}no answer in time".into()), "Not connected: no answer in time. MUTHUR tries again by itself.", true),
        ] {
            v.connection = Some(connection);
            assert_eq!(state_line(&v), (says.to_string(), bad));
        }
        v.enabled = false;
        assert_eq!(state_line(&v).0, "Off", "whatever it was before");
    }

    #[test]
    fn disabling_says_what_depends_on_it_and_stops_nothing() {
        let mut all = view_of("needed", "projects:\n  - id: beta\n    workspace: C:/beta\n    pr: forge web main\n", None);
        let s = |asked: &str| Panel { state: Some(state(all.clone())), asked: Some(asked.into()), ..Default::default() };
        let host = s("forge");
        let mut w = Screen::new(|ui| overview(ui, &Pal::get(false), &host));
        assert!(w.shows("It stays on, because something needs it.") && w.shows("Project beta: it holds the pull requests"), "{:?}", w.all());
        assert_eq!(w.click("Forge", "Disable"), Some(Act::Ask(None)), "it hides the words again and switches nothing");
        // nothing needs it any more
        all.iter_mut().find(|v| v.id == "forge").unwrap().needed_by.clear();
        let host = Panel { state: Some(state(all.clone())), asked: Some("forge".into()), ..Default::default() };
        let mut w = Screen::new(|ui| overview(ui, &Pal::get(false), &host));
        assert!(!w.shows("It stays on"), "{:?}", w.all());
        assert_eq!(w.click("Forge", "Disable"), Some(Act::Switch("forge".into(), false)));
    }

    /// One agent program for everything: the row says so, and another one is used only after the user knows what that means.
    #[test]
    fn one_agent_program_is_used_for_everything() {
        let mut all = view_of("agents", "projects: []\n", None);
        all.iter_mut().find(|v| v.id == "claude").unwrap().sessions = 2;
        let mock = |can: bool| {
            let mut all = all.clone();
            all.iter_mut().find(|v| v.id == "mock").unwrap().choosable = can;
            state(all)
        };
        let panel = Panel { state: Some(mock(true)), ..Default::default() };
        let mut w = Screen::new(|ui| overview(ui, &Pal::get(false), &panel));
        assert!(w.shows("In use for MUTHUR and all workers \u{b7} 2 sessions") && w.shows("Not in use") && !w.shows("Used for"), "{:?}", w.all());
        assert_eq!(w.click("Mock Agent", "Use"), Some(Act::Use("mock".into(), false)));
        let panel = Panel { state: Some(mock(false)), ..Default::default() };
        let w = Screen::new(|ui| overview(ui, &Pal::get(false), &panel));
        assert!(w.shows("Cannot run MUTHUR yet") && w.all().iter().filter(|t| **t == "Use").count() == 2, "only GitHub Copilot and OpenAI Codex: {:?}", w.all());

        let answer = |c: Change| Answer { n: 1, done: vec![(About::Agent("mock".into()), Ok(serde_json::to_value(c).unwrap()))], state: Ok(mock(true)) };
        let ask = Change { done: false, parked: vec!["b-1 (beta)".into()], restarts: true };
        let mut panel = Panel::default();
        panel.answered(answer(ask.clone()), &egui::Context::default());
        let mut w = Screen::new(|ui| overview(ui, &Pal::get(false), &panel));
        assert!(w.shows("MUTHUR's conversation ends after its current turn, and a fresh one starts on Mock Agent.") && w.shows("b-1 (beta)"), "{:?}", w.all());
        assert_eq!(w.click("Mock Agent", "Keep"), Some(Act::Ask(None)));
        assert_eq!(w.click("Mock Agent", "Change"), Some(Act::Use("mock".into(), true)));
        drop(w);
        let mut panel = Panel::default();
        panel.answered(answer(Change { done: true, ..ask }), &egui::Context::default());
        assert_eq!(panel.change, None);
        // one that works still: the reason shows in its row
        let mut panel = Panel::default();
        panel.answered(Answer { n: 1, done: vec![(About::Agent("mock".into()), Err("\u{2}b-1 (beta) still runs on Claude Code".into()))], state: Ok(mock(true)) }, &egui::Context::default());
        assert!(Screen::new(|ui| overview(ui, &Pal::get(false), &panel)).shows("b-1 (beta) still runs on Claude Code"));
    }

    #[test]
    fn escape_closes_the_dialog_and_what_was_typed_is_forgotten() {
        let s = state(view_of("escape", "projects: []\n", None));
        let d = std::cell::RefCell::new(Dialog::new("pager".into()));
        let mut w = Screen::new(|ui| dialog(ui.ctx(), &Pal::get(false), Some(&s), &mut d.borrow_mut(), &[], true));
        w.type_in("App token", "Not entered", "app-hush");
        // a click beside it does not throw the text away
        let at = pos2(5.0, 5.0);
        let press = |pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        w.act = None;
        w.frame(vec![Event::PointerMoved(at), press(true)]);
        w.frame(vec![press(false)]);
        assert_eq!(w.act, None);
        w.frame(vec![Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }]);
        assert_eq!(w.act.take(), Some(Act::Close));
        let ctx = w.ctx.clone();
        drop(w);
        let fields = d.borrow().fields.clone();
        let held = |ctx: &egui::Context| fields.iter().filter(|id| egui::text_edit::TextEditState::load(ctx, **id).is_some()).count();
        assert!(held(&ctx) > 0);
        d.into_inner().forget(&ctx);
        assert_eq!(held(&ctx), 0);
    }
}
