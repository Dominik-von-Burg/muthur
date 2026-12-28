//! One operating system process, identified so that a reused pid is never taken for it. "Cannot tell" is an answer of
//! its own: who asks may not read it as "gone".
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;

#[cfg(any(test, not(windows)))]
#[path = "process/stat.rs"]
mod stat;
#[cfg(windows)]
#[path = "process/windows.rs"]
mod system;
#[cfg(not(windows))]
#[path = "process/linux.rs"]
mod system;

/// End the process and its descendants (no console window flashes).
pub use system::kill_tree;
use system::{parents, see, Job};

/// A process as it was seen running. `started`: its start as the system counts it, 0 when that could not be read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Process {
    pub pid: u32,
    pub started: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Liveness {
    Running,
    /// The operating system says so: no such process, it exited, or the pid belongs to a later one.
    Gone,
    Unknown,
}

/// What runs under a pid right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    Running(u64),
    /// It exists, but belongs to somebody this user may not ask about.
    Closed,
    Nothing,
    Unknown,
}

impl Process {
    /// The process that runs under `pid` now, None when there is none.
    pub fn of(pid: u32) -> Option<Process> {
        match see(pid) {
            Seen::Nothing => None,
            Seen::Running(started) => Some(Process { pid, started }),
            Seen::Closed | Seen::Unknown => Some(Process { pid, started: 0 }),
        }
    }

    pub fn liveness(&self) -> Liveness {
        judge(self.started, see(self.pid))
    }

    /// End it and everything it started. Only a process that is certainly the recorded one; look at `liveness` afterwards.
    pub fn kill(&self) {
        if self.liveness() == Liveness::Running {
            kill_tree(self.pid);
        }
    }
}

/// From now on the system counts what `root` starts as belonging to it (`comes_from`), also when the processes between them have
/// ended: Git Bash runs every command that way. Linux has no such family; there it is what stays in the terminal of `root` (`Job` in
/// `process/linux.rs`). One root at a time; its family is forgotten when this process ends.
pub fn follow(root: &Process) -> Result<(), String> {
    let mut family = FAMILY.lock().unwrap_or_else(|e| e.into_inner());
    *family = None;
    let job = Job::new()?;
    job.add(root.pid)?;
    // what it started before that, if anything
    let parents = parents();
    for &pid in parents.keys().filter(|pid| **pid != root.pid && descends(**pid, root, &parents, started)) {
        // one that ended meanwhile is no loss
        let _ = job.add(pid);
    }
    *family = Some((*root, job));
    Ok(())
}

/// `pid` ends when this process ends, however that happens, where the system can do that (`Job::end_all_when_closed`).
pub fn end_with_this_one(pid: u32) -> Result<(), String> {
    static OURS: Mutex<Option<Job>> = Mutex::new(None);
    let mut ours = OURS.lock().unwrap_or_else(|e| e.into_inner());
    if ours.is_none() {
        let job = Job::new()?;
        job.end_all_when_closed()?;
        *ours = Some(job);
    }
    ours.as_ref().expect("just set").add(pid)
}

/// Is `pid` the process `ancestor`, or did that one start it, directly or through others? False also when it cannot be told:
/// for a process that is not followed (`follow`), a parent that ended breaks the chain.
pub fn comes_from(pid: u32, ancestor: &Process) -> bool {
    let family = FAMILY.lock().unwrap_or_else(|e| e.into_inner());
    family.as_ref().is_some_and(|(root, job)| root == ancestor && root.started != 0 && job.has(pid)) || descends(pid, ancestor, &parents(), started)
}

static FAMILY: Mutex<Option<(Process, Job)>> = Mutex::new(None);

fn started(pid: u32) -> u64 {
    Process::of(pid).map_or(0, |p| p.started)
}

fn descends(pid: u32, ancestor: &Process, parents: &HashMap<u32, u32>, started: impl Fn(u32) -> u64) -> bool {
    let (mut pid, mut age) = (pid, started(pid));
    // as many steps as there are processes: ids that point at each other end too
    for _ in 0..=parents.len() {
        if age == 0 || ancestor.started == 0 {
            return false;
        }
        if pid == ancestor.pid {
            return age == ancestor.started;
        }
        let Some(&parent) = parents.get(&pid) else { return false };
        let parent_age = started(parent);
        if parent_age > age {
            return false;
        }
        (pid, age) = (parent, parent_age);
    }
    false
}

