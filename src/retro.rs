//! `horch retro`: what a run cost, read from what horch and the agents already recorded.
//!
//! Off until `horch retro on`: a person who never asks for it pays nothing and nothing new is
//! read. When on, retro reads the run's state and, for each agent session, the token counts in
//! that agent's own session file on this machine. It reads numbers only, never the text of a
//! conversation. While on, horch also appends one line to `events.jsonl` for what its state
//! does not keep: a message typed to an agent, a refused command, the fixed text it printed.

use super::*;

#[derive(Serialize, Clone, Copy, Default, PartialEq, Debug)]
struct Usage {
    /// Input tokens that were not read from cache.
    new_in: u64,
    cached: u64,
    out: u64,
}

impl Usage {
    fn add(&mut self, o: Usage) {
        self.new_in += o.new_in;
        self.cached += o.cached;
        self.out += o.out;
    }
    fn total(self) -> u64 {
        self.new_in + self.cached + self.out
    }
}

/// The model calls a session made and the context each one read: input, cache read and cache
/// write together.
#[derive(Serialize, Debug, PartialEq)]
struct Calls {
    count: usize,
    first: u64,
    median: u64,
    last: u64,
}

impl Calls {
    fn of(contexts: &[u64]) -> Option<Calls> {
        let mut sorted = contexts.to_vec();
        Some(Calls {
            count: contexts.len(),
            first: *contexts.first()?,
            median: median(&mut sorted),
            last: *contexts.last()?,
        })
    }
}

#[derive(Serialize)]
struct Row {
    task: String,
    kind: String,
    model: Option<String>,
    account: Option<String>,
    machine: String,
    status: &'static str,
    attempts: usize,
    seconds: i64,
    usage: Option<Usage>,
    questions: usize,
    escalations: usize,
    /// Escalations the heartbeat raised for a screen that stopped changing.
    stalls: usize,
}

/// What `events.jsonl` holds for the run and its sub-runs.
#[derive(Serialize, Default)]
struct Events {
    wakes: usize,
    wake_bytes: u64,
    deliveries: usize,
    nudges: usize,
    refused: usize,
    preambles: usize,
    /// Preamble bytes without the task specs: the text horch adds to every worker.
    preamble_bytes: u64,
    guide_reads: usize,
    guide_bytes: u64,
}

#[derive(Serialize)]
struct Retro {
    run: String,
    objective: String,
    closed: bool,
    seconds: i64,
    tasks: Vec<Row>,
    workers: Usage,
    coordinator: Option<Usage>,
    coordinator_calls: Option<Calls>,
    leftovers: BTreeMap<String, usize>,
    /// None when nothing was recorded while the run was open.
    events: Option<Events>,
    /// What `hwt retro --json` and `hacc retro --json` recorded while the run was open.
    hwt: Vec<serde_json::Value>,
    hacc: Vec<serde_json::Value>,
}

fn switch() -> PathBuf {
    cfg().state.join("retro")
}

pub fn on() -> bool {
    switch().exists()
}

fn record() -> PathBuf {
    cfg().state.join("events.jsonl")
}

const CAP: u64 = 5 * 1024 * 1024;

/// Appends one line to the record while retro is on. Never fails the command.
pub fn event(what: &str, mut fields: serde_json::Value) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if !on() {
        return;
    }
    fields["at"] = ((nanos() / 1_000_000_000) as u64).into();
    fields["ev"] = what.into();
    let path = record();
    if fs::metadata(&path).is_ok_and(|m| m.len() > CAP)
        && let Ok(old) = fs::read(&path)
    {
        let half = &old[old.len() / 2..];
        let start = half.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1);
        let tmp = path.with_extension("jsonl.tmp");
        if fs::write(&tmp, &half[start..]).is_ok() {
            let _ = fs::set_permissions(&tmp, std::os::unix::fs::PermissionsExt::from_mode(0o600));
            let _ = fs::rename(&tmp, &path);
        }
    }
    if let Ok(mut f) = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(&path)
    {
        let _ = f.write_all(format!("{fields}\n").as_bytes());
    }
}

