//! horch: a thin lead/worker orchestration layer for coding agents on herdr.
//!
//! All state is plain files under $HORCH_STATE (default ~/.local/state/horch):
//!
//!   runs/<run>/run.json            objective, lead_pane, tag, depth, parent{run,task}, grants, closed, slot, team, lead_workspace
//!   runs/<run>/tasks/<id>.json     status, deps, failures, attempts[], seen_working, child("host:run")
//!   runs/<run>/tasks/<id>.spec.md  the spec handed to the worker
//!   runs/<run>/mail/{new,cur}      the lead's mailbox (maildir style)
//!   runs/<run>/outbox/<id>/        messages for a worker, delivered when it is idle
//!   remote/{runs,panes}/           on a worker machine: which machine leads this run/pane

// std's print macros panic when the reader is gone, which aborts a command midway. These drop
// what cannot be written and go on. SIGPIPE stays ignored, as Rust sets it, so a child that exits
// before reading what run() writes to its stdin is an error to report, not this process's death.
macro_rules! print {
    ($($t:tt)*) => {{ let _ = std::io::Write::write_fmt(&mut std::io::stdout(), format_args!($($t)*)); }};
}
macro_rules! println {
    () => { print!("\n") };
    ($($t:tt)*) => { print!("{}\n", format_args!($($t)*)) };
}
macro_rules! eprint {
    ($($t:tt)*) => {{ let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!($($t)*)); }};
}
macro_rules! eprintln {
    () => { eprint!("\n") };
    ($($t:tt)*) => { eprint!("{}\n", format_args!($($t)*)) };
}

mod accounts;
mod cleanup;
mod composer;
mod guide;
mod heartbeat;
mod lead;
mod models;
mod next;
mod preflight;
mod retro;
mod sidebar;
mod survey;
mod trust;
mod workspaces;

use cleanup::{Kept, Why};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::hash::{BuildHasher, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio, exit};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const BREAKER: u32 = 3;
const CANCEL_NOTICE_FILE: &str = "cancel.md";
const CANCEL_NOTICE: &str = "[horch] Your coordinator cancelled this task. Stop working on it, stop any background commands you started, and do not run horch commands for it.";
const PLUGIN_ID: &str = "ppw.horch";
/// How long after start the hook may still learn a worker's herdr session.
const SESSION_WINDOW_SECS: i64 = 600;
/// Failed deliveries to an idle worker before the lead hears of it.
const UNDELIVERED: u32 = 3;

// ---------- configuration ----------

struct Cfg {
    state: PathBuf,
    runs: PathBuf,
    remote: PathBuf,
    herdr: String,
    me: PathBuf,
    max_depth: u32,
    max_active: usize,
    /// This machine's name as other machines reach it over ssh (and as its herdr machine label).
    host: String,
    worktree_cmd: String,
    /// Extra exports for commands run on another machine over ssh, e.g. "GH_CONFIG_DIR=~/.config/gh-work".
    remote_env: String,
    /// Days a closed run with nothing left keeps its state; 0 keeps it forever.
    prune_days: u32,
}

fn cfg() -> &'static Cfg {
    static CFG: OnceLock<Cfg> = OnceLock::new();
    CFG.get_or_init(|| {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let state = expand(&env("HORCH_STATE").unwrap_or_else(|| "~/.local/state/horch".into()));
        let num = |k: &str, d: u32| {
            env(k)
                .map(|v| {
                    v.parse()
                        .unwrap_or_else(|_| die(&format!("{k} must be a number")))
                })
                .unwrap_or(d)
        };
        Cfg {
            runs: state.join("runs"),
            remote: state.join("remote"),
            state,
            herdr: env("HERDR_BIN_PATH").unwrap_or_else(|| "herdr".into()),
            me: std::env::current_exe()
                .and_then(fs::canonicalize)
                .unwrap_or_else(|_| "horch".into()),
            max_depth: num("HORCH_MAX_DEPTH", 3),
            max_active: num("HORCH_MAX_ACTIVE", 4) as usize,
            host: env("HORCH_HOST").unwrap_or_else(short_hostname),
            worktree_cmd: env("HORCH_WORKTREE_CMD").unwrap_or_default(),
            remote_env: env("HORCH_REMOTE_ENV").unwrap_or_default(),
            prune_days: num("HORCH_PRUNE_DAYS", 14),
        }
    })
}

fn expand(p: &str) -> PathBuf {
    match (p.strip_prefix("~"), std::env::var("HOME")) {
        (Some(rest), Ok(home)) if rest.is_empty() || rest.starts_with('/') => {
            PathBuf::from(home + rest)
        }
        _ => PathBuf::from(p),
    }
}

fn short_hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: buf is a valid writable buffer of the given length.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc != 0 {
        return "localhost".into();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let name = String::from_utf8_lossy(&buf[..end]);
    name.split('.').next().unwrap_or("localhost").to_string()
}

/// The command this process runs, for the retro record.
static COMMAND: OnceLock<String> = OnceLock::new();

fn die(msg: &str) -> ! {
    eprintln!("horch: {msg}");
    let line: String = msg
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(160)
        .collect();
    retro::event(
        "refused",
        serde_json::json!({"cmd": COMMAND.get(), "msg": line}),
    );
    exit(1)
}

fn strftime(fmt: &str) -> String {
    // SAFETY: localtime_r writes into tm; strftime writes at most buf.len() bytes into buf.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        let mut buf = [0u8; 64];
        let cfmt = std::ffi::CString::new(fmt).unwrap();
        let n = libc::strftime(
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            cfmt.as_ptr(),
            &tm,
        );
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }
}

fn now() -> String {
    strftime("%Y-%m-%dT%H:%M:%S")
}

fn nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn random_tag() -> String {
    const ALPHA: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let n = std::hash::RandomState::new().build_hasher().finish() as usize;
    (0..3)
        .map(|i| ALPHA[(n >> (i * 8)) % ALPHA.len()] as char)
        .collect()
}

fn valid_task_id(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some('a'..='z'))
        && s.len() <= 28
        && cs.all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_' | '-'))
}

// ---------- domain ----------

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
enum Status {
    Pending,
    Ready,
    Running,
    Waiting,
    Managing,
    Completed,
    Failed,
    Cancelled,
}

impl Status {
    /// Counts against HORCH_MAX_ACTIVE.
    fn active(self) -> bool {
        matches!(self, Status::Running | Status::Waiting | Status::Managing)
    }
    fn settled(self) -> bool {
        matches!(self, Status::Completed | Status::Failed | Status::Cancelled)
    }
    /// Not yet settled and already eligible to run: blocks a sub-lead from reporting.
    fn open(self) -> bool {
        self.active() || self == Status::Ready
    }
    fn as_str(self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::Ready => "ready",
            Status::Running => "running",
            Status::Waiting => "waiting",
            Status::Managing => "managing",
            Status::Completed => "completed",
            Status::Failed => "failed",
            Status::Cancelled => "cancelled",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
struct Parent {
    run: String,
    task: String,
}

fn untagged() -> String {
    "x".into()
}

#[derive(Serialize, Deserialize)]
struct Run {
    id: String,
    objective: String,
    lead_pane: String,
    #[serde(default)]
    lead_machine: String,
    /// Suffix of worker agent names; runs from before tags existed read as "x".
    #[serde(default = "untagged")]
    tag: String,
    #[serde(default)]
    depth: u32,
    #[serde(default)]
    parent: Option<Parent>,
    #[serde(default)]
    closed: bool,
    #[serde(default)]
    stall_notified: bool,
    #[serde(default)]
    nudge_worker: bool,
    #[serde(default)]
    created: String,
    /// herdr's agent session in the lead pane at init; another session there means the lead is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lead_session: Option<String>,
    /// What the human allowed every worker in this run to do without asking; sub-runs inherit it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    grants: Vec<String>,
    /// The human's model per agent kind for workers that name none; sub-runs inherit it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    models: BTreeMap<String, models::Choice>,
    /// Color slot in herdr's sidebar, 1..=6; a sub-run has its root run's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    slot: Option<u8>,
    /// A sub-run's name in herdr's sidebar: the name of the task that leads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    team: Option<String>,
    /// The workspace of a root lead's pane at init, which carries its sidebar token until close.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lead_workspace: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct Attempt {
    n: u32,
    agent: String,
    kind: String,
    /// herdr machine label as seen from the lead; "" is the lead's own machine.
    machine: String,
    pane: String,
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    repo: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base: Option<String>,
    branch: String,
    started: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cleaned: Option<String>,
    /// Cleaning kept the branch (its commits may be found nowhere else); close judges it on its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    branch_kept: bool,
    /// herdr's agent session of the worker when it started, if herdr knew it yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    /// The lead read its report while it was still busy; hook events and the heartbeat clean it once idle.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    clean_due: bool,
    /// The task whose checkout this attempt works in, from a tab in that task's workspace. Its
    /// workspace, path, repo and branch are that task's; cleaning it closes only its tab.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    joined: Option<String>,
    /// This attempt led a sub-run: herdr's sidebar shows it as a manager from then on, while it
    /// waits on its lead and after it reports.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    manages: bool,
    /// The tab a joined attempt opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tab: Option<String>,
    /// The hacc account the worker started on; only the name, never its environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<String>,
    /// The private file that set the account in the worker's shell, which deletes it on reading
    /// it; cleaning the attempt deletes it in case the shell never did. Only the path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    env_file: Option<String>,
    /// The model and effort the agent was started with; absent parts are the agent's defaults.
    #[serde(flatten)]
    choice: models::Choice,
}

#[derive(Serialize, Deserialize)]
struct Task {
    id: String,
    status: Status,
    #[serde(default)]
    deps: Vec<String>,
    #[serde(default)]
    failures: u32,
    #[serde(default)]
    attempts: Vec<Attempt>,
    #[serde(default)]
    seen_working: bool,
    #[serde(default)]
    nudged: bool,
    #[serde(default)]
    blocked_notified: bool,
    /// "host:run" of the sub-run this task leads.
    #[serde(default)]
    child: Option<String>,
    #[serde(default)]
    created: String,
}

#[derive(Serialize, Deserialize)]
struct Mail {
    #[serde(rename = "type")]
    typ: String,
    task: String,
    from: String,
    at: String,
    body: String,
}

// ---------- storage ----------

fn rj<T: DeserializeOwned>(p: &Path) -> Option<T> {
    serde_json::from_str(&fs::read_to_string(p).ok()?).ok()
}

fn wj<T: Serialize>(p: &Path, v: &T) {
    let tmp = p.with_extension("json.tmp");
    let s = serde_json::to_string_pretty(v).expect("serializable");
    fs::write(&tmp, s)
        .and_then(|_| fs::rename(&tmp, p))
        .unwrap_or_else(|e| die(&format!("write {}: {e}", p.display())));
}

fn ls(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(d)
        .map(|it| {
            it.filter_map(|e| e.ok()?.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn read_text(p: &Path) -> String {
    fs::read_to_string(p).unwrap_or_else(|e| die(&format!("read {}: {e}", p.display())))
}

/// A run directory on this machine.
struct RunDir(PathBuf);

impl RunDir {
    fn open(run: &str) -> RunDir {
        let d = cfg().runs.join(run);
        if !d.is_dir() {
            die(&format!("no run '{run}'"));
        }
        RunDir(d)
    }
    fn meta(&self) -> Run {
        rj(&self.0.join("run.json"))
            .unwrap_or_else(|| die(&format!("bad run.json in {}", self.0.display())))
    }
    /// Closing a root run takes its token off the lead's pane and workspace.
    fn save_meta(&self, m: &Run) {
        let p = self.0.join("run.json");
        let was_open = rj::<Run>(&p).is_some_and(|o| !o.closed);
        wj(&p, m);
        if was_open && m.closed && m.parent.is_none() {
            sidebar::clear_lead(m);
        }
    }
    /// Exclusive lock on this run; released when the guard drops.
    fn lock(&self) -> File {
        let f = File::create(self.0.join(".lock")).unwrap_or_else(|e| die(&format!("lock: {e}")));
        f.lock().unwrap_or_else(|e| die(&format!("lock: {e}")));
        f
    }
    fn task_path(&self, tid: &str) -> PathBuf {
        self.0.join("tasks").join(format!("{tid}.json"))
    }
    fn spec_path(&self, tid: &str) -> PathBuf {
        self.0.join("tasks").join(format!("{tid}.spec.md"))
    }
    fn task(&self, tid: &str) -> Task {
        let p = self.task_path(tid);
        if !p.exists() {
            die(&format!("no task '{tid}'"));
        }
        rj(&p).unwrap_or_else(|| die(&format!("bad task file {}", p.display())))
    }
    /// A changed status reaches herdr's sidebar.
    fn save(&self, t: &Task) {
        let p = self.task_path(&t.id);
        let was = rj::<Task>(&p).map(|o| o.status);
        wj(&p, t);
        if was != Some(t.status) {
            sidebar::changed(self, t);
        }
    }
    fn tasks(&self) -> Vec<Task> {
        let td = self.0.join("tasks");
        ls(&td)
            .iter()
            .filter(|n| n.ends_with(".json"))
            .filter_map(|n| rj(&td.join(n)))
            .collect()
    }
    fn new_mail(&self) -> Vec<String> {
        ls(&self.0.join("mail/new"))
    }
    fn outbox(&self, tid: &str) -> PathBuf {
        self.0.join("outbox").join(tid)
    }

    /// Move pending tasks whose deps are all completed to ready. Returns the promoted ids.
    fn promote(&self) -> Vec<String> {
        let tasks = self.tasks();
        let done = |id: &String| {
            tasks
                .iter()
                .any(|t| &t.id == id && t.status == Status::Completed)
        };
        let mut up = vec![];
        for t in &tasks {
            if t.status == Status::Pending && t.deps.iter().all(done) {
                let mut t2 = self.task(&t.id);
                t2.status = Status::Ready;
                self.save(&t2);
                up.push(t.id.clone());
            }
        }
        up
    }
}

/// Open runs on this machine whose parent is (run, tid).
fn child_runs(run: &str, tid: &str) -> Vec<RunDir> {
    let want = Parent {
        run: run.into(),
        task: tid.into(),
    };
    ls(&cfg().runs)
        .into_iter()
        .filter_map(|r| {
            let d = RunDir(cfg().runs.join(&r));
            let m: Run = rj(&d.0.join("run.json"))?;
            (m.parent.as_ref() == Some(&want) && !m.closed).then_some(d)
        })
        .collect()
}

fn current_run(arg: Option<String>) -> String {
    if let Some(r) = arg {
        return r;
    }
    if let Ok(r) = std::env::var("HORCH_RUN")
        && !r.is_empty()
    {
        return r;
    }
    let last_init = fs::read_to_string(cfg().state.join("current"))
        .map(|s| s.trim().to_string())
        .ok();
    // There can be several leads. Prefer the newest run this pane leads. Run ids sort by
    // second, so for two runs started in the same second the one init recorded last wins.
    if let Ok(pane) = std::env::var("HERDR_PANE_ID") {
        let mine: Vec<String> = ls(&cfg().runs)
            .into_iter()
            .filter(|r| {
                rj::<Run>(&cfg().runs.join(r).join("run.json")).is_some_and(|m| m.lead_pane == pane)
            })
            .collect();
        if let Some(r) = last_init.as_ref().filter(|r| mine.contains(r)) {
            return r.clone();
        }
        if let Some(r) = mine.last() {
            return r.clone();
        }
    }
    if let Some(s) = last_init {
        return s;
    }
    die("which run? pass --run or start with horch init")
}

// ---------- processes, herdr and other machines ----------

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Out {
    fn ok(&self) -> bool {
        self.code == 0
    }
    fn both(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

fn run(mut cmd: Command, input: Option<&[u8]>) -> Out {
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return Out {
                code: 127,
                stdout: String::new(),
                stderr: format!("{:?}: {e}", cmd.get_program()),
            };
        }
    };
    if let (Some(s), Some(mut stdin)) = (input, child.stdin.take()) {
        let _ = stdin.write_all(s);
    }
    let o = child.wait_with_output().expect("wait");
    Out {
        code: o.status.code().unwrap_or(1),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    }
}

/// `run` for a tool that may hang, such as an optional companion: None when it has not exited
/// within `limit`. It runs in a process group of its own, which is killed at the limit.
fn run_bounded(mut cmd: Command, limit: Duration) -> Option<Out> {
    use std::os::unix::process::CommandExt;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return Some(Out {
                code: 127,
                stdout: String::new(),
                stderr: format!("{:?}: {e}", cmd.get_program()),
            });
        }
    };
    // Read both pipes while waiting, so a full pipe cannot stall the tool. A reader of a pipe
    // that a process outside the group still holds is left behind, never joined.
    let reader = |p: Option<Box<dyn std::io::Read + Send>>| {
        let (tx, rx) = std::sync::mpsc::channel();
        if let Some(mut p) = p {
            std::thread::spawn(move || {
                let mut b = vec![];
                let _ = p.read_to_end(&mut b);
                let _ = tx.send(String::from_utf8_lossy(&b).into_owned());
            });
        }
        rx
    };
    let out = reader(child.stdout.take().map(|p| Box::new(p) as _));
    let err = reader(child.stderr.take().map(|p| Box::new(p) as _));
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                let _ = child.wait();
                return None;
            }
        }
    };
    // The command has exited, so what it wrote is in the pipes. A pipe still open after a
    // moment is held by a process it left behind in its group: stop that one, then drain.
    let grace = Duration::from_millis(200);
    let (mut stdout, mut stderr) = (out.recv_timeout(grace), err.recv_timeout(grace));
    if stdout.is_err() || stderr.is_err() {
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        stdout = stdout.or_else(|_| out.recv_timeout(grace));
        stderr = stderr.or_else(|_| err.recv_timeout(grace));
    }
    Some(Out {
        code: status.code().unwrap_or(1),
        stdout: stdout.unwrap_or_default(),
        stderr: stderr.unwrap_or_default(),
    })
}

fn hx(machine: &str, args: &[&str]) -> Out {
    let mut c = Command::new(&cfg().herdr);
    if !machine.is_empty() {
        c.args(["--machine", machine]);
    }
    c.args(args);
    run(c, None)
}

fn json_at<'a>(v: &'a serde_json::Value, path: &[&str]) -> Option<&'a serde_json::Value> {
    path.iter().try_fold(v, |v, k| v.get(k))
}

