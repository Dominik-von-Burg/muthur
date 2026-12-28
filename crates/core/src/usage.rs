//! Token usage per session, added up from the session logs. What a log line looks like comes from the agent CLI
//! (`AgentCli::usage_in_line`); one without `Abilities::usage` is not counted. Ended sessions keep a snapshot in
//! state/usage.jsonl so the numbers survive transcript cleanup.
use crate::agent_cli::{AgentCli, MessageUsage};
use crate::cmd;
use crate::refuse;
use crate::sessions::{self, Session};
use crate::status::{self, lock, state_dir};
use crate::store;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const FILE: &str = "usage.jsonl";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write_5m: u64,
    pub cache_write_1h: u64,
    pub requests: u64,
}

impl Tokens {
    fn add(&mut self, o: &Tokens) {
        self.input += o.input;
        self.output += o.output;
        self.cache_read += o.cache_read;
        self.cache_write_5m += o.cache_write_5m;
        self.cache_write_1h += o.cache_write_1h;
        self.requests += o.requests;
    }

    /// Tokens processed: input + output + cache writes. Cache reads are left out (they re-read cached context).
    pub fn processed(&self) -> u64 {
        self.input + self.output + self.cache_write_5m + self.cache_write_1h
    }

    fn json(&self) -> Value {
        json!({"input": self.input, "output": self.output, "cache_read": self.cache_read, "cache_write_5m": self.cache_write_5m,
            "cache_write_1h": self.cache_write_1h, "requests": self.requests})
    }
}

type ByModel = BTreeMap<String, Tokens>;

#[derive(Clone, Debug, Default)]
pub struct Usage {
    pub by_model: ByModel,
    pub subagents: ByModel,
    pub duration_ms: i64,
    pub first_at: String,
    pub last_at: String,
    pub complete: bool,
}

impl Usage {
    /// Parent and subagent usage summed per model (the two never overlap).
    pub fn merged(&self) -> ByModel {
        let mut m = self.by_model.clone();
        for (k, v) in &self.subagents {
            m.entry(k.clone()).or_default().add(v);
        }
        m
    }

    /// Tokens processed (input + output + cache writes, no cache reads) over parent and subagents, all models.
    pub fn tokens(&self) -> u64 {
        self.merged().values().map(Tokens::processed).sum()
    }

    pub fn to_json(&self) -> Value {
        let conv = |m: &ByModel| Value::Object(m.iter().map(|(k, v)| (k.clone(), v.json())).collect());
        json!({"by_model": conv(&self.by_model), "subagents": conv(&self.subagents), "duration_ms": self.duration_ms,
            "first_at": self.first_at, "last_at": self.last_at, "complete": self.complete})
    }

    pub fn from_json(v: &Value) -> Usage {
        let conv = |m: &Value| -> ByModel {
            m.as_object()
                .into_iter()
                .flatten()
                .map(|(k, t)| {
                    let n = |f: &str| t[f].as_u64().unwrap_or(0);
                    (
                        k.clone(),
                        Tokens {
                            input: n("input"),
                            output: n("output"),
                            cache_read: n("cache_read"),
                            cache_write_5m: n("cache_write_5m"),
                            cache_write_1h: n("cache_write_1h"),
                            requests: n("requests"),
                        },
                    )
                })
                .collect()
        };
        Usage {
            by_model: conv(&v["by_model"]),
            subagents: conv(&v["subagents"]),
            duration_ms: v["duration_ms"].as_i64().unwrap_or(0),
            first_at: v["first_at"].as_str().unwrap_or("").into(),
            last_at: v["last_at"].as_str().unwrap_or("").into(),
            complete: v["complete"].as_bool().unwrap_or(false),
        }
    }
}

/// Does the CLI of `s` report usage? None: MUTHUR does not know that CLI.
fn reports_usage(s: &Session) -> Option<bool> {
    crate::adapters::agent(s.agent_id()).map(|a| a.abilities().usage)
}

/// The transcript of a registered session: the recorded path if it exists, else derived from worktree/cwd.
/// None when its CLI keeps none that can be counted.
fn transcript_of(s: &Session) -> Option<(&'static dyn AgentCli, PathBuf)> {
    let cli = crate::adapters::agent(s.agent_id()).filter(|a| a.abilities().usage)?;
    let rec = PathBuf::from(&s.transcript);
    if !s.transcript.is_empty() && rec.is_file() {
        return Some((cli, rec));
    }
    [&s.worktree, &s.cwd].into_iter().filter(|c| !c.is_empty()).filter_map(|c| cli.log_path(c, &s.session_id)).find(|p| p.is_file()).map(|p| (cli, p))
}

