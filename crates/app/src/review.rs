//! A PR in the preview window: its chips (checks, draft, destination), changed files and a small coloured diff.
use crate::theme::{quiet_button, tint, Pal};
use eframe::egui::{self, RichText};
use mu_core::review::Review;
use std::collections::HashSet;

/// Lines of one file's diff shown before "Show all".
pub const DIFF_CAP: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffKind {
    Add,
    Del,
    Hunk,
    /// "\ No newline at end of file"
    Meta,
    Ctx,
}

/// Class of one line of a hunks-only patch (it starts at the first `@@`, so `+++`/`---` are content, not headers).
pub fn classify(line: &str) -> DiffKind {
    match line.as_bytes().first() {
        Some(b'+') => DiffKind::Add,
        Some(b'-') => DiffKind::Del,
        Some(b'@') if line.starts_with("@@") => DiffKind::Hunk,
        Some(b'\\') => DiffKind::Meta,
        _ => DiffKind::Ctx,
    }
}

/// How many lines to draw: all, or at most the cap.
pub fn shown_lines(total: usize, all: bool) -> usize {
    if all {
        total
    } else {
        total.min(DIFF_CAP)
    }
}

/// The state of a PR's review load.
pub enum Load {
    Loading,
    Ready(std::sync::Arc<Review>),
    Failed(String),
}

/// The chips of a PR: (text, tone) with tone ok / warn / plain: checks, draft, state, review decision, destination.
pub fn chips(rv: &Review) -> Vec<(String, Tone)> {
    let c = &rv.checks;
    let mut v = vec![];
    if rv.state != "OPEN" && !rv.state.is_empty() {
        v.push((rv.state.to_lowercase().replace('_', " "), Tone::Warn));
    }
    if rv.draft {
        v.push(("Draft".to_string(), Tone::Warn));
    }
    if !c.failed.is_empty() {
        v.push((format!("{} check{} failed", c.failed.len(), if c.failed.len() == 1 { "" } else { "s" }), Tone::Warn));
    }
    if !c.pending.is_empty() {
        v.push((format!("{} check{} running", c.pending.len(), if c.pending.len() == 1 { "" } else { "s" }), Tone::Plain));
    }
    if c.passed > 0 && c.failed.is_empty() {
        v.push((if c.passed == 1 { "1 check passes".to_string() } else { format!("{} checks pass", c.passed) }, Tone::Ok));
    }
    if !rv.review_decision.is_empty() {
        let d = rv.review_decision.to_lowercase().replace('_', " ");
        v.push((d.clone(), if d == "approved" { Tone::Ok } else { Tone::Plain }));
    }
    if !rv.base.is_empty() {
        v.push((format!("Into {}", rv.base), Tone::Plain));
    }
    v
}

/// What failed checks mean for the approval the view still offers, in a sentence; None when no check failed.
pub fn failed_checks(rv: &Review, host: &str) -> Option<String> {
    let f = &rv.checks.failed;
    let what = match f.as_slice() {
        [] => return None,
        [one] => format!("The check \u{201c}{one}\u{201d} failed"),
        _ => format!("{} checks failed ({})", f.len(), f.join(", ")),
    };
    Some(format!("{what}. Your approval does not skip a check: {host} refuses the merge as long as a required check fails."))
}

/// Green-tinted good news, orange-tinted problems, grey for the rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Warn,
    Plain,
}

/// The changed files, each a collapsible header with its coloured diff. `key` keeps the open states apart per item.
pub fn files_ui(ui: &mut egui::Ui, p: &Pal, key: &str, rv: &Review, expanded: &mut HashSet<String>) {
    let (a, d): (u64, u64) = rv.files.iter().fold((0, 0), |(a, d), f| (a + f.additions, d + f.deletions));
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("{} file{} changed", rv.files.len(), if rv.files.len() == 1 { "" } else { "s" })).size(crate::theme::SMALL).color(p.weak));
        ui.label(RichText::new(format!("+{a}")).size(crate::theme::SMALL).color(p.ok));
        ui.label(RichText::new(format!("\u{2212}{d}")).size(crate::theme::SMALL).color(p.danger));
    });
    for f in &rv.files {
        let head = {
            let mut job = egui::text::LayoutJob::default();
            job.append(&f.path, 0.0, egui::TextFormat { font_id: egui::FontId::proportional(13.0), color: p.text, ..Default::default() });
            job.append(&format!("+{}", f.additions), 10.0, egui::TextFormat { font_id: egui::FontId::proportional(12.0), color: p.ok, ..Default::default() });
            job.append(&format!("\u{2212}{}", f.deletions), 6.0, egui::TextFormat { font_id: egui::FontId::proportional(12.0), color: p.danger, ..Default::default() });
            job
        };
        let fkey = format!("{key}:{}", f.path);
        egui::CollapsingHeader::new(head).id_salt(("file", &fkey)).icon(crate::columns::chevron_icon).default_open(false).show(ui, |ui| {
            if let Some(n) = &f.note {
                ui.label(RichText::new(n).small().color(p.warn));
            }
            if f.patch.trim().is_empty() {
                if f.note.is_none() {
                    ui.label(RichText::new("No textual changes to show.").small().color(p.weak));
                }
            } else {
                diff_view(ui, p, &fkey, &f.patch, expanded);
            }
        });
    }
}