/// The recorded lines between two times.
fn recorded(from: i64, to: i64) -> Vec<serde_json::Value> {
    fs::read_to_string(record())
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|e| (from..=to).contains(&e["at"].as_i64().unwrap_or(0)))
        .collect()
}

/// What another tool recorded between two times, through its own `retro --json`. Empty when the
/// tool is missing, too old to know `retro`, or has its record off.
fn tool(name: &str, from: i64, to: i64) -> Vec<serde_json::Value> {
    let cmd = login_cmd(
        "",
        &format!("exec {name} retro --json --since {from} --until {}", to + 1),
    );
    run_bounded(cmd, Duration::from_secs(5))
        .filter(Out::ok)
        .and_then(|o| serde_json::from_str::<serde_json::Value>(&o.stdout).ok())
        .and_then(|mut v| v["events"].as_array_mut().map(std::mem::take))
        .unwrap_or_default()
}

fn u(v: &serde_json::Value, k: &str) -> u64 {
    v.get(k).and_then(|x| x.as_u64()).unwrap_or(0)
}

/// Unix time of a UTC stamp such as `2026-12-08T07:44:58.123Z`.
fn utc_epoch(ts: &str) -> Option<i64> {
    let p: Vec<i32> = ts
        .get(..19)?
        .split(['-', 'T', ':'])
        .map(|x| x.parse().ok())
        .collect::<Option<_>>()?;
    let [y, mo, d, h, mi, s] = p[..] else {
        return None;
    };
    // SAFETY: tm is fully initialised before timegm reads it.
    let t = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        tm.tm_year = y - 1900;
        tm.tm_mon = mo - 1;
        tm.tm_mday = d;
        tm.tm_hour = h;
        tm.tm_min = mi;
        tm.tm_sec = s;
        libc::timegm(&mut tm)
    };
    (t != -1).then_some(t as i64)
}

fn home(var: &str, default: &str) -> PathBuf {
    expand(
        &std::env::var(var)
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| default.into()),
    )
}

/// The session file an agent keeps for `session`, if this machine has it.
fn session_file(kind: &str, session: &str) -> Option<PathBuf> {
    // A session id is a uuid; anything else must not reach a path.
    if session.is_empty()
        || !session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return None;
    }
    if kind == "codex" {
        let mut dirs = vec![home("CODEX_HOME", "~/.codex").join("sessions")];
        while let Some(d) = dirs.pop() {
            for f in ls(&d) {
                let p = d.join(&f);
                if p.is_dir() {
                    dirs.push(p);
                } else if f.ends_with(&format!("{session}.jsonl")) {
                    return Some(p);
                }
            }
        }
        return None;
    }
    let projects = home("CLAUDE_CONFIG_DIR", "~/.claude").join("projects");
    ls(&projects)
        .into_iter()
        .map(|d| projects.join(d).join(format!("{session}.jsonl")))
        .find(|p| p.is_file())
}

/// Tokens a session used between two Unix times, from its agent's session file, and the context
/// each of its model calls read, in order.
fn usage(kind: &str, session: &str, from: i64, to: i64) -> Option<(Usage, Vec<u64>)> {
    let text = fs::read_to_string(session_file(kind, session)?).ok()?;
    let lines = text
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok());
    let at = |v: &serde_json::Value| {
        v.get("timestamp")
            .and_then(|t| t.as_str())
            .and_then(utc_epoch)
    };
    if kind == "codex" {
        // Codex records running totals: the window's use is the last total in it less the last
        // total before it.
        let (mut before, mut last, mut contexts) = (Usage::default(), None, Vec::new());
        for v in lines {
            let Some(t) = json_at(&v, &["payload", "info", "total_token_usage"]) else {
                continue;
            };
            let cached = u(t, "cached_input_tokens");
            let total = Usage {
                new_in: u(t, "input_tokens").saturating_sub(cached),
                cached,
                out: u(t, "output_tokens"),
            };
            match at(&v) {
                Some(ts) if ts < from => before = total,
                Some(ts) if ts > to => break,
                // Codex repeats a total when nothing new was called.
                _ if last == Some(total) || (last.is_none() && before == total) => {}
                _ => {
                    let call = json_at(&v, &["payload", "info", "last_token_usage"]);
                    contexts.extend(call.map(|c| u(c, "input_tokens")));
                    last = Some(total);
                }
            }
        }
        return last.map(|l| {
            let used = Usage {
                new_in: l.new_in.saturating_sub(before.new_in),
                cached: l.cached.saturating_sub(before.cached),
                out: l.out.saturating_sub(before.out),
            };
            (used, contexts)
        });
    }
    // Claude Code writes one line per content block of a reply, each with the reply's usage:
    // count each reply once, by its id.
    let (mut replies, mut contexts) = (BTreeMap::<String, Usage>::new(), Vec::new());
    for v in lines {
        if at(&v).is_some_and(|ts| ts < from || ts > to) {
            continue;
        }
        let (Some(id), Some(us)) = (
            json_at(&v, &["message", "id"]).and_then(|i| i.as_str()),
            json_at(&v, &["message", "usage"]),
        ) else {
            continue;
        };
        let reply = Usage {
            new_in: u(us, "input_tokens") + u(us, "cache_creation_input_tokens"),
            cached: u(us, "cache_read_input_tokens"),
            out: u(us, "output_tokens"),
        };
        if replies.insert(id.into(), reply).is_none() {
            contexts.push(reply.new_in + reply.cached);
        }
    }
    (!replies.is_empty()).then(|| {
        let mut sum = Usage::default();
        replies.values().for_each(|r| sum.add(*r));
        (sum, contexts)
    })
}