fn ms_between(a: &str, b: &str) -> i64 {
    match (a.parse::<jiff::Timestamp>(), b.parse::<jiff::Timestamp>()) {
        (Ok(a), Ok(b)) => b.as_millisecond() - a.as_millisecond(),
        _ => 0,
    }
}

struct File1 {
    by_model: ByModel,
    first: String,
    last: String,
    clean: bool,
}

/// Follows one log file as the CLI appends to it: each `poll` reads only the new bytes, so the app can count
/// tokens as they arrive instead of re-reading the whole file. Same counting as `session_usage` (tokens processed,
/// deduped by message id, the last entry of a message wins). A half-written last line waits for the next poll.
struct Tail {
    cli: &'static dyn AgentCli,
    path: PathBuf,
    offset: u64,
    partial: Vec<u8>,
    msgs: HashMap<String, u64>,
    lines: u64,
    total: u64,
}

impl Tail {
    fn new(cli: &'static dyn AgentCli, path: PathBuf) -> Tail {
        Tail { cli, path, offset: 0, partial: vec![], msgs: HashMap::new(), lines: 0, total: 0 }
    }

    /// Tokens processed so far, after reading what was appended since the last call. A missing file counts as empty;
    /// a file that shrank (rewritten) is read again from the start.
    fn poll(&mut self) -> u64 {
        use std::io::{Read, Seek, SeekFrom};
        let Ok(mut f) = std::fs::File::open(&self.path) else { return self.total };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        if len < self.offset {
            *self = Tail::new(self.cli, std::mem::take(&mut self.path));
        }
        if len == self.offset || f.seek(SeekFrom::Start(self.offset)).is_err() {
            return self.total;
        }
        let mut buf = vec![];
        if f.take(len - self.offset).read_to_end(&mut buf).is_err() {
            return self.total;
        }
        self.offset += buf.len() as u64;
        let mut data = std::mem::take(&mut self.partial);
        data.extend_from_slice(&buf);
        let complete = data.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        self.partial = data.split_off(complete);
        for line in data.split(|b| *b == b'\n') {
            self.lines += 1;
            let Some(MessageUsage { id, tokens, .. }) = self.cli.usage_in_line(&String::from_utf8_lossy(line)).and_then(|l| l.usage) else { continue };
            let key = id.unwrap_or_else(|| format!("line-{}", self.lines));
            let n = tokens.processed();
            let old = self.msgs.insert(key, n).unwrap_or(0);
            self.total = (self.total + n).saturating_sub(old);
        }
        self.total
    }
}

/// The live token count of one session: its log and those of its subagents.
#[derive(Default)]
pub struct Follow {
    log: PathBuf,
    tails: Vec<Tail>,
}

impl Follow {
    /// Tokens processed so far, None without a log. `look`: search for new subagent logs too (they appear while a session
    /// runs).
    pub fn poll(&mut self, s: &Session, look: bool) -> Option<u64> {
        let (cli, log) = transcript_of(s)?;
        if self.log != log {
            *self = Follow { log, tails: vec![] };
        }
        if look || self.tails.is_empty() {
            for f in cli.usage_logs(&self.log) {
                if !self.tails.iter().any(|t| t.path == f) {
                    self.tails.push(Tail::new(cli, f));
                }
            }
        }
        Some(self.tails.iter_mut().map(Tail::poll).sum())
    }
}

/// Is there anything to count for `s`? Not when its CLI reports no usage.
pub fn available(s: &Session) -> bool {
    reports_usage(s) != Some(false)
}

/// Tokens processed per session from the snapshots of ended sessions (state/usage.jsonl), for sessions whose
/// transcript is gone.
pub fn snapshot_tokens(home: &Path) -> HashMap<String, u64> {
    HashMap::clone(&tokens(&state_dir(home).join(FILE)))
}

/// The same from memory: the file is read once, later snapshots are added as they are made.
fn tokens(path: &Path) -> Arc<HashMap<String, u64>> {
    let read = || Ok(records(path).iter().filter_map(|v| Some((v["session_id"].as_str()?.to_string(), Usage::from_json(&v["usage"]).tokens()))).collect::<HashMap<_, _>>());
    store::get(path, read).unwrap_or_default()
}