/// (agent_status, agent kind) of a pane or agent name, or None if herdr does not know it.
fn agent_info(machine: &str, target: &str) -> (Option<String>, Option<String>) {
    let r = hx(machine, &["agent", "get", target]);
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&r.stdout) else {
        return (None, None);
    };
    let Some(a) = json_at(&v, &["result", "agent"]) else {
        return (None, None);
    };
    let s = |k: &str| a.get(k).and_then(|x| x.as_str()).map(String::from);
    (s("agent_status"), s("agent"))
}

fn agent_status(machine: &str, target: &str) -> String {
    agent_info(machine, target)
        .0
        .unwrap_or_else(|| "unknown".into())
}

fn ready_for_input(st: &str) -> bool {
    st == "idle" || st == "done"
}

#[derive(PartialEq, Eq)]
enum Delivery {
    Sent,
    Held,
    Failed,
}

fn composer_state(machine: &str, target: &str, kind: &str) -> composer::Composer {
    let screen = hx(
        machine,
        &[
            "agent", "read", target, "--source", "visible", "--format", "ansi",
        ],
    );
    if screen.ok() {
        composer::classify(kind, &screen.stdout)
    } else {
        composer::Composer::Unknown
    }
}

/// The bounded retry handles a draft cleared without a status event. The caller keeps
/// its queued delivery for the next idle event if the pane stays unavailable.
fn prompt(machine: &str, target: &str, text: &str, allow_working_claude: bool) -> Delivery {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let (status, kind) = agent_info(machine, target);
        let (Some(status), Some(kind)) = (status, kind) else {
            return Delivery::Held;
        };
        if !ready_for_input(&status)
            && !(allow_working_claude && kind == "claude" && status == "working")
        {
            return Delivery::Held;
        }
        if !matches!(kind.as_str(), "claude" | "codex") {
            return Delivery::Held;
        }
        let can_deliver = match composer_state(machine, target, &kind) {
            composer::Composer::Empty => true,
            composer::Composer::Draft => false,
            composer::Composer::Unknown if ready_for_input(&status) => true,
            composer::Composer::Unknown => return Delivery::Held,
        };
        if can_deliver {
            return submit(machine, target, &kind, text);
        }
        if Instant::now() >= deadline {
            return Delivery::Held;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Type the text and confirm the agent took it: herdr reports agent_prompt_stalled when the
/// agent did not start working within five seconds. Text left unsent in the input box is
/// submitted once; text that vanished stays queued for the next chance.
fn submit(machine: &str, target: &str, kind: &str, text: &str) -> Delivery {
    let out = hx(
        machine,
        &[
            "agent",
            "prompt",
            target,
            text,
            "--wait",
            "--until",
            "working",
            "--until",
            "blocked",
            "--timeout",
            "8000",
        ],
    );
    if out.ok() {
        return Delivery::Sent;
    }
    let both = out.both();
    if !both.contains("agent_prompt_stalled") && !both.contains("timeout") {
        return Delivery::Failed;
    }
    if composer_state(machine, target, kind) == composer::Composer::Draft
        && hx(machine, &["agent", "send-keys", target, "enter"]).ok()
        && hx(
            machine,
            &[
                "agent",
                "wait",
                target,
                "--until",
                "working",
                "--until",
                "blocked",
                "--timeout",
                "5000",
            ],
        )
        .ok()
    {
        return Delivery::Sent;
    }
    Delivery::Held
}

fn quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@%+=:,./-_".contains(&b))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\"'\"'"))
    }
}

fn remote_prefix() -> String {
    if cfg().remote_env.is_empty() {
        "export GIT_TERMINAL_PROMPT=0; ".into()
    } else {
        format!("export GIT_TERMINAL_PROMPT=0 {}; ", cfg().remote_env)
    }
}

fn ssh_cmd(host: &str, remote_command: String) -> Command {
    let mut c = Command::new("ssh");
    c.args([
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        host,
        &remote_command,
    ]);
    c
}

/// `command` in the login shell on `host`, so PATH matches what its user sees there.
fn ssh_login(host: &str, command: &str) -> Command {
    ssh_cmd(
        host,
        format!("{}exec \"$SHELL\" -lc {}", remote_prefix(), quote(command)),
    )
}

/// Run a bash script here or on `machine` (an ssh host).
fn sh(machine: &str, script: &str, args: &[&str]) -> Out {
    let c = if machine.is_empty() {
        let mut c = Command::new("bash");
        c.args(["-s", "--"])
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0");
        c
    } else {
        let qa: Vec<String> = args.iter().map(|a| quote(a)).collect();
        ssh_cmd(
            machine,
            format!("{}bash -s -- {}", remote_prefix(), qa.join(" ")),
        )
    };
    run(c, Some(script.as_bytes()))
}

/// Run the horch at `path` on another machine (a remote worker or hook talking to its lead). Echoes its output.
fn ssh_horch(host: &str, path: &str, args: &[String]) -> i32 {
    let inner: Vec<String> = std::iter::once(quote(path))
        .chain(args.iter().map(|a| quote(a)))
        .collect();
    let r = run(ssh_login(host, &inner.join(" ")), None);
    print!("{}", r.stdout);
    eprint!("{}", r.stderr);
    r.code
}

/// If this run lives on another machine, forward the command and return its exit code.
fn run_if_remote(run: &str, argv: &[String]) -> Option<i32> {
    if run.is_empty() || cfg().runs.join(run).is_dir() {
        return None;
    }
    let reg = fs::read_to_string(cfg().remote.join("runs").join(run)).ok()?;
    let mut f = reg.split_whitespace();
    let host = f.next()?;
    Some(ssh_horch(host, f.next().unwrap_or("horch"), argv))
}

fn forward_if_remote(run: &str, argv: &[String]) {
    if let Some(code) = run_if_remote(run, argv) {
        exit(code);
    }
}

/// Tell a worker machine which machine leads this run and pane, and where horch lives there.
/// A pane's file also names its checkout and base on lines of their own, for the sidebar.
fn register_remote(machine: &str, run: &str, placed: &Placed) {
    let me = cfg().me.to_string_lossy();
    let r = sh(
        machine,
        r#"mkdir -p ~/.local/state/horch/remote/runs ~/.local/state/horch/remote/panes
echo "$1 $5" > ~/.local/state/horch/remote/runs/"$2"
printf '%s\n' "$1 $3 $5" "$6" "$7" > ~/.local/state/horch/remote/panes/"$4""#,
        &[
            &cfg().host,
            run,
            machine,
            &placed.pane.replace(':', "_"),
            &me,
            placed.path.as_deref().unwrap_or(""),
            placed.base.as_deref().unwrap_or(""),
        ],
    );
    if !r.ok() {
        die(&format!(
            "could not register on {machine}: {}",
            r.stderr.trim()
        ));
    }
}

/// How an agent on this machine should invoke horch: "horch" when that resolves to this binary, else its path.
fn invoke_here() -> String {
    let on_path = std::env::var_os("PATH").is_some_and(|p| {
        std::env::split_paths(&p)
            .any(|d| fs::canonicalize(d.join("horch")).is_ok_and(|x| x == cfg().me))
    });
    if on_path {
        "horch".into()
    } else {
        cfg().me.to_string_lossy().into_owned()
    }
}

