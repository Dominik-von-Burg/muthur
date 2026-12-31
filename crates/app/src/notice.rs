//! Tasks that are not up to date: said once, by a mark in the titlebar that opens the details. A source that is only slow is
//! not mentioned. One that stays behind is (neutral), and one that does so for long, or of which nothing is known, is a
//! warning. The mark is gone with the next good reading.
use crate::theme::{Pal, META, SMALL};
use eframe::egui::{self, RichText, Ui};
use jiff::Timestamp;
use mu_core::inbox::Inbox;
use serde_json::Value;

/// How long after the core named an answer old it is mentioned. The core waits a minute itself.
const GRACE_SECS: i64 = 60;
/// From this long after, it is a warning: about five minutes without an answer.
const LASTING_SECS: i64 = 4 * 60;

/// A project whose tasks are not as they are now.
#[derive(Debug, PartialEq)]
pub struct Behind {
    pub project: String,
    /// The clock time of the reading that shows. None: nothing of it is known.
    pub updated: Option<String>,
    /// Why the last reading failed. None: it has not answered yet.
    pub why: Option<String>,
    pub lasting: bool,
    read_at: Option<Timestamp>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Notice {
    pub projects: Vec<Behind>,
}

fn time(v: &Value) -> Option<Timestamp> {
    v.as_str()?.parse().ok()
}

impl Notice {
    /// `data`: the status data of the same view as `inbox`.
    pub fn of(inbox: &Inbox, data: &Value, now: Timestamp) -> Notice {
        let unread = inbox.unread.iter().map(|(id, why)| {
            // what a failed reading still knows of earlier ones
            let p = &data["projects"][id];
            let then = p["stale_tasks"].as_array().zip(p["stale_at"].as_str()).map(|(rows, at)| format!(" Last read {at}: {} tasks then.", rows.len()));
            Behind { project: id.clone(), updated: None, why: Some(format!("{why}{}", then.unwrap_or_default())), lasting: true, read_at: None }
        });
        let mut projects: Vec<Behind> = unread.collect();
        for (id, updated) in &inbox.old {
            let p = &data["projects"][id];
            let Some(secs) = time(&p["old_since"]).map(|t| now.as_second() - t.as_second()) else { continue };
            if secs < GRACE_SECS || projects.iter().any(|b| b.project == *id) {
                continue;
            }
            let why = p["old_reason"].as_str().map(String::from);
            projects.push(Behind { project: id.clone(), updated: Some(updated.clone()), why, lasting: secs >= GRACE_SECS + LASTING_SECS, read_at: time(&p["read_at"]) });
        }
        Notice { projects }
    }

    pub fn warning(&self) -> bool {
        self.projects.iter().any(|b| b.lasting)
    }

    /// Some shown tasks are old enough to say so.
    fn behind(&self) -> bool {
        self.projects.iter().any(|b| b.updated.is_some())
    }

    /// One plain sentence, or two when some are old and others unknown.
    pub fn sentence(&self) -> String {
        let named = |of: &[&Behind]| match of {
            [one] => one.project.clone(),
            many => format!("{} projects", many.len()),
        };
        let (old, unknown): (Vec<&Behind>, Vec<&Behind>) = self.projects.iter().partition(|b| b.updated.is_some());
        let mut out = vec![];
        if let Some(oldest) = old.iter().min_by_key(|b| b.read_at).and_then(|b| b.updated.as_deref()) {
            out.push(format!("Tasks of {} last updated {}.", named(&old), oldest.get(..5).unwrap_or(oldest)));
        }
        if !unknown.is_empty() {
            out.push(format!("Tasks of {} could not be read, so what waits there is unknown.", named(&unknown)));
        }
        out.join(" ")
    }

    /// What an empty list says instead of claiming that there is nothing, and None when that may be claimed.
    pub fn gap(&self, inbox: &Inbox) -> Option<String> {
        if !inbox.unread.is_empty() {
            Some("Some tasks are not known. The mark in the top bar says which.".into())
        } else if self.behind() {
            Some("Nothing as of the last update. The mark in the top bar says when that was.".into())
        } else {
            (!inbox.reading.is_empty()).then(|| format!("Still reading the tasks of {}.", inbox.reading.join(", ")))
        }
    }