/// One log file: messages deduped by id (the last entry's usage wins).
fn read_file(cli: &dyn AgentCli, path: &Path) -> Result<File1, String> {
    let text = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(&text);
    let mut msgs: HashMap<String, (String, Tokens)> = HashMap::new();
    let (mut first, mut last, mut clean) = (String::new(), String::new(), true);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    for (n, line) in lines.iter().enumerate() {
        let Some(l) = cli.usage_in_line(line) else {
            clean &= n + 1 == lines.len(); // a half-written last line of a live transcript is fine
            continue;
        };
        if !l.at.is_empty() {
            if first.is_empty() || l.at < first {
                first = l.at.clone();
            }
            if l.at > last {
                last = l.at;
            }
        }
        let Some(MessageUsage { id, model, tokens }) = l.usage else { continue };
        msgs.insert(id.unwrap_or_else(|| format!("line-{n}")), (model, tokens));
    }
    let mut by_model = ByModel::new();
    for (model, t) in msgs.into_values() {
        by_model.entry(model).or_default().add(&t);
    }
    Ok(File1 { by_model, first, last, clean })
}

/// Usage of one session: its log plus those of its subagents.
fn session_usage(cli: &dyn AgentCli, path: &Path) -> Result<Usage, String> {
    let main = read_file(cli, path)?;
    let mut u = Usage { by_model: main.by_model, first_at: main.first, last_at: main.last, complete: main.clean, ..Default::default() };
    for p in cli.usage_logs(path).iter().filter(|p| *p != path) {
        match read_file(cli, p) {
            Ok(f) => {
                u.complete &= f.clean;
                for (m, t) in f.by_model {
                    u.subagents.entry(m).or_default().add(&t);
                }
                if u.first_at.is_empty() || (!f.first.is_empty() && f.first < u.first_at) {
                    u.first_at = f.first;
                }
                if f.last > u.last_at {
                    u.last_at = f.last;
                }
            }
            Err(_) => u.complete = false,
        }
    }
    u.duration_ms = ms_between(&u.first_at, &u.last_at);
    Ok(u)
}

