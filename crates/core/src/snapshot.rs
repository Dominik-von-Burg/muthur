//! Shared task/inbox snapshot for the native desktop and CLI.
use crate::agents::Agents;
use crate::cmd::Status;
use crate::inbox::{self, Inbox};
use crate::status::{self, Ctx, Readings};
use jiff::{Timestamp, ToSpan};
use serde_json::Value;

/// Recently closed window for the desktop and CLI inbox.
const RECENT_DAYS: i64 = 30;

fn window() -> Result<Status, String> {
    let since = Timestamp::now().checked_sub((RECENT_DAYS * 86400).seconds()).map_err(|e| e.to_string())?;
    Ok(Status { days: Some("0".into()), since: Some(since.to_string()), ..Default::default() })
}

/// The data of `mu status` for all projects, with a recent-closed window instead of the briefing one.
pub fn gather() -> Result<Value, String> {
    status::run_in(&status::load()?, &window()?)
}

/// Status data plus the inbox built from it (PRs from MUTHUR's reported PR view).
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    pub data: Value,
    pub inbox: Inbox,
}

impl Snapshot {
    /// From what was read outside and MUTHUR's own state as it is now. Asks no program and changes nothing.
    pub fn of(ctx: &Ctx, readings: &Readings) -> Result<Snapshot, String> {
        let data = status::put_together(ctx, &window()?, readings)?;
        let mut inbox = inbox::build(&data, &crate::ledger::load(&ctx.home)?, &ctx.cfg);
        inbox::drop_dismissed(&mut inbox, &ctx.home);
        Ok(Snapshot { data, inbox })
    }

    /// The tasks of these projects read now, without their workers: what a response of the user is checked against. A slow or
    /// broken project that it is not about holds nothing up.
    pub fn of_projects(ctx: &Ctx, ids: &[&str]) -> Result<Snapshot, String> {
        let projects: Vec<&Value> = status::projects(ctx).into_iter().filter(|p| p["id"].as_str().is_some_and(|id| ids.contains(&id))).collect();
        Snapshot::of(ctx, &status::read(ctx, &projects, None))
    }
}

impl Snapshot {
    /// As the window shows it: joined with the requests, and without provider data of a pull request, which is the window's
    /// own. `old`: what showed before, for the titles of a project that cannot be read.
    pub fn present(&mut self, ctx: &Ctx, old: Option<&Snapshot>) -> Result<(), String> {
        crate::ledger::join(&mut self.inbox, &ctx.home)?;
        self.inbox.check_files(&ctx.home);
        crate::desktop::identity_only(&mut self.inbox);
        self.inbox.warnings.extend(crate::store::failures(&ctx.home));
        for (id, data) in self.data["projects"].as_object_mut().into_iter().flatten() {
            if let Some(error) = data["due"]["error"].as_str() {
                self.inbox.warnings.push(format!("{id} recurring duties: {error}"));
            }
            if let Some(old) = old.filter(|_| !data["error"].is_null()) {
                crate::desktop::preserve_titles(data, &old.data, id);
            }
        }
        Ok(())
    }
}

/// Every project and the sessions, for what only shows them (`status::recent`).
pub fn recent(ctx: &Ctx, fresh: bool) -> Readings {
    status::recent(ctx, &status::projects(ctx), Some(&Agents::in_use(&ctx.home, &ctx.cfg)), fresh)
}

/// The data of `mu status` with the window of `gather`, from these readings.
pub fn data_of(ctx: &Ctx, readings: &Readings) -> Result<Value, String> {
    status::put_together(ctx, &window()?, readings)
}

/// Everything read now, and the requests brought in line with it.
pub fn snapshot(ctx: &Ctx) -> Result<Snapshot, String> {
    settled(ctx, &status::read(ctx, &status::projects(ctx), Some(&Agents::in_use(&ctx.home, &ctx.cfg))))
}

/// The snapshot of these readings, and the requests brought in line with it.
pub fn settled(ctx: &Ctx, readings: &Readings) -> Result<Snapshot, String> {
    let mut s = Snapshot::of(ctx, readings)?;
    let all: Vec<String> = status::projects(ctx).iter().filter_map(|p| p["id"].as_str().map(String::from)).collect();
    crate::ledger::settle(&s.inbox, ctx, &all)?;
    crate::ledger::join(&mut s.inbox, &ctx.home)?;
    s.inbox.check_files(&ctx.home);
    Ok(s)
}
