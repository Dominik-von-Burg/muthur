//! What Linux says about processes: `/proc`.
use super::{stat, Seen};
use rustix::process::{kill_process, Pid, Signal};
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::OnceLock;

fn boot() -> Option<&'static str> {
    static BOOT: OnceLock<Option<String>> = OnceLock::new();
    BOOT.get_or_init(|| std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()).as_deref().map(str::trim)
}

pub fn see(pid: u32) -> Seen {
    if pid == 0 {
        return Seen::Nothing;
    }
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(line) => match stat::parse(&line) {
            Some(s) if s.over => Seen::Nothing,
            Some(s) => Seen::Running(boot().map_or(0, |b| stat::since(b, s.started))),
            None => Seen::Unknown,
        },
        Err(e) if e.kind() == ErrorKind::PermissionDenied => Seen::Closed,
        // ESRCH: it ended while its file was open. Without /proc nothing can be told
        Err(e) if (e.kind() == ErrorKind::NotFound || e.raw_os_error() == Some(3)) && Path::new("/proc/self/stat").exists() => Seen::Nothing,
        Err(_) => Seen::Unknown,
    }
}

fn all() -> HashMap<u32, stat::Stat> {
    let pids = std::fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok());
    pids.filter_map(|pid| Some((pid, stat::parse(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)?))).collect()
}

/// The parent of every process that runs now.
pub fn parents() -> HashMap<u32, u32> {
    all().into_iter().map(|(pid, s)| (pid, s.parent)).collect()
}

/// The programs of one terminal: the session that its first program leads. A program stays in it when the one that started it has
/// ended, unless it begins a session of its own. What did that is found by its parents, as long as those run.
pub struct Job(OnceLock<u32>);

impl Job {
    pub fn new() -> Result<Job, String> {
        Ok(Job(OnceLock::new()))
    }

    /// The first one leads. The others need no adding.
    pub fn add(&self, pid: u32) -> Result<(), String> {
        self.0.get_or_init(|| pid);
        Ok(())
    }

    /// Not here: a program runs on when the one that started it was killed.
    pub fn end_all_when_closed(&self) -> Result<(), String> {
        Ok(())
    }

    pub fn has(&self, pid: u32) -> bool {
        let session = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok().and_then(|l| stat::parse(&l)).map(|s| s.session);
        session.is_some() && session.as_ref() == self.0.get()
    }
}

/// `root`, everything it started, and what still runs in its terminal. Each one is stopped before its children are looked up, so
/// that none is started unseen.
pub fn kill_tree(root: u32) {
    let signal = |pid: u32, s: Signal| Pid::from_raw(pid as i32).is_some_and(|p| kill_process(p, s).is_ok());
    let me = std::process::id();
    if root <= 1 || root == me || !signal(root, Signal::STOP) {
        return;
    }
    let mut tree = HashSet::from([root]);
    loop {
        let more: Vec<u32> = all().into_iter().filter(|(pid, s)| *pid != me && !tree.contains(pid) && (tree.contains(&s.parent) || s.session == root)).map(|(pid, _)| pid).collect();
        if more.is_empty() {
            break;
        }
        for pid in more {
            signal(pid, Signal::STOP);
            tree.insert(pid);
        }
    }
    for pid in tree {
        signal(pid, Signal::KILL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::{Liveness, Process};
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    #[test]
    fn ending_a_process_ends_what_it_started() {
        let mut shell = Command::new("sh").args(["-c", "sleep 60 & echo $!; wait"]).stdout(Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(shell.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let child = Process::of(line.trim().parse().unwrap()).unwrap();
        assert_eq!(child.liveness(), Liveness::Running);
        kill_tree(shell.id());
        shell.wait().unwrap();
        let t = std::time::Instant::now();
        while child.liveness() != Liveness::Gone {
            assert!(t.elapsed().as_secs() < 10, "{child:?}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}
