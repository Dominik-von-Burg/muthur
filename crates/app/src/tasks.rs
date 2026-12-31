//! The words for MUTHUR tasks.
use crate::theme::{Pal, TEXT_GAP};
use eframe::egui::{self, RichText};
use mu_core::tasks::MuTask;

pub fn start_tip(t: &MuTask) -> &'static str {
    if t.started {
        "Start a new agent on this task: it carries on from the task's notes"
    } else {
        "Start an agent on this task now"
    }
}

/// Tooltip on a task title: the full title, then project and ID muted.
pub fn task_tip(ui: &mut egui::Ui, p: &Pal, title: &str, project: &str, id: &str) {
    ui.set_max_width(360.0);
    ui.label(title);
    ui.label(RichText::new(format!("{project}{TEXT_GAP}{id}")).small().color(p.weak));
}