fn now_epoch() -> i64 {
    survey::epoch(&now()).unwrap_or(0)
}

/// One row per task of the run and of the sub-runs below it, a sub-run's tasks named after the
/// task that coordinates them. Returns the latest time anything in them ended.
fn rows(d: &RunDir, m: &Run, out: &mut Vec<Row>, runs: &mut Vec<String>) -> i64 {
    runs.push(m.id.clone());
    let mut mail: BTreeMap<(String, String), usize> = BTreeMap::new();
    for dir in ["mail/new", "mail/cur"] {
        let dir = d.0.join(dir);
        for f in ls(&dir) {
            if let Some(l) = rj::<Mail>(&dir.join(f)) {
                if l.typ == "escalation" && l.from == "heartbeat" {
                    *mail.entry((l.task.clone(), "stall".into())).or_default() += 1;
                }
                *mail.entry((l.task, l.typ)).or_default() += 1;
            }
        }
    }
    let mut end = 0;
    for t in d.tasks() {
        let (mut seconds, mut used, mut measured) = (0, Usage::default(), false);
        for a in &t.attempts {
            let from = survey::epoch(&a.started).unwrap_or(0);
            let to = a
                .ended
                .as_deref()
                .and_then(survey::epoch)
                .unwrap_or_else(now_epoch);
            seconds += (to - from).max(0);
            end = end.max(to);
            let here = a.machine.is_empty();
            if let Some(us) = a
                .session
                .as_deref()
                .filter(|_| here)
                .and_then(|s| usage(&a.kind, s, from, to))
                .map(|(us, _)| us)
            {
                used.add(us);
                measured = true;
            }
        }
        let last = t.attempts.last();
        let count = |typ: &str| {
            mail.get(&(t.id.clone(), typ.to_string()))
                .copied()
                .unwrap_or(0)
        };
        out.push(Row {
            task: sidebar::name(m, &t.id),
            kind: last.map(|a| a.kind.clone()).unwrap_or_default(),
            model: last.and_then(|a| a.choice.model.clone()),
            account: last.and_then(|a| a.account.clone()),
            machine: last
                .map(|a| survey::machine_or_host(&a.machine))
                .unwrap_or_default(),
            status: t.status.as_str(),
            attempts: t.attempts.len(),
            seconds,
            usage: measured.then_some(used),
            questions: count("question"),
            escalations: count("escalation"),
            stalls: count("stall"),
        });
        // The task's sub-runs, closed ones too: child_runs lists only the open.
        for r in ls(&cfg().runs) {
            let c = RunDir(cfg().runs.join(&r));
            if let Some(cm) = rj::<Run>(&c.0.join("run.json"))
                && cm
                    .parent
                    .as_ref()
                    .is_some_and(|p| p.run == m.id && p.task == t.id)
            {
                end = end.max(rows(&c, &cm, out, runs));
            }
        }
    }
    end
}

