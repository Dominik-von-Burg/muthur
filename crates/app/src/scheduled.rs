//! The titlebar's Scheduled: the recurring duties that are due now, each with Open, Start and Skip, and when every duty
//! is next. Due duties show nowhere else.
use crate::board::{Board, Group, What};
use crate::columns::{padded, POPUP_PAD};
use crate::due::{confirm_text, due_text, key_of, missed_text, next_text, DueOp};
use crate::tasks::task_tip;
use crate::theme::{danger_text, item_row, muted, semi, spinner, task_title, text_button, text_w, Pal, META, TEXT_GAP, TEXT_GAP_W};
use crate::App;
use eframe::egui::{self, RichText, Ui};
use mu_core::snapshot::Snapshot;

impl App {
    pub(crate) fn scheduled_section(&mut self, ui: &mut Ui, s: &Snapshot, b: &Board, p: &Pal) {
        let now = jiff::Zoned::now();
        let today = now.date().to_string();
        let next = mu_core::desktop::scheduled(s);
        let due = b.due.len();
        let pads = (POPUP_PAD, POPUP_PAD);
        let section = |ui: &mut Ui, text: String| {
            ui.add_space(6.0);
            padded(ui, |ui| ui.label(semi(text).size(META).color(p.weak)));
        };
        ui.spacing_mut().item_spacing.y = 0.0;
        if let Some(u) = s.inbox.unknown() {
            padded(ui, |ui| ui.label(RichText::new(format!("{u} Its duties are not shown.")).small().color(p.warn)));
            ui.add_space(6.0);
        }
        if due == 0 && next.is_empty() {
            if s.inbox.unread.is_empty() {
                padded(ui, |ui| muted(ui, p, "Nothing is scheduled. Tell MUTHUR what should come back every day or week."));
            }
            return;
        }
        let mut open = None;
        // Start, Skip (asked first when it also closes missed days) and Keep, done after drawing
        let (mut run, mut ask, mut keep) = (None, None, None);
        if due > 0 {
            section(ui, format!("Due {due}"));
            for (i, e) in b.due.iter().enumerate() {
                let What::Due(d) = &e.what else { continue };
                let key = key_of(d);
                let busy = self.due_busy.contains_key(&key);
                let asking = !busy && self.due_confirm.contains(&key);
                let labels: &[&str] = if asking { &["Keep", "Skip all"] } else { &["Open", "Start", "Skip"] };
                let pad = 2.0 * ui.spacing().button_padding.x;
                let right_w = labels.iter().map(|t| text_w(ui, t, META, true) + pad).sum::<f32>() + 8.0 * (labels.len() - 1) as f32;
                item_row(
                    ui,
                    p,
                    i == 0,
                    pads,
                    right_w,
                    |ui| {
                        task_title(ui, p, self.extras.task_provider(&d.project, &d.duty_id), &d.title).on_hover_ui(|ui| task_tip(ui, p, &d.title, &d.project, &d.duty_id));
                        ui.spacing_mut().interact_size.y = 0.0;
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = TEXT_GAP_W;
                            ui.label(RichText::new(due_text(d, &today)).size(META).color(p.danger));
                            ui.label(RichText::new(format!("{}{}", d.project, if e.source.is_empty() { String::new() } else { format!("{TEXT_GAP}{}", e.source) })).size(META).color(p.weak));
                        });
                        if asking {
                            ui.label(RichText::new(confirm_text(d)).size(META).color(p.warn));
                        } else if let Some(m) = missed_text(d) {
                            ui.label(RichText::new(m).size(META).color(p.warn));
                        }
                        if let Some(err) = self.due_errors.get(&key) {
                            ui.add(egui::Label::new(RichText::new(err).size(META).color(p.danger)).wrap());
                        }
                    },
                    // added from the right edge leftwards
                    |ui| {
                        if busy {
                            spinner(ui, p, 0.0);
                        } else if asking {
                            if danger_text(ui, p, "Skip all").on_hover_text("Records today's and the missed days as skipped without closing the task").clicked() {
                                run = Some((d.clone(), DueOp::Skip));
                            }
                            if text_button(ui, p, "Keep", true).clicked() {
                                keep = Some(key.clone());
                            }
                        } else {
                            if text_button(ui, p, "Skip", true).on_hover_text("Close it without running it").clicked() {
                                if d.missed.is_empty() {
                                    run = Some((d.clone(), DueOp::Skip));
                                } else {
                                    ask = Some(key.clone());
                                }
                            }
                            if text_button(ui, p, "Start", true).on_hover_text("Start a worker on it now").clicked() {
                                run = Some((d.clone(), DueOp::Start));
                            }
                            if text_button(ui, p, "Open", true).on_hover_text("What it does, in a window").clicked() {
                                open = Some(e.key.clone());
                            }
                        }
                    },
                );
            }
        }
        if !next.is_empty() {
            section(ui, "Next".into());
        }
        for (i, d) in next.iter().enumerate() {
            let when = d.next.as_ref().map(|n| next_text(n, now.date())).unwrap_or_default();
            item_row(
                ui,
                p,
                i == 0,
                pads,
                text_w(ui, &when, META, false),
                |ui| {
                    task_title(ui, p, self.extras.task_provider(&d.project, &d.duty_id), &d.title).on_hover_ui(|ui| task_tip(ui, p, &d.title, &d.project, &d.duty_id));
                    match &d.next {
                        Ok(_) => ui.label(
                            RichText::new(format!(
                                "{}{TEXT_GAP}{}{}",
                                d.project,
                                mu_core::tasks::source_of(&s.data, &d.project, &d.duty_id).map_or_else(String::new, |f| format!("{}{TEXT_GAP}", f.mark())),
                                d.schedule
                            ))
                            .size(META)
                            .color(p.weak),
                        ),
                        Err(e) => ui.label(RichText::new(e).size(META).color(p.warn)),
                    };
                },
                |ui| {
                    ui.label(RichText::new(&when).size(META).color(p.text));
                },
            );
        }
        if let Some((d, op)) = run {
            self.due_act(&d, op);
        }
        self.due_confirm.extend(ask);
        if let Some(key) = keep {
            self.due_confirm.remove(&key);
        }
        if let Some(key) = open {
            self.popup = None;
            self.open_preview(Group::Due, key, None);
        }
    }
}