    /// The popover under the titlebar's mark. True: Retry now was clicked.
    pub fn details(&self, ui: &mut Ui, p: &Pal) -> bool {
        ui.add(egui::Label::new(RichText::new(self.sentence()).size(SMALL).color(p.text)).wrap());
        ui.add_space(8.0);
        for b in &self.projects {
            let line = match &b.updated {
                Some(at) if b.lasting => format!("{}: last updated {at}, no update for over 5 minutes", b.project),
                Some(at) => format!("{}: last updated {at}", b.project),
                None => format!("{}: no data", b.project),
            };
            ui.add(egui::Label::new(RichText::new(line).size(SMALL).color(if b.lasting { p.warn } else { p.text })).wrap());
            if let Some(why) = &b.why {
                ui.add(egui::Label::new(RichText::new(crate::sync::clean(why)).size(META).color(p.weak)).wrap());
            }
            ui.add_space(4.0);
        }
        ui.add_space(4.0);
        crate::theme::secondary_button(ui, p, "Retry now", true).on_hover_text("Reads every project again. A reading still under way is waited for first.").clicked()
    }
}

/// The age of what is old but not mentioned yet, for the status tooltip.
pub fn quiet(inbox: &Inbox, notice: &Notice) -> Vec<String> {
    let listed = |id: &str| notice.projects.iter().any(|b| b.project == id);
    inbox.old.iter().filter(|(id, _)| !listed(id)).map(|(id, at)| format!("Tasks of {id} last updated {at}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_second(1_000_000 + secs).unwrap()
    }

    /// Projects old since second 0, read one second apart.
    fn old(ids: &[&str]) -> (Inbox, Value) {
        let inbox = Inbox { old: ids.iter().enumerate().map(|(i, id)| (id.to_string(), format!("14:32:2{i}"))).collect(), ..Default::default() };
        let projects: serde_json::Map<String, Value> = ids.iter().enumerate().map(|(i, id)| (id.to_string(), json!({"old_since": at(0).to_string(), "read_at": at(i as i64 - 60).to_string()}))).collect();
        (inbox, json!({"projects": projects}))
    }

    #[test]
    fn a_slow_reading_is_not_mentioned_but_its_age_can_be_found() {
        let (ib, data) = old(&["a", "b"]);
        let n = Notice::of(&ib, &data, at(GRACE_SECS - 1));
        assert!(n.projects.is_empty() && !n.warning() && n.gap(&ib).is_none());
        assert_eq!(quiet(&ib, &n), ["Tasks of a last updated 14:32:20", "Tasks of b last updated 14:32:21"]);
    }

    #[test]
    fn several_old_projects_are_one_calm_notice_that_becomes_a_warning() {
        let (ib, data) = old(&["a", "b", "c", "d", "e"]);
        let n = Notice::of(&ib, &data, at(GRACE_SECS));
        assert_eq!((n.projects.len(), n.warning()), (5, false));
        assert_eq!(n.sentence(), "Tasks of 5 projects last updated 14:32.");
        assert!(n.gap(&ib).unwrap().starts_with("Nothing as of the last update."), "an empty list is not called empty");
        assert!(quiet(&ib, &n).is_empty());
        assert!(Notice::of(&ib, &data, at(GRACE_SECS + LASTING_SECS)).warning());
    }

    #[test]
    fn a_project_without_data_is_a_warning_at_once() {
        let ib = Inbox { unread: vec![("shop".into(), "bd timed out".into())], ..Default::default() };
        let n = Notice::of(&ib, &json!({"projects": {"shop": {"error": "bd timed out"}}}), at(0));
        assert!(n.warning());
        assert_eq!(n.sentence(), "Tasks of shop could not be read, so what waits there is unknown.");
        assert!(n.gap(&ib).unwrap().starts_with("Some tasks are not known."));
    }

    #[test]
    fn it_is_gone_after_the_next_good_reading() {
        let n = Notice::of(&Inbox::default(), &json!({"projects": {"a": {}}}), at(3600));
        assert!(n.projects.is_empty() && n.gap(&Inbox::default()).is_none());
    }
}