fn build(d: &RunDir) -> Retro {
    let m = d.meta();
    let (mut tasks, mut runs) = (Vec::new(), Vec::new());
    let end = rows(d, &m, &mut tasks, &mut runs);
    let start = survey::epoch(&m.created).unwrap_or(0);
    let end = if m.closed && end > 0 {
        end
    } else {
        now_epoch()
    };
    let mut workers = Usage::default();
    tasks
        .iter()
        .filter_map(|r| r.usage)
        .for_each(|x| workers.add(x));
    // A coordinator's session often began before the run and goes on after it: count only what
    // it used while the run was open. A sub-run's coordinator is a worker, counted as its task.
    let (coordinator, contexts) = m
        .lead_session
        .as_deref()
        .filter(|_| m.parent.is_none() && m.lead_machine.is_empty())
        .and_then(|s| {
            ["claude", "codex"]
                .iter()
                .find_map(|k| usage(k, s, start, end))
        })
        .unzip();
    let mut leftovers = BTreeMap::new();
    let left: Vec<serde_json::Value> = rj(&d.0.join("leftovers.json")).unwrap_or_default();
    for l in &left {
        let key = format!(
            "{} {}",
            l.get("what").and_then(|x| x.as_str()).unwrap_or("?"),
            l.get("why").and_then(|x| x.as_str()).unwrap_or("?")
        );
        *leftovers.entry(key).or_default() += 1;
    }
    // Reading the last report removes its checkout, and close follows: the record runs on past
    // the last attempt, until close last wrote the run.
    let end = fs::metadata(d.0.join("run.json"))
        .and_then(|f| f.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(end, |t| end.max(t.as_secs() as i64));
    // A refused command and a guide read name no run: count those made while this one was open.
    let lines: Vec<_> = recorded(start, end)
        .into_iter()
        .filter(|e| {
            e["run"]
                .as_str()
                .is_none_or(|r| runs.iter().any(|x| x == r))
        })
        .collect();
    let mut ev = Events::default();
    for e in &lines {
        let bytes = e["bytes"].as_u64().unwrap_or(0);
        match e["ev"].as_str().unwrap_or_default() {
            "wake" => (ev.wakes, ev.wake_bytes) = (ev.wakes + 1, ev.wake_bytes + bytes),
            "deliver" => ev.deliveries += 1,
            "nudge" => ev.nudges += 1,
            "refused" => ev.refused += 1,
            "preamble" => {
                (ev.preambles, ev.preamble_bytes) = (ev.preambles + 1, ev.preamble_bytes + bytes)
            }
            "guide" => {
                (ev.guide_reads, ev.guide_bytes) = (ev.guide_reads + 1, ev.guide_bytes + bytes)
            }
            _ => {}
        }
    }
    // horch names a worktree after its task and the run's tag, so the tag picks this run's.
    let tags: Vec<String> = runs
        .iter()
        .filter_map(|r| r.rsplit('-').next().map(|t| format!("-{t}")))
        .collect();
    let hwt = tool("hwt", start, end)
        .into_iter()
        .filter(|e| {
            e["worktree"]
                .as_str()
                .is_none_or(|w| tags.iter().any(|t| w.ends_with(t.as_str())))
        })
        .collect();
    let used = |e: &serde_json::Value| {
        tasks
            .iter()
            .any(|t| e["kind"] == t.kind.as_str() && e["account"].as_str() == t.account.as_deref())
    };
    let hacc = tool("hacc", start, end).into_iter().filter(used).collect();
    Retro {
        run: m.id,
        objective: m.objective,
        closed: m.closed,
        seconds: (end - start).max(0),
        tasks,
        workers,
        coordinator,
        coordinator_calls: contexts.as_deref().and_then(Calls::of),
        leftovers,
        events: (!lines.is_empty()).then_some(ev),
        hwt,
        hacc,
    }
}

fn ms(v: u64) -> String {
    match v {
        0..1000 => format!("{v}ms"),
        1000..60_000 => format!("{:.1}s", v as f64 / 1000.0),
        _ => span((v / 1000) as i64),
    }
}

fn median(v: &mut [u64]) -> u64 {
    v.sort_unstable();
    v.get(v.len() / 2).copied().unwrap_or(0)
}

/// "new ×12 (median 3.1s, max 41s) · rm ×12 · setup wait median 30s · kept: dirty ×1"
fn hwt_line(events: &[serde_json::Value]) -> String {
    let mut times: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
    let (mut setup, mut kept, mut nonzero) = (Vec::new(), BTreeMap::<&str, u64>::new(), 0);
    for e in events {
        times
            .entry(e["cmd"].as_str().unwrap_or("?"))
            .or_default()
            .push(e["ms"].as_u64().unwrap_or(0));
        nonzero += usize::from(e["exit"] != 0);
        setup.extend(e["setup_ms"].as_u64());
        for (code, n) in e["kept"].as_object().into_iter().flatten() {
            *kept.entry(code).or_default() += n.as_u64().unwrap_or(0);
        }
    }
    let mut parts: Vec<String> = times
        .into_iter()
        .map(|(cmd, mut v)| {
            let max = v.iter().copied().max().unwrap_or(0);
            format!(
                "{cmd} ×{} (median {}, max {})",
                v.len(),
                ms(median(&mut v)),
                ms(max)
            )
        })
        .collect();
    if !setup.is_empty() {
        let max = setup.iter().copied().max().unwrap_or(0);
        parts.push(format!(
            "setup wait median {}, max {}",
            ms(median(&mut setup)),
            ms(max)
        ));
    }
    if nonzero > 0 {
        parts.push(format!("{nonzero} non-zero exit(s)"));
    }
    if !kept.is_empty() {
        let k: Vec<String> = kept.iter().map(|(c, n)| format!("{c} ×{n}")).collect();
        parts.push(format!("kept: {}", k.join(", ")));
    }
    parts.join(" · ")
}

/// "claude work ×7 (wk 12% -> 31%) · 1 failed usage read(s) · 1 refused switch(es)"
fn hacc_line(events: &[serde_json::Value]) -> String {
    // Per account: starts, then the fullest window as first read and as last read.
    #[derive(Default)]
    struct Account {
        starts: usize,
        first: Option<(String, u64)>,
        last: Option<u64>,
    }
    let mut by: BTreeMap<String, Account> = BTreeMap::new();
    let (mut failed_reads, mut refused) = (0, 0);
    for e in events {
        let name = format!(
            "{} {}",
            e["kind"].as_str().unwrap_or("?"),
            e["account"].as_str().unwrap_or("?")
        );
        let row = by.entry(name).or_default();
        let ok = e["result"] == "ok";
        match e["cmd"].as_str() {
            Some("read") => failed_reads += usize::from(!ok),
            _ if ok => row.starts += 1,
            _ => refused += 1,
        }
        if let (Some(w), Some(p)) = (e["window"].as_str(), e["pct"].as_f64().map(|p| p as u64)) {
            row.first.get_or_insert((w.to_string(), p));
            row.last = Some(p);
        }
    }
    let mut parts: Vec<String> = by
        .into_iter()
        .map(|(name, a)| {
            let full = match (a.first, a.last) {
                (Some((w, a)), Some(b)) if a != b => format!(" ({w} {a}% -> {b}%)"),
                (Some((w, a)), _) => format!(" ({w} {a}%)"),
                _ => String::new(),
            };
            format!("{name} ×{}{full}", a.starts)
        })
        .collect();
    if failed_reads > 0 {
        parts.push(format!("{failed_reads} failed usage read(s)"));
    }
    if refused > 0 {
        parts.push(format!("{refused} refused switch(es)"));
    }
    parts.join(" · ")
}

fn span(s: i64) -> String {
    match s {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s => format!("{}h {}m", s / 3600, s % 3600 / 60),
    }
}

fn count(n: u64) -> String {
    match n {
        n if n < 1_000 => n.to_string(),
        n if n < 1_000_000 => format!("{}k", n / 1_000),
        n => format!("{:.1}M", n as f64 / 1e6),
    }
}

fn cells(us: Option<Usage>) -> String {
    match us {
        Some(x) => format!(
            "{:>7} {:>7} {:>6}",
            count(x.new_in),
            count(x.cached),
            count(x.out)
        ),
        None => format!("{:>7} {:>7} {:>6}", "?", "?", "?"),
    }
}

/// The facts a reader would otherwise have to work out from the table, largest first. horch
/// names them and judges nothing.
fn notable(r: &Retro) -> Vec<String> {
    let mut v = Vec::new();
    if let Some(t) = r.tasks.iter().max_by_key(|t| t.seconds)
        && r.tasks.len() > 1
    {
        let all: i64 = r.tasks.iter().map(|t| t.seconds).sum();
        v.push(format!(
            "longest task: {} took {} of {} worked",
            t.task,
            span(t.seconds),
            span(all)
        ));
    }
    if let Some(t) = r
        .tasks
        .iter()
        .filter(|t| t.usage.is_some())
        .max_by_key(|t| t.usage.map(Usage::total))
        && r.workers.total() > 0
        && r.tasks.len() > 1
    {
        v.push(format!(
            "most tokens: {} used {}% of the workers' total",
            t.task,
            t.usage.map(Usage::total).unwrap_or(0) * 100 / r.workers.total()
        ));
    }
    if let Some(c) = r.coordinator
        && c.total() + r.workers.total() > 0
    {
        v.push(format!(
            "the coordinator used {}% of the run's tokens",
            c.total() * 100 / (c.total() + r.workers.total())
        ));
    }
    if let Some(c) = &r.coordinator_calls {
        v.push(format!(
            "the coordinator made {} call(s): the first read {} tokens, the last {} (median {})",
            c.count,
            count(c.first),
            count(c.last),
            count(c.median)
        ));
    }
    let again: Vec<&str> = r
        .tasks
        .iter()
        .filter(|t| t.attempts > 1)
        .map(|t| t.task.as_str())
        .collect();
    if !again.is_empty() {
        v.push(format!("started more than once: {}", again.join(", ")));
    }
    let unmeasured = r
        .tasks
        .iter()
        .filter(|t| t.usage.is_none() && t.attempts > 0)
        .count();
    if unmeasured > 0 {
        v.push(format!(
            "{unmeasured} task(s) have no token record on this machine"
        ));
    }
    v
}

fn render(r: &Retro, all: bool) -> String {
    const SHOWN: usize = 10;
    let mut by: BTreeMap<&str, usize> = BTreeMap::new();
    r.tasks
        .iter()
        .for_each(|t| *by.entry(t.status).or_default() += 1);
    let by: Vec<String> = by.iter().map(|(s, n)| format!("{n} {s}")).collect();
    let mut out = format!(
        "{}  {}\n{}{} · {} task(s) ({}) · {} attempt(s)\n",
        r.run,
        r.objective,
        span(r.seconds),
        if r.closed { "" } else { " so far" },
        r.tasks.len(),
        by.join(", "),
        r.tasks.iter().map(|t| t.attempts).sum::<usize>()
    );
    let width = r
        .tasks
        .iter()
        .map(|t| t.task.chars().count())
        .max()
        .unwrap_or(0)
        .clamp(11, 32);
    out += &format!(
        "\n  {:width$}  {:6} {:18} {:>7} {:>7} {:>7} {:>6}  asks\n",
        "task", "agent", "model", "time", "new-in", "cached", "out"
    );
    let mut order: Vec<&Row> = r.tasks.iter().collect();
    if !all && order.len() > SHOWN {
        order.sort_by_key(|t| std::cmp::Reverse(t.seconds));
        order.truncate(SHOWN);
    }
    for t in &order {
        out += &format!(
            "  {:width$}  {:6} {:18} {:>7} {}  {}\n",
            t.task,
            t.kind,
            t.model.as_deref().unwrap_or("-"),
            span(t.seconds),
            cells(t.usage),
            t.questions + t.escalations
        );
    }
    if order.len() < r.tasks.len() {
        out += &format!("  ... {} more (--all)\n", r.tasks.len() - order.len());
    }
    let worked: i64 = r.tasks.iter().map(|t| t.seconds).sum();
    out += &format!(
        "  {:width$}  {:6} {:18} {:>7} {}\n",
        "workers",
        "",
        "",
        span(worked),
        cells(Some(r.workers))
    );
    out += &format!(
        "  {:width$}  {:6} {:18} {:>7} {}\n",
        "coordinator",
        "",
        "",
        "",
        cells(r.coordinator)
    );
    let facts = notable(r);
    if !facts.is_empty() {
        out += "\nnotable\n";
        facts.iter().for_each(|f| out += &format!("  {f}\n"));
    }
    let n = |f: &dyn Fn(&Row) -> bool| r.tasks.iter().filter(|t| f(t)).count();
    let stalls: usize = r.tasks.iter().map(|t| t.stalls).sum();
    out += &format!(
        "\nfriction\n  horch  {} question(s) · {} escalation(s){} · {} failed · {} cancelled\n",
        r.tasks.iter().map(|t| t.questions).sum::<usize>(),
        r.tasks.iter().map(|t| t.escalations).sum::<usize>(),
        if stalls > 0 {
            format!(" ({stalls} for a stalled screen)")
        } else {
            String::new()
        },
        n(&|t| t.status == "failed"),
        n(&|t| t.status == "cancelled"),
    );
    if let Some(e) = &r.events {
        out += &format!(
            "         {} coordinator wake-up(s) ({} bytes typed) · {} message(s) to workers · {} turn(s) ended without a report · {} refused command(s)\n",
            e.wakes,
            count(e.wake_bytes),
            e.deliveries,
            e.nudges,
            e.refused
        );
        out += &format!(
            "         fixed text: {} preamble(s), {} bytes besides the specs · guide read {} time(s), {} bytes\n",
            e.preambles,
            count(e.preamble_bytes),
            e.guide_reads,
            count(e.guide_bytes)
        );
    }
    if !r.hwt.is_empty() {
        out += &format!("  hwt    {}\n", hwt_line(&r.hwt));
    }
    if !r.hacc.is_empty() {
        out += &format!("  hacc   {}\n", hacc_line(&r.hacc));
    }
    if !r.leftovers.is_empty() {
        let left: Vec<String> = r
            .leftovers
            .iter()
            .map(|(k, n)| format!("{n} {k}"))
            .collect();
        out += &format!("  left at close: {}\n", left.join(" · "));
    }
    let mut accounts: BTreeMap<String, usize> = BTreeMap::new();
    for t in &r.tasks {
        if let Some(a) = &t.account {
            *accounts.entry(format!("{} {a}", t.kind)).or_default() += t.attempts;
        }
    }
    if !accounts.is_empty() {
        let v: Vec<String> = accounts.iter().map(|(a, n)| format!("{a} ×{n}")).collect();
        out += &format!("  accounts: {}\n", v.join(" · "));
    }
    out
}

/// horch retro [on|off] [--run R] [--all] [--json]
pub fn cmd_retro(mut a: Args) {
    let (all, json) = (a.flag("--all"), a.flag("--json"));
    let run = a.opt("--run");
    match a.text().as_str() {
        "on" => {
            fs::write(switch(), "").unwrap_or_else(|e| die(&format!("retro on: {e}")));
            println!(
                "retro is on for this machine: horch retro reads each run's state and the token counts in the agents' own session files here. It reads no conversation text and sends nothing anywhere. horch retro off turns it off."
            );
        }
        "off" => {
            let _ = fs::remove_file(switch());
            println!("retro is off");
        }
        "" if !on() => println!(
            "retro is off. horch retro on turns it on for this machine: it then reads each run's state and the token counts in the agents' own session files here, never conversation text."
        ),
        "" => {
            let r = build(&RunDir::open(&current_run(run)));
            if json {
                println!("{}", serde_json::to_string_pretty(&r).unwrap());
            } else {
                print!("{}", render(&r, all));
            }
        }
        other => die(&format!("retro: unknown argument '{other}' (on, off)")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_stamps_parse() {
        assert_eq!(utc_epoch("1970-01-02T00:00:01.500Z"), Some(86401));
        assert_eq!(utc_epoch("nonsense"), None);
    }

    #[test]
    fn numbers_stay_short() {
        assert_eq!(count(999), "999");
        assert_eq!(count(206_400), "206k");
        assert_eq!(count(47_025_969), "47.0M");
        assert_eq!(span(59), "59s");
        assert_eq!(span(11_520), "3h 12m");
    }
}
