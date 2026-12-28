//! `mu inbox` and `mu respond`: what a call means, and the command help.
use super::render::{inbox_json, render_text};
use super::respond::{rework_ref, triage};
use super::{find, respond, Action, Inbox, Item, Real, Triage};
use crate::call::Call;
use crate::cmd;
use crate::refuse;
use crate::status::{self, Ctx};
use serde_json::Value;

fn fresh() -> Result<(Ctx, Inbox), String> {
    let ctx = status::load()?;
    let ib = crate::snapshot::snapshot(&ctx)?.inbox;
    Ok((ctx, ib))
}

/// `mu inbox`.
pub fn show(c: &cmd::Inbox, call: &Call) -> Result<Value, String> {
    let ctx = status::load()?;
    let readings = crate::snapshot::recent(&ctx, c.fresh);
    let mut ib = crate::snapshot::settled(&ctx, &readings)?.inbox;
    let not_yet = std::mem::take(&mut ib.reading);
    ib.unread.extend(not_yet.into_iter().map(|p| (p, "not read yet: its task system does not answer now".into())));
    let age = readings.age(&ctx);
    if !ib.unread.is_empty() {
        // the answer is printed, but it is not the whole inbox
        call.exit(1);
    }
    if !c.json {
        return Ok(Value::String(status::with_age(&render_text(&ib), &age)));
    }
    let mut out = inbox_json(&ib);
    out["read"] = age;
    Ok(out)
}

/// `mu respond`.
pub fn answer(o: &cmd::Respond) -> Result<Value, String> {
    let accept = o.accept;
    let others = answer_flags(o) || o.adopt || o.drop;
    if let Some(text) = &o.rework {
        if accept || o.all || others {
            return Err(refuse("--rework goes alone: mu respond <ref> --rework \"<text>\""));
        }
        let reference = o.reference.as_deref().filter(|_| o.text.is_none()).ok_or_else(|| refuse("send back with mu respond <ref> --rework \"<text>\""))?;
        let ctx = status::load()?;
        let data = crate::snapshot::gather()?;
        let items = crate::done::pending(crate::done::list(&data), &ctx.home)?;
        return rework_ref(&Real, &ctx, &items, reference, text);
    }
    if accept || o.all {
        // To-verify items: accepting is personal UI state only (state/dismissed.json), the same code as the app's Accept button
        if others {
            return Err(refuse("--accept goes alone: mu respond <ref> --accept, or mu respond --all --accept"));
        }
        let which = match (accept, o.all, o.reference.as_deref(), o.text.as_deref()) {
            (true, true, None, None) => None,
            (true, false, Some(r), None) => Some(r),
            _ => return Err(refuse("accept with mu respond <ref> --accept, or mu respond --all --accept")),
        };
        let ctx = status::load()?;
        let data = crate::snapshot::gather()?;
        let items = crate::done::pending(crate::done::list(&data), &ctx.home)?;
        return crate::done::dismiss(&ctx.home, ctx.by, &items, which);
    }
    let reference = o.reference.as_deref().ok_or_else(|| refuse("missing <ref> - see mu respond --help"))?;
    if o.adopt || o.drop {
        let t = triage_from(o)?;
        let (ctx, ib) = fresh()?;
        return triage(&Real, &ctx, &ib.other, reference, &t);
    }
    let action = action_from(o)?;
    // what waits before anything slow is read: the approval below is for that request only
    let waiting = crate::ledger::load(&status::find_home())?;
    let (ctx, ib) = fresh()?;
    let item = find(&ib.items, reference).ok().filter(|it| it.kind == super::Kind::PrReview);
    if let (Action::Approve { sha: Some(sha) }, Some(item)) = (&action, item) {
        // the same approval the desktop submits
        let asked = item.pr.as_deref().and_then(|spec| crate::ledger::merge_asked(&waiting, spec));
        return crate::exec::approve_reviewed(&ctx, item, sha, asked.as_deref());
    }
    respond(&Real, &ctx, &ib.items, reference, &resolve_cli(&ib.items, reference, action))
}

/// Any of the flags that answer a question or a PR.
fn answer_flags(o: &cmd::Respond) -> bool {
    o.approve || o.reject || o.comment.is_some() || o.sha.is_some()
}