/// The horch binary on another herdr machine, found from where herdr installed the plugin there.
fn horch_on(machine: &str) -> String {
    let r = hx(machine, &["plugin", "list", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&r.stdout).unwrap_or_default();
    json_at(&v, &["result", "plugins"])
        .and_then(|ps| ps.as_array())
        .and_then(|ps| {
            ps.iter()
                .find(|p| p.get("plugin_id").and_then(|x| x.as_str()) == Some(PLUGIN_ID))
        })
        .and_then(|p| p.get("plugin_root")?.as_str())
        .map(|root| format!("{}/bin/horch", root.trim_end_matches('/')))
        .unwrap_or_else(|| "horch".into())
}

/// Use the short command only if the remote login shell resolves it to the plugin binary.
fn invoke_on(machine: &str) -> String {
    let path = horch_on(machine);
    if path == "horch" {
        return path;
    }
    let path = quote(&path);
    let probe = format!(
        r#"resolved=$(command -v horch) && [ -x "$resolved" ] && [ "$resolved" -ef {path} ]"#
    );
    let r = run(
        ssh_cmd(machine, format!("exec \"$SHELL\" -lc {}", quote(&probe))),
        None,
    );
    if r.ok() { "horch".into() } else { path }
}

/// Run itself as a subprocess (for commands that may be forwarded to another machine).
fn self_cmd(args: &[&str]) -> Out {
    let mut c = Command::new(&cfg().me);
    c.args(args);
    run(c, None)
}

// ---------- worktrees ----------

const PREPARE: &str = r#"
r=${1/#\~/$HOME}
cd "$r" || { echo "no repository at $1" >&2; exit 3; }
git remote set-head origin --auto >/dev/null || { echo "could not read origin's default branch (check git auth on this machine)" >&2; exit 4; }
def=$(git symbolic-ref --short refs/remotes/origin/HEAD) || exit 4
base=${2:-$def}
case $base in origin/*) git fetch -q origin "${base#origin/}" || { echo "git fetch origin ${base#origin/} failed" >&2; exit 5; } ;; esac
echo "$base"
"#;

const LOSS: &str = concat!(
    include_str!("merged.sh"),
    include_str!("checkout.sh"),
    include_str!("loss.sh")
);

/// Stops processes still running in a removed worktree (an agent's background commands outlive its pane).
/// TERM, then KILL after a second. Never touches this script's own ancestors. Prints how many it stopped.
const SWEEP: &str = r#"
p=${1/#\~/$HOME}; p=${p%/}
[ -n "$p" ] && [ "$p" != "$HOME" ] && [ "$p" != / ] || { echo 0; exit 0; }
keep=" "; a=$$; while [ "$a" -gt 1 ] 2>/dev/null; do keep="$keep$a "; a=$(ps -o ppid= -p "$a" | tr -d ' '); done
pids() {
  if [ -d /proc/self ]; then
    for d in /proc/[0-9]*; do
      c=$(readlink "$d/cwd" 2>/dev/null) || continue
      case "$c" in "$p" | "$p/"* | "$p (deleted)") echo "${d#/proc/}" ;; esac
    done
  else
    lsof -a -u "$(id -u)" -d cwd -Fpn 2>/dev/null | awk -v p="$p" '
      /^p/ { pid = substr($0, 2) }
      /^n/ { n = substr($0, 2); if (n == p || index(n, p "/") == 1) print pid }'
  fi | while read -r x; do case "$keep" in *" $x "*) ;; *) echo "$x" ;; esac; done
}
list=$(pids)
[ -z "$list" ] && { echo 0; exit 0; }
kill -TERM $list 2>/dev/null; sleep 1
left=$(pids); [ -n "$left" ] && kill -KILL $left 2>/dev/null
echo "$list" | wc -w | tr -d ' '
"#;

/// Stop leftovers in a removed worktree and say so, or say nothing.
fn sweep(machine: &str, path: &str) -> String {
    match sh(machine, SWEEP, &[path]).stdout.trim() {
        "" | "0" => String::new(),
        n => format!("; stopped {n} leftover process(es)"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BackendCommand {
    Builtin,
    Hwt,
    Custom,
}

struct WorktreeBackend<'a> {
    machine: &'a str,
    command: BackendCommand,
    /// hwt's contract: 2 adds `rm --keep-branch`, 3 `rm` by path of a checkout whose workspace was closed.
    contract: u32,
    /// The run the worktrees are for, recorded with the repository workspaces a start opens.
    run: String,
    /// The account a new worker runs on, set in its pane before the agent starts.
    account: Option<accounts::Chosen>,
    /// The agent's own arguments for its model and effort.
    agent_args: Vec<String>,
}

impl<'a> WorktreeBackend<'a> {
    fn select(d: &RunDir, machine: &'a str) -> Result<Self, String> {
        let (command, contract) = match cfg().worktree_cmd.as_str() {
            "builtin" => (BackendCommand::Builtin, 0),
            "" => match hwt_contract(d, machine)? {
                0 => (BackendCommand::Builtin, 0),
                contract => (BackendCommand::Hwt, contract),
            },
            _ => (BackendCommand::Custom, 0),
        };
        Ok(Self {
            machine,
            command,
            contract,
            run: d.meta().id,
            account: None,
            agent_args: vec![],
        })
    }

    /// A new worker's account and model can be set before its agent starts: the built-in backend
    /// starts the agent itself, hwt 3 takes `new --env` and `new -- <agent args>`.
    fn sets_agent(&self) -> bool {
        match self.command {
            BackendCommand::Builtin => true,
            BackendCommand::Hwt => self.contract >= 3,
            BackendCommand::Custom => false,
        }
    }

    fn run(&self, args: &[&str]) -> Out {
        match self.command {
            BackendCommand::Hwt => hwt(self.machine, args),
            BackendCommand::Custom => {
                let mut c = Command::new("sh");
                c.arg("-c")
                    .arg(format!("{} \"$@\"", cfg().worktree_cmd))
                    .arg("horch");
                if !self.machine.is_empty() {
                    c.args(["--machine", self.machine]);
                }
                c.args(args);
                run(c, None)
            }
            BackendCommand::Builtin => {
                unreachable!("built-in worktree backend uses herdr directly")
            }
        }
    }
}

fn hwt(machine: &str, args: &[&str]) -> Out {
    let invocation = std::iter::once("exec hwt".into())
        .chain(args.iter().map(|arg| quote(arg)))
        .collect::<Vec<_>>()
        .join(" ");
    login(machine, &invocation)
}

/// `command` in the user's login shell here or on `machine`, where companion tools are on PATH.
fn login(machine: &str, command: &str) -> Out {
    run(login_cmd(machine, command), None)
}

fn login_cmd(machine: &str, command: &str) -> Command {
    if machine.is_empty() {
        let mut c = Command::new(std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into()));
        c.args(["-lc", command]);
        c
    } else {
        ssh_login(machine, command)
    }
}

/// The hwt contract version on `machine` that horch supports, or 0 when hwt is missing or unsupported.
fn hwt_contract(d: &RunDir, machine: &str) -> Result<u32, String> {
    cached_contract(d, "worktree-backends", machine, probe_hwt)
}

/// A companion tool's contract on `machine`, probed once per run and machine; errors are not cached.
fn cached_contract(
    d: &RunDir,
    name: &str,
    machine: &str,
    probe: fn(&str) -> Result<u32, String>,
) -> Result<u32, String> {
    // Cache across independent start and clean invocations without taking the task lock during SSH.
    let lock = File::create(d.0.join(format!(".{name}.lock"))).map_err(|e| e.to_string())?;
    lock.lock().map_err(|e| e.to_string())?;
    let cache_path = d.0.join(format!("{name}.json"));
    let mut cache: BTreeMap<String, u32> = rj(&cache_path).unwrap_or_default();
    if let Some(&contract) = cache.get(machine) {
        return Ok(contract);
    }
    let contract = probe(machine)?;
    cache.insert(machine.into(), contract);
    wj(&cache_path, &cache);
    Ok(contract)
}

/// Ask hwt on `machine` for its contract: 0 when hwt is missing or unsupported.
fn probe_hwt(machine: &str) -> Result<u32, String> {
    let probe = hwt(machine, &["contract"]);
    if !machine.is_empty() && probe.code == 255 {
        return Err(format!(
            "probing hwt on {machine} over ssh failed: {}",
            probe.both().trim()
        ));
    }
    Ok(match (probe.ok(), probe.stdout.trim_end()) {
        (true, "horch-backend 1") => 1,
        (true, "horch-backend 2") => 2,
        (true, "horch-backend 3") => 3,
        _ => 0,
    })
}

/// Where a new worker landed.
struct Placed {
    pane: String,
    workspace: Option<String>,
    path: Option<String>,
    repo: String,
    base: Option<String>,
    env_file: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum TrustChoice {
    SelectYes,
    Confirm,
}

fn repository_trust_dialog<'a>(
    kind: &str,
    path: &str,
    screen: &'a str,
) -> Option<(&'a str, TrustChoice)> {
    let (heading, root_label) = match kind {
        "claude" => (
            "Accessing workspace:",
            "This folder is part of the repository at:",
        ),
        "codex" => (
            "Folder access",
            "Note: You’re in a subdirectory of a Git project. Trusting will apply to the repository root:",
        ),
        _ => return None,
    };
    let lines: Vec<_> = screen
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let start = lines.iter().position(|line| *line == heading)?;
    let [shown_path, body @ ..] = &lines[start + 1..] else {
        return None;
    };
    if *shown_path != path || !Path::new(path).is_absolute() {
        return None;
    }
    let root_index = body.iter().position(|line| *line == root_label)?;
    let [root, tail @ ..] = &body[root_index + 1..] else {
        return None;
    };
    if !Path::new(root).is_absolute() {
        return None;
    }

    // Only prose can soft-wrap. Paths, menu options and their selection markers
    // are compared as complete lines.
    let choice = match kind {
        "claude" => {
            if body[..root_index].join(" ")
                != concat!(
                    "Quick safety check: Is this a project you created or one you trust? ",
                    "(Like your own code, a well-known open source project, or work from your team). ",
                    "If not, take a moment to review what's in this folder first. ",
                    "Claude Code'll be able to read, edit, and execute files here. Security guide"
                )
            {
                return None;
            }
            let [
                notice @ ..,
                first,
                second,
                "Enter to confirm · Esc to cancel",
            ] = tail
            else {
                return None;
            };
            if notice.join(" ")
                != "Saying yes trusts that whole repository, including anything added there later, and its settings can run commands."
            {
                return None;
            }
            match (*first, *second) {
                ("❯ No, exit", "Yes, I trust this folder and its repository") => {
                    TrustChoice::SelectYes
                }
                ("No, exit", "❯ Yes, I trust this folder and its repository") => {
                    TrustChoice::Confirm
                }
                _ => return None,
            }
        }
        "codex" => {
            let [
                notice @ ..,
                "› 1. Trust and continue",
                "2. Back to Agent Command Center",
                "enter continue · esc back",
            ] = tail
            else {
                return None;
            };
            if root_index != 0
                || notice.join(" ")
                    != concat!(
                        "Trust this folder? Codex can read, edit, and run files here, subject to your permission settings. ",
                        "Folder settings can run code automatically, even without a model request. ",
                        "Continue only if you trust these files. Your trust decision will be saved."
                    )
            {
                return None;
            }
            TrustChoice::Confirm
        }
        _ => return None,
    };
    Some((root, choice))
}

/// The pane's live agent, only if it is the one horch started there and is still blocked at launch.
fn blocked_start_agent(
    machine: &str,
    pane: &str,
    agent: &str,
    kind: &str,
    path: &str,
) -> Option<serde_json::Value> {
    let result = hx(machine, &["agent", "get", pane]);
    let mut response: serde_json::Value = serde_json::from_str(&result.stdout).ok()?;
    let live = response.get_mut("result")?.get_mut("agent")?.take();
    (result.ok()
        && live["pane_id"] == pane
        && live["name"] == agent
        && live["agent"] == kind
        && live["foreground_cwd"] == path
        && live["agent_status"] == "blocked"
        && live["launch_pending"] == true)
        .then_some(live)
}

/// With --trust-repo, confirm the agent's folder-trust dialog for a worktree horch placed, then let the agent settle.
fn confirm_startup_trust(
    machine: &str,
    pane: &str,
    agent: &str,
    kind: &str,
    path: &str,
    repo: &str,
) {
    if matches!(kind, "claude" | "codex")
        && accept_startup_trust(machine, pane, agent, kind, path, repo).is_some()
    {
        println!("confirmed repository trust in {kind} startup for {path}");
        hx(
            machine,
            &[
                "agent",
                "wait",
                pane,
                "--until",
                "idle",
                "--until",
                "done",
                "--timeout",
                "5000",
            ],
        );
    }
}

fn accept_startup_trust(
    machine: &str,
    pane: &str,
    agent: &str,
    kind: &str,
    path: &str,
    repo: &str,
) -> Option<()> {
    let live = blocked_start_agent(machine, pane, agent, kind, path)?;
    let read = || hx(machine, &["agent", "read", pane, "--source", "visible"]);
    let screen = read();
    if !screen.ok() {
        return None;
    }
    let (root, mut choice) = repository_trust_dialog(kind, path, &screen.stdout)?;
    // Resolve both paths on the worker machine. A linked worktree prompt can
    // grant trust outside the new checkout, so verify its repository too.
    if !sh(
        machine,
        r#"
        shown=$(cd -P -- "$1" && pwd -P) || exit 1
        expected=$(cd -P -- "${2/#\~/$HOME}" && pwd -P) || exit 1
        [[ "$shown" == "$expected" ]]
    "#,
        &[root, repo],
    )
    .ok()
    {
        return None;
    }

    let send = |key| hx(machine, &["agent", "send-keys", pane, key]).ok();
    let mut current = read();
    if !current.ok()
        || current.stdout != screen.stdout
        || blocked_start_agent(machine, pane, agent, kind, path)? != live
    {
        return None;
    }
    if choice == TrustChoice::SelectYes {
        if !send("down") {
            return None;
        }
        // Read the redraw before confirming. A stale refusal or any changed
        // dialog results in escalation, with no Enter sent.
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(50));
            current = read();
            if !current.ok() {
                return None;
            }
            let (current_root, current_choice) =
                repository_trust_dialog(kind, path, &current.stdout)?;
            if current_root != root {
                return None;
            }
            choice = current_choice;
            if choice == TrustChoice::Confirm {
                break;
            }
        }
    }
    (choice == TrustChoice::Confirm
        && blocked_start_agent(machine, pane, agent, kind, path)? == live
        && send("enter"))
    .then_some(())
}

/// Capture startup output before removing the pane, even if no agent was registered.
fn startup_screen(machine: &str, pane: Option<&str>) -> String {
    let Some(pane) = pane else {
        return String::new();
    };
    let recent = hx(
        machine,
        &[
            "pane",
            "read",
            pane,
            "--source",
            "recent-unwrapped",
            "--lines",
            "20",
        ],
    );
    let read = if recent.ok() && !recent.stdout.trim().is_empty() {
        recent
    } else {
        hx(machine, &["pane", "read", pane, "--source", "visible"])
    };
    if read.ok() && !read.stdout.trim().is_empty() {
        format!("\nLast lines of pane {pane}:\n{}", read.stdout.trim_end())
    } else {
        String::new()
    }
}

const SHELL_WAIT_SECS: u32 = 30;

/// Claim a new branch atomically so rollback has proof of ownership. Existing
/// branches can still be checked out by Herdr, with their upstream intact.
const CLAIM_BRANCH: &str = r#"
r=${1/#\~/$HOME}
ref=refs/heads/$2
git check-ref-format "$ref" || { echo "invalid branch: $2" >&2; exit 1; }
[ "$2" = "${2#-}" ] || { echo "invalid branch: $2" >&2; exit 1; }
git -C "$r" show-ref --verify --quiet "$ref" && exit 0
oid=$(git -C "$r" rev-parse --verify --end-of-options "$3^{commit}") || exit 1
if err=$(git -C "$r" update-ref "$ref" "$oid" "" 2>&1); then
  echo "$oid"
elif ! git -C "$r" show-ref --verify --quiet "$ref"; then
  echo "$err" >&2
  exit 1
fi
"#;

fn rollback_branch(machine: &str, repo: &str, branch: &str, created_at: &str) -> String {
    if created_at.is_empty() {
        return String::new();
    }
    let result = sh(
        machine,
        r#"
r=${1/#\~/$HOME}
ref=refs/heads/$2
worktrees=$(git -C "$r" worktree list --porcelain) || exit 1
if grep -Fxq "branch $ref" <<<"$worktrees"; then
  echo "still checked out" >&2
  exit 1
fi
git -C "$r" update-ref -d "$ref" "$3"
"#,
        &[repo, branch, created_at],
    );
    if result.ok() {
        format!("\nrolled back branch {branch}")
    } else {
        format!("\nkept branch {branch}: {}", result.both().trim())
    }
}

/// Start `agent` in a new pane, on `account` when one is chosen. The pane's shell may still be
/// initializing (slow rc files); herdr refuses it as busy until the prompt is up. Returns herdr's
/// answer and the private file with the account's environment, which stays behind when the shell
/// never sources it.
fn start_agent(
    machine: &str,
    agent: &str,
    kind: &str,
    pane: &str,
    account: Option<&accounts::Chosen>,
    args: &[String],
) -> (Out, Option<String>) {
    // Typed before the agent's command, so its shell runs the agent with the account set.
    let env_file = match account.map(|c| c.export(machine, pane)) {
        Some(Err(e)) => {
            let failed = Out {
                code: 1,
                stdout: String::new(),
                stderr: e,
            };
            return (failed, None);
        }
        Some(Ok(f)) => Some(f),
        None => None,
    };
    let mut argv = vec!["agent", "start", agent, "--kind", kind, "--pane", pane];
    if !args.is_empty() {
        argv.push("--");
        argv.extend(args.iter().map(String::as_str));
    }
    let start = || hx(machine, &argv);
    let mut s = start();
    for _ in 0..SHELL_WAIT_SECS {
        if s.ok() || !s.both().contains("agent_pane_busy") {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
        s = start();
    }
    (s, env_file)
}

/// Create a worktree on origin's default branch (or `base`) and start the agent in it.
fn wt_new(
    backend: &WorktreeBackend,
    repo: &str,
    branch: &str,
    kind: &str,
    agent: &str,
    base: Option<&str>,
    trust_repo: bool,
) -> Result<Placed, String> {
    let machine = backend.machine;
    // Stored with the attempt and used from other folders later, so never relative.
    let repo = &if machine.is_empty() {
        let p = expand(repo);
        std::path::absolute(&p)
            .unwrap_or(p)
            .to_string_lossy()
            .into_owned()
    } else {
        repo.to_string()
    };
    // herdr opens a workspace for the repository when none is open; record it to close it later.
    let before = workspaces::snapshot(machine);
    if backend.command != BackendCommand::Builtin {
        let mut args = vec!["new", repo, branch, "--agent", kind, "--name", agent];
        if let Some(b) = base {
            args.extend(["--base", b]);
        }
        if backend.command == BackendCommand::Hwt && trust_repo {
            args.push("--trust");
        }
        let env = backend
            .account
            .as_ref()
            .map(|c| c.hwt_args())
            .unwrap_or_default();
        args.extend(env.iter().map(String::as_str));
        if !backend.agent_args.is_empty() {
            args.push("--");
            args.extend(backend.agent_args.iter().map(String::as_str));
        }
        let r = backend.run(&args);
        let field = |k: &str| {
            r.stdout.lines().find_map(|l| {
                let (key, v) = l.split_once(':')?;
                (key == k && !v.trim().is_empty()).then(|| v.trim().to_string())
            })
        };
        if let Some(ws) = field("workspace") {
            workspaces::adopt(machine, &before, &ws, &backend.run);
        }
        return match (r.ok(), field("pane")) {
            (true, Some(pane)) => {
                let path = field("path");
                if backend.command == BackendCommand::Hwt
                    && trust_repo
                    && let Some(p) = &path
                {
                    confirm_startup_trust(machine, &pane, agent, kind, p, repo);
                }
                Ok(Placed {
                    pane,
                    workspace: field("workspace"),
                    path,
                    repo: repo.into(),
                    base: base.map(String::from),
                    env_file: None,
                })
            }
            _ if backend.command == BackendCommand::Hwt => {
                // hwt rolls back resources it created before returning a failure.
                let reason = if r.ok() {
                    "missing pane in output".into()
                } else {
                    format!("exit code {}", r.code)
                };
                Err(format!(
                    "hwt new failed ({reason}):\n{}",
                    r.both().trim_end()
                ))
            }
            (_, pane) => {
                let mut error = format!("{} failed:\n{}", cfg().worktree_cmd, r.both().trim_end());
                let path = field("path");
                if pane.is_some() || path.is_some() || field("workspace").is_some() {
                    error.push_str(&startup_screen(machine, pane.as_deref()));
                    let cleanup = backend.run(&["rm", agent]);
                    if cleanup.ok() {
                        error.push_str(&format!(
                            "\nrolled back external placement for {agent}{}",
                            sweep(machine, path.as_deref().unwrap_or_default())
                        ));
                    } else {
                        error.push_str("\nexternal rollback failed");
                    }
                    if !cleanup.both().trim().is_empty() {
                        error.push_str(&format!(": {}", cleanup.both().trim()));
                    }
                    for msg in workspaces::close_idle().closed {
                        error.push_str(&format!("\n{msg}"));
                    }
                }
                Err(error)
            }
        };
    }
    if !machine.is_empty() && !repo.starts_with('/') && !repo.starts_with('~') {
        return Err("--repo on another machine must be an absolute path or start with ~".into());
    }
    let repo = repo.clone();
    let r = sh(machine, PREPARE, &[&repo, base.unwrap_or("")]);
    if !r.ok() {
        let at = if machine.is_empty() {
            &cfg().host
        } else {
            machine
        };
        return Err(format!(
            "preparing {repo} on {at} failed: {}",
            r.stderr.trim()
        ));
    }
    let base = r
        .stdout
        .trim()
        .lines()
        .last()
        .unwrap_or_default()
        .to_string();
    let claim = sh(machine, CLAIM_BRANCH, &[&repo, branch, &base]);
    if !claim.ok() {
        return Err(format!(
            "preparing branch {branch} failed: {}",
            claim.both().trim()
        ));
    }
    let created_at = claim.stdout.trim();
    let r = hx(
        machine,
        &[
            "worktree",
            "create",
            "--cwd",
            &repo,
            "--branch",
            branch,
            "--base",
            &base,
            "--no-focus",
        ],
    );
    let v: Option<serde_json::Value> = serde_json::from_str(&r.stdout).ok();
    let get = |p: &[&str]| {
        v.as_ref()
            .and_then(|v| json_at(v, p))
            .and_then(|x| x.as_str())
            .map(String::from)
    };
    let (Some(pane), Some(ws), Some(path)) = (
        get(&["result", "root_pane", "pane_id"]),
        get(&["result", "workspace", "workspace_id"]),
        get(&["result", "worktree", "path"]),
    ) else {
        return Err(format!(
            "herdr worktree create failed: {}{}",
            r.both().trim_end(),
            rollback_branch(machine, &repo, branch, created_at)
        ));
    };
    workspaces::adopt(machine, &before, &ws, &backend.run);
    let (s, env_file) = start_agent(
        machine,
        agent,
        kind,
        &pane,
        backend.account.as_ref(),
        &backend.agent_args,
    );
    if !s.ok() && !s.both().contains("agent_not_ready") {
        accounts::remove_env_file(machine, env_file.as_deref());
        let screen = startup_screen(machine, Some(&pane));
        let removal = hx(machine, &["worktree", "remove", "--workspace", &ws]);
        let cleanup = if removal.ok() {
            let closed: String = workspaces::close_idle()
                .closed
                .iter()
                .map(|m| format!("\n{m}"))
                .collect();
            format!(
                "rolled back worktree {path} and workspace {ws}{}{}{closed}",
                sweep(machine, &path),
                rollback_branch(machine, &repo, branch, created_at)
            )
        } else {
            format!(
                "rollback of worktree {path} and workspace {ws} failed: {}",
                removal.both().trim()
            )
        };
        return Err(format!(
            "agent start failed: {}{screen}\n{cleanup}",
            s.both().trim_end()
        ));
    }
    if trust_repo && !s.ok() {
        confirm_startup_trust(machine, &pane, agent, kind, &path, &repo);
    }
    Ok(Placed {
        pane,
        workspace: Some(ws),
        path: Some(path),
        repo,
        base: Some(base),
        env_file,
    })
}

/// The attempt of `host` whose checkout `tid` may join: one that is still there and open in herdr.
fn live_checkout(d: &RunDir, host: &str, tid: &str) -> Result<Attempt, String> {
    if host == tid {
        return Err(format!("'{tid}' cannot join its own checkout"));
    }
    if !d.task_path(host).exists() {
        return Err(format!("no task '{host}' in this run to join"));
    }
    let none = || format!("task '{host}' has no live checkout to join");
    let t = d.task(host);
    let at = t
        .attempts
        .last()
        .filter(|a| a.cleaned.is_none())
        .ok_or_else(none)?;
    if let Some(owner) = &at.joined {
        return Err(format!(
            "'{host}' works in {owner}'s checkout itself; join {owner}"
        ));
    }
    let (Some(ws), Some(path)) = (&at.workspace, &at.path) else {
        return Err(none());
    };
    let open = workspaces::list(&at.machine).ok_or_else(|| {
        format!(
            "herdr did not answer on {}",
            cleanup::host_name(&at.machine)
        )
    })?;
    let same = |c: &str| c.trim_end_matches('/') == path.trim_end_matches('/');
    if cleanup::checkout_gone(&at.machine, path)
        || !open
            .iter()
            .any(|w| w.id == *ws && w.checkout.as_deref().is_some_and(same))
    {
        return Err(format!(
            "{}: its checkout {path} is not open in herdr",
            none()
        ));
    }
    Ok(at.clone())
}

/// Open a tab for `tid` in `host`'s workspace, in its checkout, and start the agent there.
/// Returns where it landed and the tab.
fn join_checkout(
    host: &Attempt,
    tid: &str,
    kind: &str,
    agent: &str,
    trust_repo: bool,
    account: Option<&accounts::Chosen>,
    args: &[String],
) -> Result<(Placed, String), String> {
    let m = host.machine.as_str();
    let (ws, path) = (
        host.workspace.as_deref().unwrap_or_default(),
        host.path.as_deref().unwrap_or_default(),
    );
    let r = hx(
        m,
        &[
            "tab",
            "create",
            "--workspace",
            ws,
            "--cwd",
            path,
            "--label",
            tid,
            "--no-focus",
        ],
    );
    let v: Option<serde_json::Value> = serde_json::from_str(&r.stdout).ok();
    let get = |p: &[&str]| {
        v.as_ref()
            .and_then(|v| json_at(v, p))
            .and_then(|x| x.as_str())
            .map(String::from)
    };
    let (Some(pane), Some(tab)) = (
        get(&["result", "root_pane", "pane_id"]),
        get(&["result", "tab", "tab_id"]),
    ) else {
        return Err(format!("herdr tab create failed: {}", r.both().trim_end()));
    };
    let (s, env_file) = start_agent(m, agent, kind, &pane, account, args);
    if !s.ok() && !s.both().contains("agent_not_ready") {
        accounts::remove_env_file(m, env_file.as_deref());
        let screen = startup_screen(m, Some(&pane));
        let closed = hx(m, &["tab", "close", &tab]);
        let cleanup = if closed.ok() {
            format!("closed tab {tab}")
        } else {
            format!("closing tab {tab} failed: {}", closed.both().trim())
        };
        return Err(format!(
            "agent start failed: {}{screen}\n{cleanup}",
            s.both().trim_end()
        ));
    }
    if trust_repo && !s.ok() {
        confirm_startup_trust(m, &pane, agent, kind, path, &host.repo);
    }
    let placed = Placed {
        pane,
        workspace: host.workspace.clone(),
        path: host.path.clone(),
        repo: host.repo.clone(),
        base: host.base.clone(),
        env_file,
    };
    Ok((placed, tab))
}

/// Name a new worker's workspace the way herdr's list should read, `<repo> · <task>`, and its
/// tab the task id; sidebar::report_task adds the team. Only cosmetic: when herdr refuses, its
/// own labels stay.
fn name_workspace(machine: &str, tid: &str, placed: &Placed) {
    let Some(ws) = placed.workspace.as_deref() else {
        return;
    };
    let repo = sidebar::repo_name(&placed.repo);
    hx(
        machine,
        &["workspace", "rename", ws, &format!("{repo} · {tid}")],
    );
    let tab = hx(machine, &["pane", "get", &placed.pane]);
    let tab = serde_json::from_str::<serde_json::Value>(&tab.stdout)
        .ok()
        .and_then(|v| {
            Some(
                json_at(&v, &["result", "pane", "tab_id"])?
                    .as_str()?
                    .to_string(),
            )
        });
    if let Some(tab) = tab {
        hx(machine, &["tab", "rename", &tab, tid]);
    }
}

/// What cleaning an attempt did.
struct Removed {
    msg: String,
    /// The checkout is gone but its branch stays; close judges the branch on its own.
    branch_kept: bool,
}

/// Remove an attempt's checkout unless that would lose work. Found by its path: a workspace
/// closed by hand, or a workspace id herdr has since given to another checkout, must not
/// decide what is removed. Commits found nowhere else keep the branch (built-in, or hwt
/// contract 2); older backends refuse instead.
fn wt_rm(d: &RunDir, at: &Attempt, force: bool) -> Result<Removed, Kept> {
    let m = at.machine.as_str();
    let path = at.path.as_deref().unwrap_or_default();
    let backend = WorktreeBackend::select(d, m).map_err(|e| Kept::new(Why::Unreachable, e))?;
    match backend.command {
        BackendCommand::Hwt => return hwt_rm(&backend, at, force),
        BackendCommand::Custom => {
            let mut args = vec!["rm", at.agent.as_str()];
            if force {
                args.push("--force");
            }
            let r = backend.run(&args);
            let msg = r.both().trim().to_string();
            return if r.ok() {
                Ok(Removed {
                    msg: msg + &sweep(m, path),
                    branch_kept: false,
                })
            } else {
                Err(Kept::new(Why::Unknown, msg))
            };
        }
        BackendCommand::Builtin => {}
    }
    let loss = sh(m, LOSS, &[path, &at.branch, &at.repo]);
    let state = loss.stdout.trim();
    if let Some(what) = state.strip_prefix("other ") {
        return cleanup::replaced(at, what, force);
    }
    if state == "unconfirmed" {
        return Err(cleanup::unconfirmed(at));
    }
    // --force discards work horch found, never a state it could not read.
    if !matches!(state, "ok" | "unpushed" | "detached") && !(force && state == "dirty") {
        return Err(match state {
            "dirty" => Kept::new(
                Why::Uncommitted,
                format!("uncommitted changes in {path} (use --force to discard)"),
            ),
            _ => Kept::new(
                cleanup::failed(m, loss.code),
                format!("unknown state in {path} (use --force to discard)"),
            ),
        });
    }
    let Some(open) = workspaces::list(m) else {
        return Err(Kept::new(
            cleanup::failed(m, 255),
            format!("herdr did not answer on {}", cleanup::host_name(m)),
        ));
    };
    let same = |a: &str| a.trim_end_matches('/') == path.trim_end_matches('/');
    let ws = at.workspace.as_deref().filter(|id| {
        open.iter()
            .any(|w| w.id == *id && w.checkout.as_deref().is_some_and(same))
    });
    let r = match ws {
        Some(ws) => hx(m, &["worktree", "remove", "--workspace", ws, "--force"]),
        // Its workspace was closed by hand: the checkout is still registered in git.
        None => sh(
            m,
            r#"r=${1/#\~/$HOME}; git -C "$r" worktree remove --force "$2" && git -C "$r" worktree prune"#,
            &[&at.repo, path],
        ),
    };
    if !r.ok() {
        return Err(Kept::new(
            cleanup::failed(m, r.code),
            format!("removing {path} failed: {}", r.both().trim()),
        ));
    }
    let branch_kept = state != "ok";
    if !branch_kept {
        sh(
            m,
            r#"git -C "${1/#\~/$HOME}" branch -D "$2" >/dev/null 2>&1; true"#,
            &[&at.repo, &at.branch],
        );
    }
    let kept = if branch_kept && state != "detached" {
        format!(
            "; kept branch {}: its commits are not merged anywhere else",
            at.branch
        )
    } else {
        String::new()
    };
    Ok(Removed {
        msg: format!("removed {path} ({}){kept}{}", at.branch, sweep(m, path)),
        branch_kept,
    })
}

/// hwt removes the checkout with its own checks, and its JSON names each reason it refused.
fn hwt_rm(backend: &WorktreeBackend, at: &Attempt, force: bool) -> Result<Removed, Kept> {
    let m = backend.machine;
    let rm = |target: &str| {
        let mut args = vec!["rm", target];
        if force {
            args.push("--force");
        }
        if backend.contract >= 2 {
            args.push("--keep-branch");
        }
        args.push("--json");
        let r = backend.run(&args);
        // A removal result; hwt prints {"error": ...} instead when it could not try.
        let v = serde_json::from_str::<serde_json::Value>(r.stdout.trim())
            .ok()
            .filter(|v| v.get("removed").is_some());
        (r, v)
    };
    let (mut r, mut v) = rm(&at.agent);
    // A workspace closed by hand takes the agent's name with it; contract 3 finds the checkout by path.
    if v.is_none()
        && backend.contract >= 3
        && let Some(p) = &at.path
    {
        let who = sh(m, cleanup::OCCUPANT, &[p, &at.repo, &at.branch]);
        match who.stdout.trim() {
            _ if !who.ok() => {
                return Err(Kept::new(cleanup::failed(m, who.code), who.both().trim()));
            }
            "" => (r, v) = rm(p),
            "unconfirmed" => return Err(cleanup::unconfirmed(at)),
            what => return cleanup::replaced(at, what, force),
        }
    }
    let Some(v) = v else {
        let hint = if backend.contract < 3 && r.both().contains("matches") {
            "; hwt before horch-backend 3 cannot find a checkout whose workspace was closed"
        } else {
            ""
        };
        return Err(Kept::new(
            cleanup::failed(m, r.code),
            format!(
                "hwt rm failed (exit code {}): {}{hint}",
                r.code,
                r.stderr.trim()
            ),
        ));
    };
    let text = |x: &serde_json::Value| x.as_str().unwrap_or_default().to_string();
    let reasons = v["reasons"].as_array().cloned().unwrap_or_default();
    let has = |code: &str| reasons.iter().any(|x| x["code"] == code);
    if v["removed"] != true {
        let why = if has("dirty") {
            Why::Uncommitted
        } else if has("unpushed") {
            Why::Unmerged
        } else if has("ignored") {
            Why::IgnoredFiles
        } else if has("live_agent") || has("setup_running") {
            Why::InUse
        } else {
            Why::Unknown
        };
        let detail: Vec<String> = reasons.iter().map(|x| text(&x["detail"])).collect();
        return Err(Kept::new(why, detail.join("; ")));
    }
    let mut msg = format!("removed {}", text(&v["path"]));
    let kept = v["kept_branch"].as_str();
    if let Some(b) = kept {
        msg += &format!("; kept branch {b}: its commits are not merged anywhere else");
    }
    if let Some(b) = v["backup"].as_str() {
        msg += &format!("; tip saved as {b}");
    }
    match v["stopped_processes"].as_u64() {
        Some(n) if n > 0 => msg += &format!("; stopped {n} leftover process(es)"),
        _ => {}
    }
    for c in v["closed_workspaces"].as_array().into_iter().flatten() {
        msg += &format!(
            "; closed repository workspace {} ({})",
            text(&c["workspace"]),
            text(&c["label"])
        );
    }
    Ok(Removed {
        msg,
        // "branch_kept": the checkout went but hwt could not delete its branch; close checks it.
        branch_kept: kept.is_some() || has("branch_kept"),
    })
}

// ---------- mail ----------

/// Drop one message in the lead's mailbox, then wake the lead.
fn post(d: &RunDir, typ: &str, task: &str, body: &str, from: &str) {
    let m = Mail {
        typ: typ.into(),
        task: task.into(),
        from: from.into(),
        at: now(),
        body: body.into(),
    };
    wj(
        &d.0.join("mail/new")
            .join(format!("{}-{task}-{typ}.json", nanos())),
        &m,
    );
    lead::mail_arrived(d);
}

/// The files in `dir`, in the given order, as one message body.
fn read_joined(dir: &Path, files: &[String]) -> String {
    files
        .iter()
        .map(|f| read_text(&dir.join(f)))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Send everything queued for a worker in one prompt. Call only when the worker is idle.
fn deliver_outbox(d: &RunDir, t: &Task, header: bool) -> Option<Delivery> {
    let od = d.outbox(&t.id);
    let files = ls(&od);
    let first = files.first()?;
    let a = t.attempts.last()?;
    let mut body = read_joined(&od, &files);
    if header && !first.starts_with("0-preamble") {
        body = format!("[horch] Message from your coordinator:\n\n{body}");
    }
    let delivery = prompt(&a.machine, &a.agent, &body, false);
    retro::event(
        "deliver",
        serde_json::json!({"run": d.meta().id, "task": t.id, "bytes": body.len(), "sent": delivery == Delivery::Sent}),
    );
    let tries = d.0.join("tries").join(&t.id);
    if delivery == Delivery::Sent {
        for f in &files {
            let _ = fs::remove_file(od.join(f));
        }
        let _ = fs::remove_file(&tries);
    } else {
        let n = fs::read_to_string(&tries)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .unwrap_or(0)
            + 1;
        let _ = fs::create_dir_all(d.0.join("tries"));
        let _ = fs::write(&tries, n.to_string());
        if n == UNDELIVERED {
            post(
                d,
                "escalation",
                &t.id,
                &format!(
                    "Could not deliver your message to {id} after {n} tries: it did not take the input. It stays queued.\nnext: {} read --run {} {id}",
                    invoke_here(),
                    d.meta().id,
                    id = t.id,
                ),
                "hook",
            );
        }
    }
    Some(delivery)
}

// ---------- worker preamble ----------

/// Absolute paths a spec names that the worker's machine does not have: a worker there cannot
/// read them, such as a file only the lead's machine holds. A token counts as a path only under
/// `~/` or a top-level directory this machine has, and not right after an HTTP method, so a route
/// such as `GET /api/users` or `GET /usr/42` is not one. Each path is checked once.
fn missing_paths(machine: &str, spec: &str) {
    const METHODS: [&str; 7] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
    let roots: Vec<String> = std::fs::read_dir("/")
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    let words: Vec<&str> = spec
        .split_whitespace()
        .map(|w| {
            w.trim_start_matches(|c: char| "`'\"([<".contains(c))
                .trim_end_matches(|c: char| "`'\")]>,;:.!?".contains(c))
        })
        .collect();
    let mut paths: Vec<&str> = vec![];
    for (i, w) in words.iter().enumerate() {
        let route = i > 0 && METHODS.contains(&words[i - 1]);
        let path = match w.strip_prefix('/') {
            Some(rest) => roots.iter().any(|r| rest.split('/').next() == Some(r)),
            None => w.starts_with("~/") && w.len() > 2,
        };
        if path && !route && !paths.contains(w) && paths.len() < 20 {
            paths.push(w);
        }
    }
    if paths.is_empty() {
        return;
    }
    let r = sh(
        machine,
        r#"for p; do [ -e "${p/#\~/$HOME}" ] || printf '%s\n' "$p"; done"#,
        &paths,
    );
    let on = if machine.is_empty() {
        "this machine".to_string()
    } else {
        machine.to_string()
    };
    for p in r.stdout.lines() {
        println!("note: the spec names {p}, which {on} does not have; the worker cannot read it");
    }
}

/// `h` is how the worker invokes horch on its own machine. `shared` is the task, and its attempt,
/// whose checkout a joined worker works in.
fn preamble(
    h: &str,
    run: &str,
    task: &str,
    spec: &str,
    meta: &Run,
    shared: Option<(&str, &Attempt)>,
) -> String {
    let grants = if meta.grants.is_empty() {
        "none".to_string()
    } else {
        meta.grants.join("; ")
    };
    let models = if meta.models.is_empty() {
        String::new()
    } else {
        format!(
            "The run's models, the human's choice per agent kind for workers started without one; a sub-team\ninherits them: {}.\n",
            models::line(&meta.models)
        )
    };
    let checkout = match shared {
        None => "Commit your work before done: once your coordinator reads the report, horch removes your pane and
checkout and keeps your branch. Uncommitted changes keep the checkout and hold up that cleanup."
            .to_string(),
        Some((owner, at)) => format!(
            "You work in the checkout of task {owner} ({}, branch {}), from a tab in its workspace.
The checkout is {owner}'s: its worker may be working in it now. Read and run there, and report what
you find to your coordinator with done. Do not commit, switch branches or edit files there unless your spec
says so. Your tab closes once your coordinator reads the report; the checkout stays with {owner}.",
            at.path.as_deref().unwrap_or_default(),
            at.branch
        ),
    };
    format!(
        r#"You are a worker agent under a coordinator, working through horch on herdr. Your coordinator cannot see this
screen; these commands are how you reach it. run={run} task={task}

  # A question your spec does not settle. Then end your turn; the answer arrives here.
  {h} ask --run {run} --task {task} "<question>"
  # You cannot make progress.
  {h} escalate --run {run} --task {task} "<what is blocking you>"
  # Finished: what you did, the evidence (commits, test output, PR), what is left.
  {h} done --run {run} --task {task} --outcome succeeded "<summary>"
  {h} done --run {run} --task {task} --outcome failed "<why, what you tried, what is left>"
  If done prints messages and refuses the report, act on them and run done again.

{checkout}
A skill that says to ask your human partner means ask your coordinator. A skill that offers ways to finish
the branch (merge, push, PR, discard) is answered by done. Removing the checkout is horch's job, not
yours. Remove any worktree your own subagents made before done.
A failing command or check is a result to report, not by itself a failed task.
The run's grants, what the human allowed every worker without asking again: {grants}.
Push, merge, deploy or act outside this machine only as far as your spec or these grants allow.
What they do not allow is your coordinator's.
{models}If the task is too big for one session, you may coordinate a sub-team of your own, as its manager: read `{h} guide` first.

=== TASK {task} ===
{spec}
"#
    )
}

// ---------- argument parsing ----------

/// A command's arguments; options are read only before `.1`, where a lone `--` ended them, so
/// text after it may start with dashes.
struct Args(Vec<String>, usize);

impl Args {
    fn new(mut argv: Vec<String>) -> Args {
        let end = argv.iter().position(|a| a == "--").unwrap_or(argv.len());
        if end < argv.len() {
            argv.remove(end);
        }
        Args(argv, end)
    }
    fn opt(&mut self, name: &str) -> Option<String> {
        let i = self.0[..self.1].iter().position(|a| a == name)?;
        if i + 1 >= self.1 {
            die(&format!("{name} needs a value"));
        }
        let v = self.0.remove(i + 1);
        self.0.remove(i);
        self.1 -= 2;
        Some(v)
    }
    fn flag(&mut self, name: &str) -> bool {
        match self.0[..self.1].iter().position(|a| a == name) {
            Some(i) => {
                self.0.remove(i);
                self.1 -= 1;
                true
            }
            None => false,
        }
    }
    fn text(&self) -> String {
        self.0.join(" ")
    }
    /// `cmd` and the arguments not yet taken, for forwarding to another machine.
    fn argv(&self, cmd: &str) -> Vec<String> {
        let (opts, text) = self.0.split_at(self.1);
        let end = (!text.is_empty()).then(|| "--".to_string());
        std::iter::once(cmd.to_string())
            .chain(opts.iter().cloned())
            .chain(end)
            .chain(text.iter().cloned())
            .collect()
    }
}

// ---------- lead commands ----------

fn cmd_init(mut a: Args) {
    let nudge_worker = a.flag("--nudge-worker");
    let prun = a.opt("--parent");
    let ptask = a.opt("--task");
    let mut grants: Vec<String> = std::iter::from_fn(|| a.opt("--grant"))
        .map(|g| g.trim().to_string())
        .filter(|g| !g.is_empty())
        .collect();
    let mut models = models::defaults(std::iter::from_fn(|| a.opt("--model")).collect())
        .unwrap_or_else(|e| die(&e));
    let objective = a.text();
    if objective.is_empty() {
        die(
            "usage: horch init [--nudge-worker] [--grant WHAT]... [--model KIND=MODEL[@EFFORT]]... [--parent RUN --task TASK] <objective>",
        );
    }
    if prun.is_some() && !grants.is_empty() {
        die("a sub-run inherits its grants from the run above; --grant is for the top run");
    }
    if prun.is_some() && !models.is_empty() {
        die(
            "a sub-run inherits its models from the run above; --model is for the top run, and start --model sets one task's",
        );
    }
    let pane = std::env::var("HERDR_PANE_ID")
        .ok()
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| die("run this inside a herdr pane"));
    let tag = random_tag();
    let run = format!("{}{tag}", strftime("r%m%d-%H%M%S-"));
    let mut depth = 0;
    let mut parent = None;
    let mut team = None;
    if let Some(prun) = prun {
        let ptask = ptask.unwrap_or_else(|| die("--parent needs --task"));
        // A worker's sub-runs live on its own machine, where this runs.
        if let Some(open) = child_runs(&prun, &ptask).first() {
            let id = open.0.file_name().unwrap_or_default().to_string_lossy();
            let h = invoke_here();
            die(&format!(
                "task '{ptask}' already leads sub-run {id}, which is open. Coordinate it (add and start its tasks with --run {id}), \
                 or close it first ({h} cancel --run {id} --all) and run init again"
            ));
        }
        let p = parent.insert(Parent {
            run: prun,
            task: ptask,
        });
        // Mark the parent task as managing and learn its depth (forwarded if the parent run is elsewhere).
        let child = format!("{}:{run}", cfg().host);
        let r = self_cmd(&["_managing", "--run", &p.run, "--task", &p.task, &child]);
        if !r.ok() {
            die(&format!(
                "could not mark the parent task: {}",
                r.stderr.trim()
            ));
        }
        let lines: Vec<&str> = r.stdout.trim().lines().collect();
        let pdepth: u32 = lines
            .last()
            .and_then(|l| l.trim().parse().ok())
            .unwrap_or_else(|| unmark(Some(p), &run, "bad depth from parent"));
        // A parent from before grants prints none: the sub-run then has none.
        grants = lines
            .iter()
            .find_map(|l| serde_json::from_str(l.strip_prefix("grants ")?).ok())
            .unwrap_or_default();
        models = lines
            .iter()
            .find_map(|l| serde_json::from_str(l.strip_prefix("models ")?).ok())
            .unwrap_or_default();
        // The parent's color slot and the name of the task that leads this run.
        team = lines.iter().find_map(|l| {
            let (slot, name) = l.strip_prefix("team ")?.split_once(' ')?;
            Some((slot.parse::<u8>().ok()?, name.to_string()))
        });
        depth = pdepth + 1;
        if depth > cfg().max_depth {
            unmark(
                Some(p),
                &run,
                &format!(
                    "depth {depth} exceeds HORCH_MAX_DEPTH={}. Do it yourself or ask your coordinator to split it",
                    cfg().max_depth
                ),
            );
        }
    }
    let d = cfg().runs.join(&run);
    for sub in ["tasks", "mail/new", "mail/cur", "outbox"] {
        fs::create_dir_all(d.join(sub))
            .unwrap_or_else(|e| unmark(parent.as_ref(), &run, &format!("mkdir: {e}")));
    }
    let mut meta = Run {
        id: run.clone(),
        objective,
        lead_session: survey::session_of("", &pane),
        lead_pane: pane,
        lead_machine: String::new(),
        tag,
        depth,
        parent,
        closed: false,
        stall_notified: false,
        nudge_worker,
        created: now(),
        grants,
        models,
        slot: team.as_ref().map(|t| t.0),
        team: team.map(|t| t.1),
        lead_workspace: None,
    };
    let rd = RunDir(d);
    // A sub-run takes its root's slot, or none when its parent names none: one tree, one color.
    if meta.parent.is_none() {
        let (seen, ws) = sidebar::look(&meta);
        meta.lead_workspace = ws;
        sidebar::claim_slot(&rd, &mut meta, seen);
    } else {
        rd.save_meta(&meta);
    }
    sidebar::report_lead(&meta);
    let _ = fs::write(cfg().state.join("current"), &run);
    cleanup::prune();
    heartbeat::ensure(&run);
    // stdout stays the run id alone, for R=$(horch init ...); the rest is for the agent to read.
    println!("{run}");
    eprintln!("{}", preflight::tools_line(""));
    if let Some(n) = next::lead(&RunDir::open(&run)) {
        eprintln!("next: {n}");
    }
}

/// Fail an init after it marked its parent task, taking back the mark if it is still this run's.
fn unmark(parent: Option<&Parent>, run: &str, msg: &str) -> ! {
    if let Some(p) = parent {
        let child = format!("{}:{run}", cfg().host);
        self_cmd(&[
            "_managing",
            "--run",
            &p.run,
            "--task",
            &p.task,
            "--undo",
            &child,
        ]);
    }
    die(msg)
}

fn cmd_add(mut a: Args) {
    let run = current_run(a.opt("--run"));
    let deps: Vec<String> = a
        .opt("--deps")
        .unwrap_or_default()
        .split(',')
        .filter(|x| !x.is_empty())
        .map(String::from)
        .collect();
    let spec_file = a.opt("--spec-file");
    if a.0.is_empty() {
        die("usage: horch add <task-id> (--spec-file F | <spec>) [--deps a,b]");
    }
    let tid = a.0.remove(0);
    if !valid_task_id(&tid) {
        die("task id must match [a-z][a-z0-9_-]{0,27}");
    }
    let spec = match spec_file {
        Some(f) => read_text(Path::new(&f)),
        None => a.text(),
    };
    if spec.trim().is_empty() {
        die("empty spec");
    }
    let d = RunDir::open(&run);
    {
        let _l = d.lock();
        if d.task_path(&tid).exists() {
            die(&format!("task '{tid}' already exists"));
        }
        fs::write(d.spec_path(&tid), &spec).unwrap_or_else(|e| die(&format!("write spec: {e}")));
        d.save(&Task {
            id: tid.clone(),
            status: Status::Pending,
            deps,
            failures: 0,
            attempts: vec![],
            seen_working: false,
            nudged: false,
            blocked_notified: false,
            child: None,
            created: now(),
        });
        d.promote();
    }
    println!("{}", d.task(&tid).status.as_str());
    next::print(&d);
}

fn cmd_start(mut a: Args) {
    let run = current_run(a.opt("--run"));
    let repo = a.opt("--repo");
    let kind = a.opt("--agent").unwrap_or_else(|| "codex".into());
    let machine = a.opt("--machine");
    let force = a.flag("--force");
    let account = a.opt("--account");
    let branch = a.opt("--branch");
    let base = a.opt("--base");
    let join = a.opt("--join");
    let word = |what: &str, v: Option<String>| {
        v.map(|v| models::word(what, &v).unwrap_or_else(|e| die(&e)))
    };
    let model = word("model", a.opt("--model"));
    let effort = word("effort", a.opt("--effort"));
    let trust_repo =
        a.flag("--trust-repo") || std::env::var("HORCH_TRUST_REPO").as_deref() == Ok("1");
    let Some(tid) = a.0.first().cloned() else {
        die(
            "usage: horch start <task> (--repo R [--machine M] [--branch B] [--base REF] | --join TASK) [--agent codex|claude] [--model MODEL] [--effort LEVEL] [--account NAME] [--trust-repo] [--force]",
        )
    };
    let d = RunDir::open(&run);
    // A joined task works in another task's checkout, on that task's machine and repository.
    let host = join.as_deref().map(|host| {
        if repo.is_some() || machine.is_some() || branch.is_some() || base.is_some() {
            die("--join works in that task's checkout; it takes no --repo, --machine, --branch or --base");
        }
        live_checkout(&d, host, &tid).unwrap_or_else(|e| die(&e))
    });
    let (repo, machine) = match &host {
        Some(at) => (at.repo.clone(), at.machine.clone()),
        None => (
            repo.unwrap_or_else(|| die("--repo (or --join) is required")),
            machine.unwrap_or_default(),
        ),
    };
    // A model named here must reach the agent; one from the run's defaults is the human's wish.
    let named_model = model.is_some() || effort.is_some();
    let choice = models::for_task(&d.meta().models, &kind, model, effort);
    let args = models::agent_args(&kind, &choice).unwrap_or_else(|e| die(&e));
    // Before anything is created: a worker that meets the folder-trust dialog stops the team.
    let trust_repo = trust::preflight(&machine, &kind, &repo, trust_repo);
    let agent = format!("{tid}-{}", d.meta().tag); // unique per machine
    let branch = branch.unwrap_or_else(|| format!("horch/{agent}"));
    let (was, previous) = {
        let _l = d.lock();
        let mut t = d.task(&tid);
        if !matches!(t.status, Status::Ready | Status::Failed | Status::Cancelled) {
            die(&format!(
                "task '{tid}' is {}; only ready tasks start",
                t.status.as_str()
            ));
        }
        if t.failures >= BREAKER && !force {
            die(&format!(
                "task '{tid}' failed {} times. Look at it, then use --force",
                t.failures
            ));
        }
        let active: Vec<String> = d
            .tasks()
            .into_iter()
            .filter(|x| x.status.active())
            .map(|x| x.id)
            .collect();
        if active.len() >= cfg().max_active && !force {
            die(&format!(
                "{} active ({}), limit {} (HORCH_MAX_ACTIVE). Wait for one to finish or hand a group to a manager",
                active.len(),
                active.join(","),
                cfg().max_active
            ));
        }
        if t.status == Status::Cancelled {
            let _ = fs::remove_dir_all(d.outbox(&tid));
        }
        let was = t.status;
        t.status = Status::Running; // claim before the slow part so two starts cannot race
        d.save(&t);
        (
            was,
            t.attempts.last().filter(|a| a.cleaned.is_none()).cloned(),
        )
    };
    // A retry first clears the previous attempt's pane and checkout. Its branch stays when it holds
    // commits found nowhere else, and the new attempt continues on it.
    if let Some(prev) = previous {
        match cleanup::remove_attempt(&d, &prev, false) {
            Ok(removed) => {
                cleanup::mark_cleaned(&d, &tid, prev.n, &removed);
                println!("{tid}: previous attempt {}", removed.msg);
            }
            Err(kept) => {
                let _l = d.lock();
                let mut t = d.task(&tid);
                t.status = was;
                d.save(&t);
                let h = invoke_here();
                die(&format!(
                    "the previous attempt of '{tid}' is kept: {}\nLook with {h} read --run {run} {tid}. \
                     To discard it, {h} clean --run {run} {tid} --force, then start again",
                    kept.detail
                ));
            }
        }
    }
    if host.is_none() {
        cleanup::note_worktrees(&d, &machine, &repo);
    }
    missing_paths(&machine, &read_text(&d.spec_path(&tid)));
    let placement = match &host {
        // A joined task's agent starts in a tab horch opens itself, so its pane takes the account.
        Some(host) => accounts::for_start(
            &d,
            &machine,
            &kind,
            choice.model.as_deref(),
            account.as_deref(),
            true,
        )
        .and_then(|chosen| {
            join_checkout(
                host,
                &tid,
                &kind,
                &agent,
                trust_repo,
                chosen.as_ref(),
                &args,
            )
            .map(|(placed, tab)| (placed, Some(tab), chosen.map(|c| c.name), choice))
        }),
        None => WorktreeBackend::select(&d, &machine).and_then(|mut backend| {
            let needs = match backend.command {
                BackendCommand::Custom => {
                    "a custom backend (HORCH_WORKTREE_CMD) gets no agent arguments from horch; \
                     HORCH_WORKTREE_CMD=builtin or hwt with contract 3 can pass them"
                }
                _ => "it needs the built-in backend or hwt with contract 3 (new -- <agent args>)",
            };
            let choice = match choice {
                c if c.is_default() || backend.sets_agent() => c,
                _ if named_model => {
                    return Err(format!(
                        "the worktree backend cannot pass --model or --effort to the agent: {needs}"
                    ));
                }
                c => {
                    println!(
                        "note: the worktree backend cannot pass the run's {kind}={} to the agent \
                         ({needs}); the worker runs on {kind}'s own default",
                        c.spec()
                    );
                    models::Choice::default()
                }
            };
            backend.agent_args = if choice.is_default() { vec![] } else { args };
            backend.account = accounts::for_start(
                &d,
                &machine,
                &kind,
                choice.model.as_deref(),
                account.as_deref(),
                backend.sets_agent(),
            )?;
            wt_new(
                &backend,
                &repo,
                &branch,
                &kind,
                &agent,
                base.as_deref(),
                trust_repo,
            )
            .map(|placed| (placed, None, backend.account.map(|c| c.name), choice))
        }),
    };
    let (placed, tab, account, choice) = placement.unwrap_or_else(|e| {
        let _l = d.lock();
        let mut t = d.task(&tid);
        t.status = Status::Ready;
        d.save(&t);
        die(&e)
    });
    if host.is_none() {
        name_workspace(&machine, &tid, &placed);
    }
    // A joined attempt is on its owner's branch.
    let branch = host.as_ref().map_or(branch, |h| h.branch.clone());
    let spec = read_text(&d.spec_path(&tid));
    let invoke = if machine.is_empty() {
        invoke_here()
    } else {
        register_remote(&machine, &run, &placed);
        invoke_on(&machine)
    };
    sidebar::adopt(&d);
    let (st, sent) = {
        let _l = d.lock();
        let mut t = d.task(&tid);
        t.attempts.push(Attempt {
            n: t.attempts.len() as u32 + 1,
            agent: agent.clone(),
            kind: kind.clone(),
            machine: machine.clone(),
            pane: placed.pane.clone(),
            workspace: placed.workspace.clone(),
            path: placed.path.clone(),
            repo: placed.repo.clone(),
            base: placed.base.clone(),
            branch: branch.clone(),
            started: now(),
            session: survey::session_of(&machine, &agent),
            joined: join.clone(),
            tab,
            account: account.clone(),
            env_file: placed.env_file.clone(),
            choice: choice.clone(),
            ..Default::default()
        });
        t.seen_working = false;
        t.nudged = false;
        d.save(&t);
        sidebar::report_task(&d.meta(), &t);
        // The preamble goes through the outbox too. If the worker is stuck on a startup dialog,
        // the lead is told, and the hook delivers the preamble once the worker is idle.
        let od = d.outbox(&tid);
        fs::create_dir_all(&od).unwrap_or_else(|e| die(&format!("mkdir: {e}")));
        let shared = host
            .as_ref()
            .map(|h| (join.as_deref().unwrap_or_default(), h));
        let text = preamble(&invoke, &run, &tid, &spec, &d.meta(), shared);
        retro::event(
            "preamble",
            serde_json::json!({"run": run, "task": tid, "bytes": text.len().saturating_sub(spec.len())}),
        );
        fs::write(od.join("0-preamble.md"), text).unwrap_or_else(|e| die(&format!("write: {e}")));
        let st = agent_status(&machine, &agent);
        let sent = ready_for_input(&st) && deliver_outbox(&d, &t, false) == Some(Delivery::Sent);
        if st == "blocked" && !t.blocked_notified {
            // The hook may have missed it before the attempt existed.
            t.blocked_notified = true;
            d.save(&t);
            post(
                &d,
                "escalation",
                &tid,
                &match placed
                    .path
                    .as_deref()
                    .and_then(|p| trust::waiting_root(&machine, &placed.pane, &kind, p))
                {
                    Some(root) => format!(
                        "Worker waits at {kind}'s folder-trust dialog for {root}. Trust covers the whole repository, so this is the human's call.\n\
                         next: ask the human; if they approve, {h} trust --run {run} {tid}, otherwise {h} cancel --run {run} {tid}",
                        h = invoke_here()
                    ),
                    None => format!(
                        "Worker is stuck on a startup dialog.\nnext: {} read --run {run} {tid}",
                        invoke_here()
                    ),
                },
                "start",
            );
        }
        (st, sent)
    };
    // The sidebar shows the checkout from the start, not from the worker's first hook event.
    if let Some(path) = &placed.path {
        sidebar::report_checkout(&machine, &placed.pane, path, placed.base.as_deref());
    }
    let queued = if sent {
        String::new()
    } else {
        format!("  [worker is {st}; preamble queued]")
    };
    let on = account
        .map(|n| format!(" on account {n}"))
        .unwrap_or_default();
    let model = match choice.describe() {
        d if d.is_empty() => d,
        d => format!(" ({d})"),
    };
    println!(
        "started {tid} (agent {agent}): {kind}{model}{on} {} {}{queued}",
        placed.pane,
        placed.path.unwrap_or_default()
    );
    next::print(&d);
}

fn cmd_ls(mut a: Args) {
    let d = RunDir::open(&current_run(a.opt("--run")));
    let meta = d.meta();
    println!("run {}: {}", meta.id, meta.objective);
    for t in d.tasks() {
        let at = t.attempts.last();
        let deps = if t.deps.is_empty() {
            "-".to_string()
        } else {
            t.deps.join(",")
        };
        let where_ = at
            .map(|a| {
                if a.machine.is_empty() {
                    cfg().host.clone()
                } else {
                    a.machine.clone()
                }
            })
            .unwrap_or_default();
        let branch = at.map(|a| a.branch.as_str()).unwrap_or("");
        println!(
            "  {:<14} {:<10} deps={:<12} fail={} {} {}",
            t.id,
            t.status.as_str(),
            deps,
            t.failures,
            where_,
            branch
        );
    }
    let n = d.new_mail().len();
    if n > 0 {
        println!("  ({n} unread message(s))");
    }
    next::print(&d);
}

fn cmd_check(mut a: Args) {
    let run = current_run(a.opt("--run"));
    let keep = a.flag("--keep-worktrees");
    let d = RunDir::open(&run);
    let mut reported = vec![];
    let files = {
        let _l = d.lock();
        let files = d.new_mail();
        for f in &files {
            let src = d.0.join("mail/new").join(f);
            match rj::<Mail>(&src) {
                Some(m) => {
                    println!("--- {}  task={}  from={}  {}", m.typ, m.task, m.from, m.at);
                    println!("{}", m.body);
                    if m.typ == "done" && !reported.contains(&m.task) {
                        reported.push(m.task);
                    }
                }
                None => println!(
                    "--- unreadable message, kept as {}",
                    d.0.join("mail/cur").join(f).display()
                ),
            }
            let _ = fs::rename(&src, d.0.join("mail/cur").join(f));
        }
        files
    };
    if files.is_empty() {
        println!("(no new messages)");
    }
    if !reported.is_empty() {
        println!("---");
        // A task working in another's checkout goes first, so the owner's checkout can go too.
        reported.sort_by_key(|tid| {
            d.task(tid)
                .attempts
                .last()
                .is_none_or(|a| a.joined.is_none())
        });
        for tid in &reported {
            println!("{tid}: {}", accept_report(&d, tid, keep));
        }
        for msg in workspaces::close_idle().closed {
            println!("{msg}");
        }
    }
    next::print(&d);
}

/// The lead has read a done report. A completed worker's job is over: clean it up now,
/// keeping only what would be lost. A failed one stays for the lead to look at.
fn accept_report(d: &RunDir, tid: &str, keep: bool) -> String {
    let (h, run) = (invoke_here(), &d.meta().id);
    let t = d.task(tid);
    let Some(at) = t.attempts.last().filter(|a| a.cleaned.is_none()) else {
        return "nothing to clean".into();
    };
    match t.status {
        Status::Completed if keep => "worktree kept (--keep-worktrees)".into(),
        Status::Completed => {
            // The worker may still be writing after done; let its turn end before removing its pane.
            let (m, agent) = (at.machine.as_str(), at.agent.as_str());
            if agent_status(m, agent) == "working" {
                hx(
                    m,
                    &[
                        "agent",
                        "wait",
                        agent,
                        "--until",
                        "idle",
                        "--until",
                        "done",
                        "--timeout",
                        "15000",
                    ],
                );
                if agent_status(m, agent) == "working" {
                    let _l = d.lock();
                    let mut t = d.task(tid);
                    if let Some(a) = t.attempts.last_mut() {
                        a.clean_due = true;
                    }
                    d.save(&t);
                    return "worker still working; cleanup left for later: horch removes it once the worker is idle".into();
                }
            }
            match cleanup::clean_task(d, &t, false) {
                Some(Ok(msg)) => format!("cleaned: {msg}"),
                Some(Err(kept)) => format!(
                    "kept: {}\n    resolve it, then {h} clean --run {run} {tid} (--force discards)",
                    kept.detail
                ),
                None => "nothing to clean".into(),
            }
        }
        Status::Failed => format!(
            "failed; its worktree and pane are kept for you. Look with {h} read --run {run} {tid}, \
             retry with {h} start --run {run} {tid} {}, or discard with {h} clean --run {run} {tid}",
            next::place(t.attempts.last())
        ),
        _ => "nothing to clean".into(),
    }
}

fn cmd_reply(mut a: Args) {
    let run = current_run(a.opt("--run"));
    if a.0.len() < 2 {
        die("usage: horch reply <task> <message>");
    }
    let tid = a.0.remove(0);
    let body = a.text();
    let d = RunDir::open(&run);
    let _l = d.lock();
    let mut t = d.task(&tid);
    if t.status.settled() {
        die(&format!(
            "task '{tid}' is {}; reply refused, because its worker is done with it. \
             For a fix or more work, add a task: {} add --run {run} <id> \"<spec>\"",
            t.status.as_str(),
            invoke_here()
        ));
    }
    let Some(at) = t.attempts.last().cloned() else {
        die(&format!("task '{tid}' was never started"))
    };
    if t.status == Status::Waiting {
        t.status = if t.child.is_some() {
            Status::Managing
        } else {
            Status::Running
        };
        d.save(&t);
    }
    let od = d.outbox(&tid);
    fs::create_dir_all(&od).unwrap_or_else(|e| die(&format!("mkdir: {e}")));
    fs::write(od.join(format!("{}.md", nanos())), &body)
        .unwrap_or_else(|e| die(&format!("write: {e}")));
    // Codex treats input during a turn as steering and drops the end of the original instruction.
    // Deliver only when the worker is idle; otherwise the hook delivers when it becomes idle.
    let st = agent_status(&at.machine, &at.agent);
    if ready_for_input(&st) {
        println!(
            "{}",
            match deliver_outbox(&d, &t, true) {
                Some(Delivery::Sent) => "delivered",
                Some(Delivery::Held) => "worker input unavailable; kept in outbox",
                _ => "delivery failed; kept in outbox",
            }
        );
    } else {
        println!("worker is {st}; queued until it is idle");
    }
    next::print(&d);
}

fn cmd_read(mut a: Args) {
    let d = RunDir::open(&current_run(a.opt("--run")));
    let Some(tid) = a.0.first() else {
        die("usage: horch read <task> [lines]")
    };
    let t = d.task(tid);
    let Some(at) = t.attempts.last() else {
        die(&format!("task '{tid}' was never started"))
    };
    let lines = a.0.get(1).map(String::as_str).unwrap_or("60");
    let r = hx(
        &at.machine,
        &[
            "agent",
            "read",
            &at.agent,
            "--source",
            "recent-unwrapped",
            "--lines",
            lines,
        ],
    );
    if r.ok() && !r.stdout.trim().is_empty() {
        print!("{}", r.stdout);
        next::print(&d);
        return;
    }
    let visible = hx(
        &at.machine,
        &["pane", "read", &at.pane, "--source", "visible"],
    );
    if !visible.ok() {
        die(&format!(
            "visible screen unavailable: {}{}",
            visible.both().trim(),
            if r.ok() {
                String::new()
            } else {
                format!("\nrecent history unavailable: {}", r.both().trim())
            }
        ));
    }
    println!("[horch] Recent history unavailable, showing the visible screen only.");
    print!("{}", visible.stdout);
    next::print(&d);
}

/// Cancel tasks: stop their agents, drop queued messages, and cancel any sub-run they lead.
/// Worktrees stay for inspection; `clean` removes them.
fn cmd_cancel(mut a: Args) {
    let argv = a.argv("cancel");
    let run = current_run(a.opt("--run"));
    let all = a.flag("--all");
    forward_if_remote(&run, &argv);
    let d = RunDir::open(&run);
    let ids: Vec<String> = if all {
        d.tasks()
            .into_iter()
            .filter(|t| !t.status.settled())
            .map(|t| t.id)
            .collect()
    } else if a.0.is_empty() {
        die("usage: horch cancel <task>... | --all")
    } else {
        a.0.clone()
    };
    for tid in ids {
        let (was, at, child) = {
            let _l = d.lock();
            let mut t = d.task(&tid);
            if t.status.settled() {
                println!("{tid}: already {}", t.status.as_str());
                continue;
            }
            let was = t.status;
            t.status = Status::Cancelled;
            if let Some(last) = t.attempts.last_mut() {
                last.ended = Some(now());
                last.outcome = Some("cancelled".into());
            }
            d.save(&t);
            let od = d.outbox(&tid);
            let _ = fs::remove_dir_all(&od);
            if was.active() && t.attempts.last().is_some() {
                fs::create_dir_all(&od)
                    .and_then(|_| fs::write(od.join(CANCEL_NOTICE_FILE), CANCEL_NOTICE))
                    .unwrap_or_else(|e| die(&format!("queue cancellation notice: {e}")));
            }
            (was, t.attempts.last().cloned(), t.child.clone())
        };
        if let Some((host, crun)) = child.as_deref().and_then(|c| c.split_once(':')) {
            let sub = [
                "cancel".to_string(),
                "--run".into(),
                crun.into(),
                "--all".into(),
            ];
            if host == cfg().host {
                let args: Vec<&str> = sub.iter().map(String::as_str).collect();
                print!("{}", self_cmd(&args).stdout);
            } else {
                ssh_horch(host, &horch_on(host), &sub);
            }
        }
        let stopped = match &at {
            Some(at) if was.active() => stop_agent(&d, &tid, at),
            _ => "no agent".into(),
        };
        if let Some(at) = &at {
            accounts::remove_env_file(&at.machine, at.env_file.as_deref());
        }
        println!("{tid}: cancelled (was {}; {stopped})", was.as_str());
    }
    if all {
        let mut m = d.meta();
        m.closed = true;
        d.save_meta(&m);
    }
    next::print(&d);
}

/// Interrupt the agent's turn and, once it is idle, tell it the task is cancelled.
fn stop_agent(d: &RunDir, tid: &str, at: &Attempt) -> String {
    let (machine, agent) = (at.machine.as_str(), at.agent.as_str());
    let interrupted = {
        let _l = d.lock();
        if !pending_cancel(d, &d.task(tid), at) {
            return "cancellation notice no longer queued".into();
        }
        let (status, kind) = agent_info(machine, agent);
        status.as_deref() == Some("working")
            && kind.is_some_and(|kind| {
                composer_state(machine, agent, &kind) == composer::Composer::Empty
            })
            && hx(machine, &["agent", "send-keys", agent, "esc"]).ok()
    };
    if interrupted {
        hx(
            machine,
            &[
                "agent",
                "wait",
                agent,
                "--until",
                "idle",
                "--until",
                "done",
                "--timeout",
                "15000",
            ],
        );
    }
    let _l = d.lock();
    let t = d.task(tid);
    if !pending_cancel(d, &t, at) {
        return "cancellation notice no longer queued".into();
    }
    match deliver_outbox(d, &t, false) {
        Some(Delivery::Sent) => "agent stopped and told".into(),
        _ => "cancellation notice queued; check the pane with horch read".into(),
    }
}

fn pending_cancel(d: &RunDir, t: &Task, at: &Attempt) -> bool {
    t.status == Status::Cancelled
        && t.attempts
            .last()
            .is_some_and(|last| last.n == at.n && last.cleaned.is_none())
        && d.outbox(&t.id).join(CANCEL_NOTICE_FILE).is_file()
}

/// Remove worktrees of settled tasks, or of the named ones. Refuses where work would be lost unless --force.
fn cmd_clean(mut a: Args) {
    let force = a.flag("--force");
    let d = RunDir::open(&current_run(a.opt("--run")));
    let results = if a.0.is_empty() {
        cleanup::clean_run(&d, force)
    } else {
        a.0.iter()
            .map(|tid| {
                let t = d.task(tid);
                let r = cleanup::clean_task(&d, &t, force).unwrap_or_else(|| {
                    Ok(if t.status.settled() {
                        "nothing to clean".into()
                    } else {
                        format!("{}; cancel it first", t.status.as_str())
                    })
                });
                (tid.clone(), r)
            })
            .collect()
    };
    for (tid, r) in results {
        println!("{tid}: {}", r.unwrap_or_else(|k| k.detail));
    }
    for msg in workspaces::close_idle().closed {
        println!("{msg}");
    }
    next::print(&d);
}

// ---------- worker commands ----------

#[derive(Clone, Copy, PartialEq)]
enum WorkerMsg {
    Ask,
    Escalate,
    Done,
}

impl WorkerMsg {
    fn command(self) -> &'static str {
        match self {
            WorkerMsg::Ask => "ask",
            WorkerMsg::Escalate => "escalate",
            WorkerMsg::Done => "done",
        }
    }
    fn mail_type(self) -> &'static str {
        match self {
            WorkerMsg::Ask => "question",
            WorkerMsg::Escalate => "escalation",
            WorkerMsg::Done => "done",
        }
    }
}

/// Hand queued messages directly to the worker running done, under the run lock.
fn reject_done_with_pending_replies(d: &RunDir, tid: &str) {
    let outbox = d.outbox(tid);
    let files: Vec<_> = ls(&outbox)
        .into_iter()
        .filter(|file| file != CANCEL_NOTICE_FILE)
        .collect();
    if files.is_empty() {
        return;
    }
    let delivered = d.0.join("delivered").join(tid);
    fs::create_dir_all(&delivered).unwrap_or_else(|e| die(&format!("mkdir: {e}")));
    let body = read_joined(&outbox, &files);
    let mut stdout = std::io::stdout().lock();
    writeln!(
        stdout,
        "[horch] Queued messages from your coordinator:\n\n{body}"
    )
    .and_then(|_| stdout.flush())
    .unwrap_or_else(|e| die(&format!("print queued messages: {e}")));
    for file in files {
        fs::rename(outbox.join(&file), delivered.join(&file))
            .unwrap_or_else(|e| die(&format!("archive queued message {file}: {e}")));
    }
    die("done refused. Act on the messages above, then run done again.");
}

fn close_child_runs(kids: &[RunDir]) {
    for c in kids {
        let mut m = c.meta();
        m.closed = true;
        c.save_meta(&m);
    }
}

fn worker_msg(mut a: Args, kind: WorkerMsg) {
    let mut argv = a.argv(kind.command());
    let run = current_run(a.opt("--run"));
    let tid = a
        .opt("--task")
        .or_else(|| std::env::var("HORCH_TASK").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| die("--task is required"));
    let outcome = a.opt("--outcome");
    let force = a.flag("--force");
    let body_file = a.opt("--body-file");
    let mut body = match body_file {
        Some(f) => read_text(Path::new(&f)),
        None => a.text(),
    };
    if body.trim().is_empty() {
        die("empty message");
    }
    let outcome = match (kind, outcome.as_deref()) {
        (WorkerMsg::Done, Some(o @ ("succeeded" | "failed"))) => o.to_string(),
        (WorkerMsg::Done, _) => die("--outcome succeeded|failed"),
        _ => String::new(),
    };
    let kids = if kind == WorkerMsg::Done {
        // A sub-lead reports only after its sub-run settles; an accepted report closes it.
        let kids = child_runs(&run, &tid);
        let busy: Vec<String> = kids
            .iter()
            .flat_map(|c| c.tasks())
            .filter(|x| x.status.open())
            .map(|x| x.id)
            .collect();
        if !busy.is_empty() && !force {
            die(&format!(
                "sub-tasks still open: {}. Finish or settle them first (or --force)",
                busy.join(",")
            ));
        }
        // Forwarded, the report must not force; text after a lone -- stays text.
        let end = argv.iter().position(|x| x == "--").unwrap_or(argv.len());
        if let Some(i) = argv[..end].iter().position(|x| x == "--force") {
            argv.remove(i);
        }
        kids
    } else {
        vec![]
    };
    if let Some(code) = run_if_remote(&run, &argv) {
        if code == 0 {
            close_child_runs(&kids);
        }
        exit(code);
    }
    let d = RunDir::open(&run);
    let _l = d.lock();
    let mut t = d.task(&tid);
    if t.status == Status::Cancelled {
        die(&format!(
            "task '{tid}' was cancelled by your coordinator. Stop working on it and do not send more horch commands for it."
        ));
    }
    t.seen_working = false;
    match kind {
        WorkerMsg::Ask => t.status = Status::Waiting,
        WorkerMsg::Escalate => {}
        WorkerMsg::Done => {
            reject_done_with_pending_replies(&d, &tid);
            close_child_runs(&kids);
            if outcome == "succeeded" {
                t.status = Status::Completed;
            } else {
                t.status = Status::Failed;
                t.failures += 1;
            }
            if let Some(last) = t.attempts.last_mut() {
                last.ended = Some(now());
                last.outcome = Some(outcome.clone());
            }
        }
    }
    d.save(&t);
    if kind == WorkerMsg::Done {
        let promoted = d.promote();
        if !promoted.is_empty() {
            body += &format!("\n\n(now ready: {})", promoted.join(", "));
        }
        body = format!("[{outcome}] {body}");
    }
    post(&d, kind.mail_type(), &tid, &body, "worker");
    println!("sent.\nnext: {}", next::worker(t.status));
}

// ---------- hook ----------

fn tail_text(machine: &str, pane: &str) -> String {
    let out = hx(
        machine,
        &[
            "agent",
            "read",
            pane,
            "--source",
            "recent-unwrapped",
            "--lines",
            "200",
        ],
    );
    // herdr reads long history only from an idle agent; a working one shows its screen.
    let out = if out.ok() {
        out.stdout
    } else {
        hx(machine, &["agent", "read", pane, "--source", "visible"]).stdout
    };
    last_lines(&out)
}

/// The last lines of a screen that carry text, each cut to a width an agent can read.
fn last_lines(screen: &str) -> String {
    const WIDTH: usize = 200;
    // A rule drawn with box characters says nothing.
    let lines: Vec<String> = screen
        .lines()
        .map(str::trim_end)
        .filter(|l| {
            !l.chars()
                .all(|c| c.is_whitespace() || ('\u{2500}'..='\u{257f}').contains(&c))
        })
        .map(|l| match l.char_indices().nth(WIDTH) {
            Some((i, _)) => format!("{}…", &l[..i]),
            None => l.to_string(),
        })
        .collect();
    let text = lines[lines.len().saturating_sub(20)..].join("\n");
    let chars: Vec<char> = text.chars().collect();
    let text: String = chars[chars.len().saturating_sub(2500)..].iter().collect();
    if text.is_empty() {
        "(no output to show)".into()
    } else {
        text
    }
}

/// A sub-lead whose sub-run settled and whose mail is read, idling without reporting up: tell its lead once.
fn stalled_lead(d: &RunDir, meta: &mut Run) {
    let Some(p) = meta.parent.clone() else { return };
    if meta.stall_notified {
        return;
    }
    let tasks = d.tasks();
    if tasks.is_empty() || tasks.iter().any(|t| t.status.open()) || !d.new_mail().is_empty() {
        return;
    }
    meta.stall_notified = true;
    d.save_meta(meta);
    let summary: Vec<String> = tasks
        .iter()
        .map(|t| format!("{}={}", t.id, t.status.as_str()))
        .collect();
    let msg = format!(
        "[hook] every task in sub-run {} has settled ({}) but its manager is idle without reporting\nnext: {} reply --run {} {} \"<report up with done>\"",
        meta.id,
        summary.join(", "),
        invoke_here(),
        p.run,
        p.task
    );
    self_cmd(&["escalate", "--run", &p.run, "--task", &p.task, &msg]);
}

/// Remind a worker once per attempt. The caller has checked that its pane is idle.
fn nudge_worker(run: &str, task: &str, at: &Attempt) -> Delivery {
    let bin = quote(&if at.machine.is_empty() {
        invoke_here()
    } else {
        horch_on(&at.machine)
    });
    let args = format!("--run {run} --task {task}");
    let msg = format!(
        "[horch] Your turn ended without reporting.\nnext: {bin} done {args} --outcome succeeded \"<summary>\" (failed if it could not be done), or {bin} ask {args} \"<question>\" if you need your coordinator"
    );
    retro::event("nudge", serde_json::json!({"run": run, "task": task}));
    prompt(&at.machine, &at.agent, &msg, false)
}

/// The agent in (machine, pane) changed to `st`. `machine` is the label as seen from here, "" for local.
/// `workspace` is the pane's, when herdr's event names it.
fn handle_status(machine: &str, pane: &str, st: &str, workspace: Option<&str>) {
    // Checkouts on this machine whose worker's pane this is, read after every lock is let go.
    let mut checkouts: Vec<(String, Option<String>)> = vec![];
    for run in ls(&cfg().runs) {
        let d = RunDir(cfg().runs.join(&run));
        let metadata = d.0.join("run.json");
        if !metadata.is_file() {
            continue;
        }
        sidebar::adopt(&d);
        let _l = d.lock();
        let Some(mut meta) = rj::<Run>(&metadata) else {
            continue;
        };
        if !meta.closed && machine == meta.lead_machine && meta.lead_pane == pane {
            // A root run whose init did not learn its lead's workspace, because herdr was slow or
            // an earlier build did not ask, learns it here, so close can clear it.
            if meta.parent.is_none()
                && meta.lead_workspace.is_none()
                && let Some(ws) = workspace
            {
                meta.lead_workspace = Some(ws.into());
                d.save_meta(&meta);
            }
            // Every event of a pane reports its tokens again, in case herdr lost the last report.
            sidebar::report_lead(&meta);
            if ready_for_input(st) {
                lead::turn_ended(&d);
                stalled_lead(&d, &mut meta);
            } else if st == "working" {
                lead::lead_working(&d);
            }
        }
        for mut t in d.tasks() {
            let Some(at) = t.attempts.last() else {
                continue;
            };
            if at.machine != machine || at.pane != pane {
                continue;
            }
            sidebar::report_task(&meta, &t);
            if machine.is_empty()
                && at.cleaned.is_none()
                && let Some(p) = &at.path
            {
                checkouts.push((p.clone(), at.base.clone()));
            }
            // herdr learns an agent's session some time after start, for a short task only after
            // it reported; record it at the first event that has it, whatever the task's status.
            // Only for a fresh attempt: an old pane id may host someone else's session by now.
            if !meta.closed
                && at.session.is_none()
                && survey::seconds_since(&at.started).is_some_and(|s| s < SESSION_WINDOW_SECS)
                && let Some(s) = survey::session_of(machine, &at.agent)
            {
                t.attempts.last_mut().expect("attempt").session = Some(s);
                d.save(&t);
            }
            let at = t.attempts.last().expect("attempt");
            if ready_for_input(st) && pending_cancel(&d, &t, at) {
                deliver_outbox(&d, &t, false);
                continue;
            }
            if meta.closed || !t.status.active() {
                continue;
            }
            // Any word from herdr other than blocked means the dialog is gone, answered or not.
            if t.blocked_notified && matches!(st, "working" | "idle" | "done") {
                t.blocked_notified = false;
                d.save(&t);
            }
            match st {
                "working" => {
                    if t.status != Status::Managing && !t.seen_working {
                        t.seen_working = true;
                        d.save(&t);
                    }
                }
                "idle" | "done" => {
                    if matches!(
                        deliver_outbox(&d, &t, true),
                        Some(Delivery::Sent | Delivery::Held)
                    ) {
                        continue;
                    }
                    if t.status == Status::Running && t.seen_working {
                        if meta.nudge_worker && !ready_for_input(&agent_status(machine, &at.agent))
                        {
                            continue;
                        }
                        t.seen_working = false;
                        if meta.nudge_worker && !t.nudged {
                            match nudge_worker(&meta.id, &t.id, at) {
                                Delivery::Held => continue,
                                Delivery::Sent => {
                                    t.nudged = true;
                                    d.save(&t);
                                    continue;
                                }
                                Delivery::Failed => {}
                            }
                        }
                        d.save(&t);
                        let msg = format!(
                            "Worker's turn ended without done or ask (status={st}). Last output:\n{}\nnext: {h} reply --run {run} {id} \"<how to go on>\" (whole screen: {h} read --run {run} {id})",
                            tail_text(machine, pane),
                            h = invoke_here(),
                            run = meta.id,
                            id = t.id
                        );
                        post(&d, "escalation", &t.id, &msg, "hook");
                    }
                }
                "blocked" if !t.blocked_notified => {
                    t.blocked_notified = true;
                    d.save(&t);
                    let msg = format!(
                        "Worker is stuck on an approval or question dialog.\nnext: {} tree --run {}   (it may be the human's call)",
                        invoke_here(),
                        meta.id
                    );
                    post(&d, "escalation", &t.id, &msg, "hook");
                }
                _ => {}
            }
        }
    }
    // A pane id herdr gave out again may match an older run too; the newest attempt says.
    if let Some((path, base)) = checkouts.pop() {
        sidebar::report_checkout("", pane, &path, base.as_deref());
    }
}

/// herdr pane.agent_status_changed hook. Forwards events of registered remote workers to their lead.
fn cmd_hook() {
    let ev: serde_json::Value = std::env::var("HERDR_PLUGIN_EVENT_JSON")
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let s = |k: &str| {
        json_at(&ev, &["data", k])
            .and_then(|x| x.as_str())
            .map(String::from)
    };
    let (Some(pane), Some(st)) = (s("pane_id"), s("agent_status")) else {
        return;
    };
    if let Ok(reg) = fs::read_to_string(cfg().remote.join("panes").join(pane.replace(':', "_"))) {
        let mut lines = reg.lines();
        let f: Vec<&str> = lines.next().unwrap_or("").split_whitespace().collect();
        let checkout = lines.next().filter(|p| !p.is_empty());
        let base = lines.next().filter(|b| !b.is_empty());
        if let [lead, label, rest @ ..] = &f[..] {
            let path = rest.first().copied().unwrap_or("horch");
            ssh_horch(
                lead,
                path,
                &["_status".into(), (*label).into(), pane.clone(), st.clone()],
            );
            // The lead is elsewhere, the checkout is here.
            match checkout {
                Some(dir) => sidebar::report_checkout("", &pane, dir, base),
                None => sidebar::report_checkout_of_pane(&pane),
            }
        }
    }
    handle_status("", &pane, &st, s("workspace_id").as_deref());
    lead::sweep();
}

/// horch _status <machine-label> <pane> <status>: a status change forwarded from another machine.
fn cmd_status(a: Args) {
    let [m, pane, st] = &a.0[..] else {
        die("usage: horch _status <machine> <pane> <status>")
    };
    handle_status(m, pane, st, None);
    lead::sweep();
}

/// horch _managing --run R --task T [--undo] <host:run>: mark a task as leading a sub-run, or take
/// back that mark if the task still carries it. Prints
/// `team <slot> <name>` when its run has a slot, and its run's depth. The mark also makes the
/// attempt a manager in the sidebar, and the undo leaves that.
fn cmd_managing(mut a: Args) {
    let argv = a.argv("_managing");
    let run = a.opt("--run").unwrap_or_else(|| die("--run is required"));
    let tid = a.opt("--task").unwrap_or_else(|| die("--task is required"));
    let undo = a.flag("--undo");
    forward_if_remote(&run, &argv);
    let d = RunDir::open(&run);
    {
        let _l = d.lock();
        let mut t = d.task(&tid);
        if undo {
            if t.status == Status::Managing && t.child.as_ref() == a.0.first() {
                t.status = Status::Running;
                t.child = None;
                d.save(&t);
            }
        } else {
            if !t.status.active() {
                die(&format!(
                    "task '{tid}' is {}; only the worker of a task in progress can become a manager",
                    t.status.as_str()
                ));
            }
            let Some(child) = a.0.first() else {
                die("usage: horch _managing --run R --task T <host:run>")
            };
            t.status = Status::Managing;
            t.child = Some(child.clone());
            if let Some(at) = t.attempts.last_mut() {
                at.manages = true;
            }
            d.save(&t);
        }
    }
    sidebar::adopt(&d);
    let m = d.meta();
    if let Some(slot) = m.slot {
        println!("team {slot} {}", sidebar::name(&m, &tid));
    }
    println!(
        "grants {}",
        serde_json::to_string(&m.grants).expect("serializable")
    );
    println!(
        "models {}",
        serde_json::to_string(&m.models).expect("serializable")
    );
    println!("{}", m.depth);
}

fn help() -> String {
    format!(
        "horch: coordinator/worker orchestration for coding agents on herdr

coordinator
        preflight [--repo PATH]... [--agent KIND]... [--machine M]... [--model KIND=MODEL[@EFFORT]]...   what the run will need from a person; ask them once
        init [--nudge-worker] [--grant WHAT]... [--model KIND=MODEL[@EFFORT]]... [--parent RUN --task T] <objective>
                                  --model: the human's model for workers of that kind that start without one
        add <id> [--deps a,b] (--spec-file F | <spec>)
        start <id> --repo PATH [--agent codex|claude] [--model MODEL] [--effort LEVEL] [--machine M] [--account NAME] [--branch B] [--base REF] [--trust-repo] [--force]
        start <id> --join TASK [--agent codex|claude] [--model MODEL] [--effort LEVEL] [--account NAME]   a tab in TASK's checkout, for review and checks
                                  --model/--effort override the run's model for the task, in the agent's own flags
        ls | check [--keep-worktrees] | reply <id> <message> | read <id> [lines] | cancel (<id>... | --all) | clean [<id>...] [--force]
                                  init, add, reply: text that starts with -- goes after a lone --
        tree [--all] [--json]     the run tree with live agents, accounts, and what needs attention
        close [--json]            finish a run and its sub-runs: remove their checkouts, workspaces and merged
                                  branches, then list what stays and why; run it again after fixing one
        doctor [--fix]            find runs and tasks herdr no longer backs, and what closed runs left; --fix repairs what is safe
        retro [on|off] [--run R] [--all] [--json]   what a run cost in time and tokens; off until retro on
        trust <id>                after the human approves, confirm the folder-trust dialog a worker waits at
worker  ask | escalate | done --outcome succeeded|failed     (all take --run R --task T <text>; text that starts with -- goes after a lone --)
every command ends with a next: line when there is a next step; follow it
--name=value works as --name value in commands that take no text; in init, add, reply, ask, escalate and done, write --name value
guide   [--reference NAME | --references | --full | --stub]   how to coordinate a team with horch; read it before coordinating one

grant   \"{}\" lets close delete merged remote branches the run's workers pushed

env     HORCH_MAX_ACTIVE={}  HORCH_MAX_DEPTH={}  HORCH_PRUNE_DAYS={} (closed runs with nothing left)  HORCH_WORKTREE_CMD  HORCH_TRUST_REPO  HORCH_TRUSTED_ROOTS  HORCH_TRUST_CHECK  HORCH_ACCOUNTS=0 (no account planning)  HORCH_HACC_TIMEOUT_SECS=5  HORCH_REMOTE_ENV  HORCH_HOST  HORCH_STATE
",
        cleanup::DELETE_MERGED,
        cfg().max_active,
        cfg().max_depth,
        cfg().prune_days
    )
}

/// The options each command reads, a trailing `=` on each that takes a value. main refuses any
/// other before the command runs: a typo such as `check --keep-worktree` must not act as if the
/// option were absent.
const OPTIONS: &[(&str, &[&str])] = &[
    (
        "init",
        &[
            "--nudge-worker",
            "--grant=",
            "--model=",
            "--parent=",
            "--task=",
        ],
    ),
    ("add", &["--run=", "--deps=", "--spec-file="]),
    (
        "start",
        &[
            "--run=",
            "--repo=",
            "--agent=",
            "--machine=",
            "--account=",
            "--model=",
            "--effort=",
            "--branch=",
            "--base=",
            "--join=",
            "--trust-repo",
            "--force",
        ],
    ),
    (
        "preflight",
        &["--repo=", "--agent=", "--machine=", "--model="],
    ),
    ("ls", &["--run="]),
    ("tree", &["--run=", "--all", "--json"]),
    ("close", &["--run=", "--json", "--keep-worktrees"]),
    ("trust", &["--run="]),
    ("doctor", &["--fix"]),
    ("retro", &["--run=", "--all", "--json"]),
    (
        "guide",
        &["--reference=", "--references", "--full", "--stub"],
    ),
    ("check", &["--run=", "--keep-worktrees"]),
    ("reply", &["--run="]),
    ("read", &["--run="]),
    ("clean", &["--run=", "--force"]),
    ("cancel", &["--run=", "--all"]),
    ("ask", WORKER_OPTIONS),
    ("escalate", WORKER_OPTIONS),
    ("done", WORKER_OPTIONS),
    ("_heartbeat", &["--run=", "--once"]),
    ("_managing", &["--run=", "--task=", "--undo"]),
    ("_hook", &[]),
    ("_status", &[]),
];
/// Commands whose free text may start with dashes.
const TEXT_COMMANDS: &[&str] = &["init", "add", "reply", "ask", "escalate", "done"];
const WORKER_OPTIONS: &[&str] = &["--run=", "--task=", "--outcome=", "--body-file=", "--force"];

/// `argv` with each `--name=value` split into `--name value` when `cmd` takes no text and
/// `--name` is an option of it that takes a value, since agents write both forms. Where a command
/// takes text, a word can be an option or someone's words, so nothing is split: a word that starts
/// with `--name=` for an option of the command is refused, and every other word stays as typed.
/// Dies on an argument that reads as an option `cmd` does not take, and on a value given to an
/// option that takes none. A value given in the space form is never split, nor is anything after
/// `--` read.
fn split_options(cmd: &str, argv: Vec<String>) -> Vec<String> {
    let Some((_, known)) = OPTIONS.iter().find(|(c, _)| *c == cmd) else {
        return argv;
    };
    let shaped = |n: &str| {
        n.starts_with(|c: char| c.is_ascii_lowercase())
            && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    let text = TEXT_COMMANDS.contains(&cmd);
    let hint = |a: &str| match text {
        true => {
            format!(" Text that starts with -- goes after a lone --, as in: horch {cmd} ... -- {a}")
        }
        false => String::new(),
    };
    let (mut out, mut value_next) = (Vec::with_capacity(argv.len() + 1), false);
    let mut args = argv.into_iter();
    while let Some(a) = args.next() {
        if a == "--" {
            out.push(a);
            out.extend(args);
            break;
        }
        let is_value = std::mem::take(&mut value_next);
        let Some((name, value)) = a
            .strip_prefix("--")
            .map(|n| n.split_once('=').map_or((n, None), |(n, v)| (n, Some(v))))
            .filter(|(n, _)| shaped(n))
        else {
            out.push(a);
            continue;
        };
        let opt = format!("--{name}");
        let takes = known.contains(&format!("{opt}=").as_str());
        let own = takes || known.contains(&opt.as_str());
        match value {
            None if own => {
                value_next = takes;
                out.push(a);
            }
            Some(_) if text && own => {
                let way = if takes { "<value>" } else { "alone" };
                die(&format!(
                    "{cmd}: {a} may be {opt} or text; for the option, write {opt} {way}.{}",
                    hint(&a)
                ))
            }
            Some(_) if text || is_value => out.push(a),
            Some(v) if takes => out.extend([opt, v.to_string()]),
            Some(_) if own => die(&format!("{cmd}: {opt} takes no value; write {opt} alone")),
            _ => die(&format!(
                "{cmd}: unknown argument {a}; see horch help.{}",
                hint(&a)
            )),
        }
    }
    out
}

fn main() {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    let _ = fs::create_dir_all(&cfg().state);
    let cmd = if argv.is_empty() {
        String::new()
    } else {
        argv.remove(0)
    };
    let a = Args::new(split_options(&cmd, argv));
    let _ = COMMAND.set(cmd.clone());
    match cmd.as_str() {
        "init" => cmd_init(a),
        "add" => cmd_add(a),
        "start" => cmd_start(a),
        "preflight" => preflight::cmd_preflight(a),
        "ls" => cmd_ls(a),
        "tree" => survey::cmd_tree(a),
        "close" => cleanup::cmd_close(a),
        "trust" => trust::cmd_trust(a),
        "doctor" => survey::cmd_doctor(a),
        "retro" => retro::cmd_retro(a),
        "guide" => guide::cmd_guide(a),
        "check" => cmd_check(a),
        "reply" => cmd_reply(a),
        "read" => cmd_read(a),
        "clean" => cmd_clean(a),
        "ask" => worker_msg(a, WorkerMsg::Ask),
        "escalate" => worker_msg(a, WorkerMsg::Escalate),
        "done" => worker_msg(a, WorkerMsg::Done),
        "cancel" => cmd_cancel(a),
        "_hook" => cmd_hook(),
        "_status" => cmd_status(a),
        "_heartbeat" => heartbeat::cmd_heartbeat(a),
        "_managing" => cmd_managing(a),
        "_checkout" => sidebar::cmd_checkout(a),
        "" | "help" | "-h" | "--help" => print!("{}", help()),
        _ => {
            print!("{}", help());
            exit(1)
        }
    }
}

#[cfg(test)]
mod trust_tests {
    use super::*;

    const CLAUDE: &str = include_str!("../test/fixtures/claude-repository-trust.txt");
    const CODEX: &str = include_str!("../test/fixtures/codex-repository-trust.txt");

    #[test]
    fn matches_captured_dialogs_and_selection() {
        assert_eq!(
            repository_trust_dialog("claude", "/worktrees/task", CLAUDE),
            Some(("/repo", TrustChoice::SelectYes))
        );
        let selected = CLAUDE.replace(
            "❯ No, exit\n   Yes, I trust this folder and its repository",
            "  No, exit\n ❯ Yes, I trust this folder and its repository",
        );
        assert_eq!(
            repository_trust_dialog("claude", "/worktrees/task", &selected),
            Some(("/repo", TrustChoice::Confirm))
        );
        assert_eq!(
            repository_trust_dialog("codex", "/worktrees/task", CODEX),
            Some(("/repo", TrustChoice::Confirm))
        );
    }

    #[test]
    fn rejects_other_kinds_paths_and_dialogs() {
        for (kind, screen) in [("claude", CLAUDE), ("codex", CODEX)] {
            assert!(repository_trust_dialog("other", "/worktrees/task", screen).is_none());
            assert!(repository_trust_dialog(kind, "/worktrees", screen).is_none());
            assert!(repository_trust_dialog(kind, "/worktrees/task/child", screen).is_none());
            let additional_dialog = format!("{screen}\n Run this command?\n 1. Yes");
            assert!(repository_trust_dialog(kind, "/worktrees/task", &additional_dialog).is_none());
            let wrong_worktree = screen.replace("/worktrees/task", "/worktrees/task-other");
            assert!(repository_trust_dialog(kind, "/worktrees/task", &wrong_worktree).is_none());
            let changed_dialog = screen.replace("can run", "might run");
            assert!(repository_trust_dialog(kind, "/worktrees/task", &changed_dialog).is_none());
        }
        let decline = CODEX.replace("› 1.", "  1.").replace("  2.", "› 2.");
        assert!(repository_trust_dialog("codex", "/worktrees/task", &decline).is_none());
    }
}
