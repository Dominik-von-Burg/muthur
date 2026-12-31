//! `mu agent tell`: pass a message of the coordinator on to a running worker whose agent CLI takes it only from MUTHUR.
use super::*;
use crate::agent_cli::AgentError;

pub fn tell_with(agents: &Agents, ctx: &Ctx, project_id: &str, id: &str, text: &str) -> Result<Value, String> {
    project(ctx, project_id)?;
    let workers: Vec<Session> = sessions::load(&ctx.home)?.into_iter().filter(|s| s.role == "worker" && s.project == project_id && s.task == id && !s.ended()).collect();
    let live = live_map(agents).map_err(|e| format!("cannot check for running workers, nothing was sent: {e}"))?;
    let Some(s) = workers.iter().find(|s| is_alive(&live, s)) else {
        return Err(refuse(match workers.iter().find(|s| live_state(&live, s) == "parked") {
            Some(_) => format!("the worker of {id} is parked - {} wakes it and saves the note on the task", crate::guide::wake(project_id, id)),
            None => format!("no running worker for {project_id}:{id} - see mu agent list"),
        }));
    };
    let cli = agents.of(s)?;
    let short = live_of(&live, s).map_or(s.short_id.as_str(), |l| l.short_id.as_str());
    match cli.send(&SessionRef { session_id: &s.session_id, short_id: short }, &format!("{FROM_MU} {text}")) {
        Ok(()) => Ok(json!({"project": project_id, "task": id, "session_id": s.session_id, "accepted": true})),
        Err(AgentError::Unsupported(_)) => Err(refuse(format!("nothing was sent - {}", crate::guide::reach(cli)))),
        Err(AgentError::Refused(e) | AgentError::NothingChanged(e)) => Err(refuse(format!("nothing was sent: {e}"))),
        Err(AgentError::Failed(e)) => Err(format!("it is not known whether the message reached the worker of {id}: {e}. It was not sent again: look at what the worker does before you repeat it")),
    }
}