/// --adopt alone, or --drop with an optional reason.
fn triage_from(o: &cmd::Respond) -> Result<Triage, String> {
    let others = answer_flags(o);
    match (o.adopt, o.drop, o.text.as_deref()) {
        (true, false, None) if !others => Ok(Triage::Adopt),
        (false, true, why) if !others => Ok(Triage::Drop(why.map(String::from))),
        _ => Err(refuse("adopt with mu respond <ref> --adopt, drop with mu respond <ref> --drop [reason] (nothing else on the line)")),
    }
}

/// Exactly one of: positional answer, --approve, --reject [text], --comment <text>.
fn action_from(o: &cmd::Respond) -> Result<Action, String> {
    let (approve, reject, comment, word) = (o.approve, o.reject, o.comment.as_deref(), o.text.as_deref());
    if o.sha.is_some() && !approve {
        return Err(refuse("--sha only goes with --approve"));
    }
    match (approve, reject, comment, word) {
        (true, false, None, None) => Ok(Action::Approve { sha: o.sha.clone() }),
        (false, true, None, w) => Ok(Action::Reject(w.map(String::from))),
        (false, false, Some(t), None) => Ok(Action::Comment(t.to_string())),
        (false, false, None, Some(w)) => Ok(Action::Answer { choice: None, text: Some(w.to_string()) }),
        _ => Err(refuse("give exactly one of: an answer (option key or text), --approve [--sha <sha40>], --reject [text], --comment <text> - see mu respond --help")),
    }
}

/// CLI answers are matched against the item's option keys: a key picks the option, anything else is free text.
pub fn resolve_cli(items: &[Item], reference: &str, a: Action) -> Action {
    match (&a, find(items, reference)) {
        (Action::Answer { text: Some(w), .. }, Ok(it)) if it.options.iter().any(|(k, _)| k.eq_ignore_ascii_case(w.trim())) => Action::Answer { choice: Some(w.trim().to_string()), text: None },
        _ => a,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::testkit::*;

    #[test]
    fn cli_actions() {
        let act = |a: &[&str]| action_from(&opts(a).unwrap().try_into().unwrap());
        assert_eq!(act(&["respond", "x", "B"]).unwrap(), Action::Answer { choice: None, text: Some("B".into()) });
        assert_eq!(act(&["respond", "x", "--approve", "--sha", SHA]).unwrap(), Action::Approve { sha: Some(SHA.into()) });
        assert_eq!(act(&["respond", "x", "--approve"]).unwrap(), Action::Approve { sha: None });
        assert_eq!(act(&["respond", "x", "--reject"]).unwrap(), Action::Reject(None));
        assert_eq!(act(&["respond", "x", "--reject", "no"]).unwrap(), Action::Reject(Some("no".into())));
        assert_eq!(act(&["respond", "x", "--comment", "hm"]).unwrap(), Action::Comment("hm".into()));
        for bad in
            [&["respond", "x"][..], &["respond", "x", "--approve", "--reject"], &["respond", "x", "--approve", "B"], &["respond", "x", "B", "--comment", "c"], &["respond", "x", "B", "--sha", SHA]]
        {
            assert!(act(bad).is_err_and(|e| e.starts_with('\u{2}')), "{bad:?}");
        }
        assert!(opts(&["respond", "x", "--bogus"]).is_err());
        assert!(opts(&["respond", "x", "a", "b"]).is_err(), "free text must be one quoted argument");
        assert!(opts(&["inbox", "--json"]).unwrap() == cmd::Request::Inbox(cmd::Inbox { fresh: false, json: true }));
        assert!(opts(&["inbox", "x"]).is_err());
    }

    #[test]
    fn cli_option_key_resolves() {
        let items = [q_item()];
        let a = resolve_cli(&items, "r1", Action::Answer { choice: None, text: Some(" b ".into()) });
        assert_eq!(a, Action::Answer { choice: Some("b".into()), text: None });
        let t = resolve_cli(&items, "r1", Action::Answer { choice: None, text: Some("later".into()) });
        assert_eq!(t, Action::Answer { choice: None, text: Some("later".into()) });
    }

    #[test]
    fn triage_flags() {
        let act = |a: &[&str]| triage_from(&opts(a).unwrap().try_into().unwrap());
        assert_eq!(act(&["respond", "x", "--adopt"]).unwrap(), Triage::Adopt);
        assert_eq!(act(&["respond", "x", "--drop", "why"]).unwrap(), Triage::Drop(Some("why".into())));
        assert!(act(&["respond", "x", "--adopt", "--drop"]).is_err() && act(&["respond", "x", "--adopt", "y"]).is_err() && act(&["respond", "x", "--drop", "--approve"]).is_err());
    }
}
