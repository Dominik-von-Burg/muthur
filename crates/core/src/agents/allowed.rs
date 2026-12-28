//! After the user's "Allow once" in the app: make sure the worker hears of it.
use super::*;

/// The newest registered worker of a task that has not ended.
fn worker_of(ctx: &Ctx, project_id: &str, id: &str) -> Result<Session, String> {
    sessions::load(&ctx.home)?
        .into_iter()
        .filter(|s| s.role == "worker" && s.project == project_id && s.task == id && !s.ended())
        .max_by(|a, b| a.started_at.cmp(&b.started_at))
        .ok_or_else(|| refuse(format!("No worker runs on {id} any more, so nobody was told.")))
}

/// After the user's "Allow once": make sure the worker hears of it. A running worker is told by its own hook
/// (`permit::wait`); a parked one has no hook running and is woken with the same notice. Ok(false): it runs and was not
/// told yet. The allowance stands either way.
pub fn tell_allowed(agents: &Agents, ctx: &Ctx, p: &crate::permit::Permit) -> Result<bool, String> {
    if crate::permit::told(&ctx.home, &p.id) {
        return Ok(true);
    }
    if p.prompt {
        return Err(refuse("The worker's prompt did not take the answer yet. If it stays, answer it in the worker's own terminal."));
    }
    let s = worker_of(ctx, &p.project, &p.task)?;
    let live = live_map(agents).map_err(|e| format!("cannot check for running workers: {e}"))?;
    if s.session_id != p.session_id || is_alive(&live, &s) || live_state(&live, &s) != "parked" {
        return Ok(false);
    }
    resume_with(agents, ctx, &p.project, &p.task, Some(&format!("MUTHUR resumed this session. {}", crate::permit::wake_text(p))))?;
    crate::permit::set_told(&ctx.home, &p.id, None)?;
    Ok(true)
}