fn diff_view(ui: &mut egui::Ui, p: &Pal, key: &str, patch: &str, expanded: &mut HashSet<String>) {
    let lines: Vec<&str> = patch.lines().collect();
    let all_key = format!("all:{key}");
    let all = expanded.contains(&all_key);
    let shown = shown_lines(lines.len(), all);
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let (row_h, cw) = ui.fonts_mut(|f| (f.row_height(&font), f.glyph_width(&font, '0')));
    let cols = lines[..shown].iter().map(|l| l.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum::<usize>()).max().unwrap_or(0);
    let width = (cols as f32 * cw + 16.0).max(ui.available_width());
    egui::ScrollArea::both().id_salt(("diff", key)).max_height(420.0).auto_shrink([false, true]).show_rows(ui, row_h, shown, |ui, range| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for i in range {
            let line = lines[i];
            let (rect, _) = ui.allocate_exact_size(egui::vec2(width, row_h), egui::Sense::hover());
            let (bg, fg) = match classify(line) {
                DiffKind::Add => (Some(tint(p.ok, 38)), p.text),
                DiffKind::Del => (Some(tint(p.danger, 38)), p.text),
                DiffKind::Hunk => (Some(tint(p.accent, 20)), p.accent),
                DiffKind::Meta => (None, p.weak),
                DiffKind::Ctx => (None, p.text),
            };
            if let Some(bg) = bg {
                ui.painter().rect_filled(rect, 0.0, bg);
            }
            ui.painter().text(rect.left_center() + egui::vec2(6.0, 0.0), egui::Align2::LEFT_CENTER, line.replace('\t', "    "), font.clone(), fg);
        }
    });
    if lines.len() > DIFF_CAP {
        let label = if all { "Show first 2000 lines".to_string() } else { format!("Showing {} of {} lines. Show all", shown, lines.len()) };
        if quiet_button(ui, true, RichText::new(label).small().color(p.accent)).clicked() {
            if all {
                expanded.remove(&all_key);
            } else {
                expanded.insert(all_key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_checks_get_a_sentence_that_says_what_an_approval_does() {
        let mut rv = Review::default();
        assert_eq!(failed_checks(&rv, "GitHub"), None);
        rv.checks.failed = vec!["build".into()];
        assert_eq!(failed_checks(&rv, "GitHub").unwrap(), "The check \u{201c}build\u{201d} failed. Your approval does not skip a check: GitHub refuses the merge as long as a required check fails.");
        rv.checks.failed.push("lint".into());
        assert!(failed_checks(&rv, "GitHub").unwrap().starts_with("2 checks failed (build, lint). "));
    }

    #[test]
    fn diff_lines_are_classified() {
        assert_eq!(classify("+let x = 1;"), DiffKind::Add);
        assert_eq!(classify("-let x = 0;"), DiffKind::Del);
        assert_eq!(classify("@@ -1,3 +1,4 @@ fn main()"), DiffKind::Hunk);
        assert_eq!(classify("\\ No newline at end of file"), DiffKind::Meta);
        assert_eq!(classify(" context"), DiffKind::Ctx);
        assert_eq!(classify(""), DiffKind::Ctx);
        assert_eq!(classify("+++ looks like a header but is content"), DiffKind::Add);
        assert_eq!(classify("@not a hunk"), DiffKind::Ctx);
    }

    #[test]
    fn chips_say_good_news_and_problems() {
        let mut rv = Review { state: "OPEN".into(), base: "main".into(), ..Default::default() };
        rv.checks.passed = 983;
        assert_eq!(chips(&rv), [("983 checks pass".to_string(), Tone::Ok), ("Into main".to_string(), Tone::Plain)]);
        rv.checks.failed = vec!["test".into()];
        rv.draft = true;
        let c = chips(&rv);
        assert!(c.contains(&("Draft".to_string(), Tone::Warn)) && c.contains(&("1 check failed".to_string(), Tone::Warn)));
        assert!(!c.iter().any(|(t, _)| t.contains("pass")), "no good news next to a failure");
    }

    #[test]
    fn the_diff_is_capped_until_asked() {
        assert_eq!(shown_lines(10, false), 10);
        assert_eq!(shown_lines(5000, false), DIFF_CAP);
        assert_eq!(shown_lines(5000, true), 5000);
    }
}