fn judge(recorded: u64, now: Seen) -> Liveness {
    match now {
        Seen::Nothing => Liveness::Gone,
        Seen::Unknown | Seen::Running(0) => Liveness::Unknown,
        _ if recorded == 0 => Liveness::Unknown,
        Seen::Running(started) if started == recorded => Liveness::Running,
        // the recorded process could be asked about; one that cannot is another user's
        Seen::Running(_) | Seen::Closed => Liveness::Gone,
    }
}

/// Whether a process with this id runs. When the system does not say, it counts as running, the safe answer. `tasklist` is no
/// substitute: on a busy machine it may leave a process out, and MUTHUR then stopped a worker that had just started.
pub fn runs(pid: u64) -> bool {
    u32::try_from(pid).is_ok_and(|p| !matches!(see(p), Seen::Nothing))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    /// A program that runs for a minute.
    fn long() -> std::process::Child {
        let (program, args) = if cfg!(windows) { ("ping", &["-n", "60", "127.0.0.1"][..]) } else { ("sleep", &["60"][..]) };
        Command::new(program).args(args).stdout(Stdio::null()).spawn().unwrap()
    }

    #[test]
    fn a_process_runs_until_it_ended() {
        assert!(runs(std::process::id().into()));
        assert!(runs(if cfg!(windows) { 4 } else { 1 }), "the system's own process, which may not be looked at");
        let (shell, run) = if cfg!(windows) { ("cmd", "/C") } else { ("sh", "-c") };
        let mut c = Command::new(shell).args([run, "exit 3"]).spawn().unwrap();
        c.wait().unwrap();
        // `c` still holds the process, so the id is not reused
        assert!(!runs(c.id().into()) && !runs(0) && !runs(u64::MAX));
    }

    #[test]
    fn unknown_is_never_gone_and_a_reused_pid_is() {
        for (recorded, now, want) in [
            (7, Seen::Running(7), Liveness::Running),
            (7, Seen::Running(8), Liveness::Gone),
            (7, Seen::Nothing, Liveness::Gone),
            (7, Seen::Closed, Liveness::Gone),
            (7, Seen::Unknown, Liveness::Unknown),
            (7, Seen::Running(0), Liveness::Unknown),
            (0, Seen::Running(8), Liveness::Unknown),
            (0, Seen::Closed, Liveness::Unknown),
            (0, Seen::Nothing, Liveness::Gone),
        ] {
            assert_eq!(judge(recorded, now), want, "{recorded} {now:?}");
        }
    }

    #[test]
    fn a_process_comes_from_its_ancestors_only() {
        // 1 > 2 > 3, 1 > 4; 5's parent id 6 belongs to a later process now; 7 and 8 name each other
        let parents = HashMap::from([(2, 1), (3, 2), (4, 1), (5, 6), (7, 8), (8, 7)]);
        let started = |pid: u32| match pid {
            6 => 60,
            7 | 8 => 9,
            9 => 0,
            p => u64::from(p) * 10,
        };
        let from = |pid, of, at| descends(pid, &Process { pid: of, started: at }, &parents, started);
        assert!(from(3, 1, 10) && from(3, 2, 20) && from(3, 3, 30));
        assert!(!from(3, 4, 40) && !from(1, 2, 20), "a sibling, a child");
        assert!(!from(3, 1, 9), "the id belongs to another process by now");
        assert!(!from(5, 6, 60), "started before its parent: the parent it had is gone");
        assert!(!from(7, 1, 10) && !from(9, 9, 0) && !from(3, 1, 0));
    }

    #[test]
    fn a_real_child_comes_from_this_process() {
        let me = Process::of(std::process::id()).unwrap();
        let mut child = long();
        assert!(comes_from(child.id(), &me) && comes_from(me.pid, &me));
        assert!(!comes_from(me.pid, &Process::of(child.id()).unwrap()));
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn a_real_process_runs_and_ends() {
        let me = Process::of(std::process::id()).unwrap();
        assert_eq!(me.liveness(), Liveness::Running);
        assert_eq!(Process { started: me.started + 1, ..me }.liveness(), Liveness::Gone);
        let mut child = long();
        let p = Process::of(child.id()).unwrap();
        // a pid that now belongs to another process is left alone
        Process { started: p.started + 1, ..p }.kill();
        assert_eq!(p.liveness(), Liveness::Running);
        p.kill();
        child.wait().unwrap();
        assert_eq!(p.liveness(), Liveness::Gone);
    }
}