/// The history: every snapshot, oldest first. A session's last one counts.
fn records(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// The last snapshot of each session, for who asks about the history.
fn snapshots(home: &Path) -> Vec<Value> {
    store::flush(std::time::Duration::from_secs(2));
    let mut all = records(&state_dir(home).join(FILE));
    all.reverse();
    let mut seen = std::collections::HashSet::new();
    all.retain(|v| seen.insert(v["session_id"].as_str().unwrap_or("").to_string()));
    all.reverse();
    all
}

/// Add the final usage of `s` to state/usage.jsonl. A missing transcript keeps an existing snapshot and is an error
/// otherwise. Nothing to do for a CLI that reports no usage.
pub fn snapshot_session(home: &Path, s: &Session) -> Result<(), String> {
    if !available(s) {
        return Ok(());
    }
    let (cli, path) = transcript_of(s).ok_or_else(|| format!("transcript of session {} not found - no usage snapshot", s.session_id))?;
    let u = session_usage(cli, &path)?;
    let line = json!({"session_id": s.session_id, "project": s.project, "task": s.task, "role": s.role, "name": s.name,
        "snapshot_at": jiff::Timestamp::now().to_string(), "usage": u.to_json()});
    let dir = state_dir(home);
    let _l = lock(&dir, "usage")?;
    let file = dir.join(FILE);
    let mut held = HashMap::clone(&tokens(&file));
    held.insert(s.session_id.clone(), u.tokens());
    store::hold(&file, held);
    store::append(&file, &line.to_string());
    Ok(())
}

/// One session's usage: (usage, source live|snapshot, complete). Ended sessions re-read their transcript when it
/// still exists, else use the snapshot.
fn usage_of(snaps: &[Value], s: &Session) -> Option<(Usage, &'static str)> {
    if let Some(u) = transcript_of(s).and_then(|(cli, p)| session_usage(cli, &p).ok()) {
        return Some((u, if s.ended() { "transcript" } else { "live" }));
    }
    snaps.iter().find(|v| v["session_id"] == s.session_id.as_str()).map(|v| (Usage::from_json(&v["usage"]), "snapshot"))
}

fn fmt_n(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn table(rows: &ByModel, extra: &str) -> String {
    let mut out = format!("{:<28} {:>14} {:>12} {:>16} {:>14}\n", "model", "input", "output", "cache read", "cache write");
    for (m, t) in rows {
        out += &format!("{:<28} {:>14} {:>12} {:>16} {:>14}\n", m, fmt_n(t.input), fmt_n(t.output), fmt_n(t.cache_read), fmt_n(t.cache_write_5m + t.cache_write_1h));
    }
    out + extra
}

fn usage_cmd(home: &Path, c: &cmd::Usage) -> Result<Value, String> {
    if c.limits {
        return Ok(Value::String(crate::limits::text(home, jiff::Timestamp::now().as_second()) + "\n"));
    }
    let task = match &c.task {
        Some(t) => Some(
            t.split_once(':')
                .filter(|(p, i)| !p.is_empty() && !i.is_empty())
                .map(|(p, i)| (p.to_string(), i.to_string()))
                .ok_or_else(|| refuse("--task must look like <project>:<id> - e.g. web-dashboard:web-12"))?,
        ),
        None => None,
    };
    let mu_only = c.mu;
    if mu_only && task.is_some() {
        return Err(refuse("use either --task or --mu, not both"));
    }
    let snaps = snapshots(home);
    let mut reg = sessions::load(home)?;
    reg.retain(|s| {
        if mu_only {
            s.role == crate::sessions::COORDINATOR
        } else if let Some((p, i)) = &task {
            s.project == *p && s.task == *i
        } else {
            true
        }
    });
    let (mut total, mut rows, mut missing) = (ByModel::new(), vec![], false);
    let mut silent: BTreeMap<&str, usize> = BTreeMap::new();
    for s in &reg {
        let got = usage_of(&snaps, s);
        let (complete, source) = match &got {
            Some((u, src)) => (u.complete, *src),
            None if !available(s) => (false, "not available"),
            None => (false, "missing"),
        };
        if source == "not available" {
            *silent.entry(crate::adapters::agent(s.agent_id()).map_or("its agent CLI", |a| a.name())).or_default() += 1;
        } else {
            missing |= !complete;
        }
        if let Some((u, _)) = &got {
            for (m, t) in u.merged() {
                total.entry(m).or_default().add(&t);
            }
        }
        rows.push(json!({"session_id": s.session_id, "project": s.project, "task": s.task, "role": s.role, "state": s.state, "source": source, "complete": complete}));
    }
    let scope = if mu_only { "mu".to_string() } else { task.as_ref().map_or("all".to_string(), |(p, i)| format!("{p}:{i}")) };
    if c.json {
        let by_model: serde_json::Map<String, Value> = total.iter().map(|(k, v)| (k.clone(), v.json())).collect();
        return Ok(json!({"scope": scope, "sessions": rows, "by_model": by_model, "incomplete": missing || !silent.is_empty()}));
    }
    let mut extra = format!("{} session(s), scope {scope}.\n", reg.len());
    for (name, n) in &silent {
        extra += &format!("NOT COUNTED: {n} session(s) on {name}, which reports no token usage.\n");
    }
    if missing {
        extra += "INCOMPLETE: a transcript was missing or unreadable, so these numbers are a lower bound.\n";
    }
    Ok(Value::String(table(&total, &extra)))
}

pub fn run(c: &cmd::Usage) -> Result<Value, String> {
    usage_cmd(&status::find_home(), c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processed_tokens_leave_out_cache_reads() {
        let t = Tokens { input: 10, output: 5, cache_read: 1000, cache_write_5m: 3, cache_write_1h: 2, requests: 1 };
        assert_eq!(t.processed(), 20);
        let mut u = Usage::default();
        u.by_model.insert("a".into(), t.clone());
        u.subagents.insert("b".into(), t);
        assert_eq!(u.tokens(), 40);
    }

    fn claude() -> &'static dyn AgentCli {
        crate::adapters::default_agent()
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mu-usage-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&d).ok();
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn line(id: &str, model: &str, out: u64, ts: &str) -> String {
        format!(
            r#"{{"type":"assistant","timestamp":"{ts}","message":{{"id":"{id}","model":"{model}","usage":{{"input_tokens":10,"output_tokens":{out},"cache_read_input_tokens":100,"cache_creation_input_tokens":50,"cache_creation":{{"ephemeral_5m_input_tokens":30,"ephemeral_1h_input_tokens":20}}}}}}}}"#
        )
    }

    /// Manual check on a real transcript: MU_REAL_TRANSCRIPT=<file> cargo test real_transcript -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_transcript() {
        let Some(p) = std::env::var_os("MU_REAL_TRANSCRIPT") else {
            return;
        };
        let u = session_usage(claude(), Path::new(&p)).unwrap();
        println!("{}", serde_json::to_string_pretty(&u.to_json()).unwrap());
    }

    #[test]
    fn dedupe_and_subagents() {
        let d = tmp("dedupe");
        let main = d.join("s1.jsonl");
        let text = [
            line("m1", "claude-opus-5-5", 5, "2026-12-16T10:00:00Z"),
            line("m1", "claude-opus-5-5", 40, "2026-12-16T10:00:05Z"), // streamed duplicate: last wins
            line("m2", "claude-opus-5-5", 10, "2026-12-16T10:01:00Z"),
            r#"{"type":"api-request","timestamp":"2026-12-16T10:02:00Z"}"#.to_string(),
            line("m3", "mystery-model", 7, "2026-12-16T10:03:00Z"),
            line("m4", "<synthetic>", 7, "2026-12-16T10:03:00Z"),
        ]
        .join("\n");
        std::fs::write(&main, text).unwrap();
        std::fs::create_dir_all(d.join("s1").join("subagents")).unwrap();
        std::fs::write(d.join("s1").join("subagents").join("agent-a.jsonl"), line("x1", "claude-sonnet-5-5", 1000, "2026-12-16T10:04:00Z")).unwrap();
        let u = session_usage(claude(), &main).unwrap();
        let o = &u.by_model["claude-opus-5-5"];
        assert_eq!((o.requests, o.output, o.input, o.cache_read, o.cache_write_5m, o.cache_write_1h), (2, 50, 20, 200, 60, 40));
        assert_eq!(u.subagents["claude-sonnet-5-5"].output, 1000);
        assert!(!u.by_model.contains_key("<synthetic>"));
        assert_eq!(u.by_model["mystery-model"].output, 7);
        assert!(u.complete);
        assert_eq!(u.duration_ms, 4 * 60 * 1000);
        // 2 opus + 1 unknown + 1 subagent message: input + output + 50 cache writes each
        assert_eq!(u.tokens(), (20 + 50 + 100) + (10 + 7 + 50) + (10 + 1000 + 50));
        assert!(u.merged().contains_key("claude-sonnet-5-5"));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn the_tail_counts_only_what_was_appended() {
        use std::io::Write;
        let d = tmp("tail");
        let p = d.join("live.jsonl");
        let mut tail = Tail::new(claude(), p.clone());
        assert_eq!(tail.poll(), 0, "no file yet");
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&p).unwrap();
        // one turn: 10 in + 5 out + 50 cache writes = 65 (cache reads left out)
        writeln!(f, "{}", line("m1", "claude-opus-5-5", 5, "2026-12-16T10:00:00Z")).unwrap();
        assert_eq!(tail.poll(), 65);
        assert_eq!(tail.poll(), 65, "nothing new");
        // the same message again with more output replaces it; a half-written line waits
        let second = line("m2", "claude-opus-5-5", 20, "2026-12-16T10:00:02Z");
        write!(f, "{}\n{}", line("m1", "claude-opus-5-5", 9, "2026-12-16T10:00:01Z"), &second[..30]).unwrap();
        f.flush().unwrap();
        assert_eq!(tail.poll(), 69);
        writeln!(f, "{}", &second[30..]).unwrap();
        assert_eq!(tail.poll(), 69 + 80);
        assert_eq!(tail.poll(), session_usage(claude(), &p).unwrap().tokens(), "same count as a full read");
        // rewritten shorter: counted again from the start
        std::fs::write(&p, format!("{}\n", line("x", "claude-opus-5-5", 1, "2026-12-16T10:00:00Z"))).unwrap();
        assert_eq!(tail.poll(), 61);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_session_is_followed_with_its_subagents() {
        let d = tmp("follow");
        let p = d.join("s1.jsonl");
        std::fs::write(&p, line("a", "claude-opus-5-5", 5, "2026-12-16T10:00:00Z") + "\n").unwrap();
        let s = Session { session_id: "s1".into(), transcript: p.to_string_lossy().into(), ..Default::default() };
        let mut f = Follow::default();
        assert_eq!(f.poll(&s, false), Some(65));
        std::fs::create_dir_all(d.join("s1/subagents")).unwrap();
        std::fs::write(d.join("s1/subagents/agent-a.jsonl"), line("b", "claude-opus-5-5", 5, "2026-12-16T10:00:00Z") + "\n").unwrap();
        assert_eq!((f.poll(&s, false), f.poll(&s, true), f.poll(&s, false)), (Some(65), Some(130), Some(130)));
        assert_eq!(Follow::default().poll(&Session { session_id: "none".into(), ..Default::default() }, true), None);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn broken_line_marks_incomplete() {
        let d = tmp("broken");
        let p = d.join("s.jsonl");
        std::fs::write(&p, format!("{}\nnot json\n{}", line("a", "claude-opus-5-5", 1, "2026-12-16T10:00:00Z"), line("b", "claude-opus-5-5", 1, "2026-12-16T10:00:01Z"))).unwrap();
        assert!(!session_usage(claude(), &p).unwrap().complete);
        std::fs::write(&p, format!("{}\n{{\"half", line("a", "claude-opus-5-5", 1, "2026-12-16T10:00:00Z"))).unwrap();
        assert!(session_usage(claude(), &p).unwrap().complete);
        assert!(session_usage(claude(), &d.join("missing.jsonl")).is_err());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn snapshot_is_idempotent_and_roundtrips() {
        let d = tmp("snap");
        let p = d.join("sid1.jsonl");
        std::fs::write(&p, line("a", "claude-opus-5-5", 9, "2026-12-16T10:00:00Z")).unwrap();
        let s = Session { session_id: "sid1".into(), role: "worker".into(), project: "p".into(), task: "p-1".into(), transcript: p.to_string_lossy().into(), ..Default::default() };
        std::fs::write(&p, line("a", "claude-opus-5-5", 9, "2026-12-16T10:00:00Z")).unwrap();
        let state = d.join("state");
        std::fs::create_dir_all(&state).unwrap();
        // state_dir honours MU_STATE_DIR; with it unset the state folder is <home>/state
        if std::env::var("MU_STATE_DIR").is_ok_and(|v| !v.is_empty()) {
            return;
        }
        snapshot_session(&d, &s).unwrap();
        std::fs::write(&p, format!("{}\n{}", line("a", "claude-opus-5-5", 9, "2026-12-16T10:00:00Z"), line("b", "claude-opus-5-5", 9, "2026-12-16T10:00:01Z"))).unwrap();
        snapshot_session(&d, &s).unwrap();
        let snaps = snapshots(&d);
        assert_eq!(snaps.len(), 1);
        let u = Usage::from_json(&snaps[0]["usage"]);
        assert_eq!(u.by_model["claude-opus-5-5"].requests, 2);
        std::fs::remove_dir_all(&d).ok();
    }

    /// Records written while MUTHUR still estimated costs carry `cost_usd` and `unpriced`: their tokens count as before.
    #[test]
    fn records_with_the_old_price_fields_are_still_read() {
        let d = tmp("old");
        std::fs::create_dir_all(d.join("state")).unwrap();
        if std::env::var("MU_STATE_DIR").is_ok_and(|v| !v.is_empty()) {
            return;
        }
        let old = r#"{"session_id":"s1","role":"worker","usage":{"by_model":{"m":{"input":10,"output":5,"cache_read":100,"cache_write_5m":3,"cache_write_1h":2,"requests":1,"cost_usd":0.5}},"subagents":{"n":{"input":1,"output":1,"cost_usd":null}},"complete":true,"unpriced":["n"],"cost_usd":0.5}}"#;
        std::fs::write(d.join("state").join(FILE), format!("{old}\n")).unwrap();
        assert_eq!(snapshot_tokens(&d)["s1"], 22);
        let s = Session { session_id: "s1".into(), ..Default::default() };
        let (u, source) = usage_of(&snapshots(&d), &s).unwrap();
        assert_eq!((source, u.complete, u.by_model["m"].cache_read, u.tokens()), ("snapshot", true, 100, 22));
        std::fs::remove_dir_all(&d).ok();
    }
}
