//! One snapshot of a run tree, read by `tree`, `doctor` and `close`.
//!
//! The snapshot joins horch's own state with what herdr sees now: which agents are
//! alive, their status, and the account and usage herdr-accounts publishes on each pane.
//! Attention notes are derived from it, so the lead, a human and `doctor` read the same facts.

use super::*;
use std::collections::{BTreeMap, BTreeSet};

const NOT_RUNNING: &str = "not running";

#[derive(Clone, Default)]
pub struct Live {
    pub status: String,
    pub kind: Option<String>,
    pub session: Option<String>,
    pub account: Option<String>,
    pub usage: Option<String>,
}

/// Agents herdr reports per machine, fetched once each. None: herdr did not answer.
#[derive(Default)]
pub struct Panes(BTreeMap<String, Option<BTreeMap<String, Live>>>);

impl Panes {
    fn fetch(machine: &str) -> Option<BTreeMap<String, Live>> {
        let r = hx(machine, &["agent", "list"]);
        let v: serde_json::Value = serde_json::from_str(&r.stdout).ok()?;
        let agents = json_at(&v, &["result", "agents"])?.as_array()?;
        let s = |a: &serde_json::Value, p: &[&str]| {
            json_at(a, p).and_then(|x| x.as_str()).map(String::from)
        };
        Some(
            agents
                .iter()
                .filter_map(|a| {
                    let live = Live {
                        status: s(a, &["agent_status"]).unwrap_or_else(|| "unknown".into()),
                        kind: s(a, &["agent"]),
                        session: s(a, &["agent_session", "value"]),
                        account: s(a, &["tokens", "hacc_account"]),
                        usage: s(a, &["tokens", "hacc_usage"]),
                    };
                    Some((s(a, &["pane_id"])?, live))
                })
                .collect(),
        )
    }

    /// The agent in a pane: Some(live), Some(not running), or None when herdr is unreachable.
    /// A pane that now runs another session than `session` counts as not running: the agent
    /// horch started is gone, and whoever runs there now knows nothing of the run.
    pub fn agent(&mut self, machine: &str, pane: &str, session: Option<&str>) -> Option<Live> {
        let agents = self
            .0
            .entry(machine.to_string())
            .or_insert_with(|| Self::fetch(machine))
            .as_ref()?;
        Some(match agents.get(pane) {
            Some(l)
                if session
                    .zip(l.session.as_deref())
                    .is_none_or(|(a, b)| a == b) =>
            {
                l.clone()
            }
            _ => Live {
                status: NOT_RUNNING.into(),
                ..Live::default()
            },
        })
    }
}

/// herdr's agent session id for a pane or agent name, if herdr knows one.
pub fn session_of(machine: &str, target: &str) -> Option<String> {
    let r = hx(machine, &["agent", "get", target]);
    let v: serde_json::Value = serde_json::from_str(&r.stdout).ok()?;
    json_at(&v, &["result", "agent", "agent_session", "value"])?
        .as_str()
        .map(String::from)
}

#[derive(Serialize, Deserialize)]
pub struct Note {
    pub run: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    pub what: String,
    pub fix: String,
    /// Only a person can resolve it (a dialog the agent asks them, not the lead).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub human: bool,
}

#[derive(Serialize, Deserialize)]
pub struct TaskView {
    pub id: String,
    pub status: Status,
    pub deps: Vec<String>,
    pub failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The task whose checkout this one works in, from a tab of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined: Option<String>,
    /// Messages queued for the worker.
    pub outbox: usize,
    /// A worktree was created and not removed yet.
    pub uncleaned: bool,
    /// When the task last changed: started, ended, or wrote to its lead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity: Option<String>,
    /// herdr's status of its agent, or "not running". Absent when herdr did not answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<String>,
    /// The model and effort its agent was started with; absent parts are the agent's defaults.
    #[serde(flatten)]
    pub choice: crate::models::Choice,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub: Option<Box<RunView>>,
}

#[derive(Serialize, Deserialize)]
pub struct RunView {
    pub run: String,
    pub host: String,
    pub objective: String,
    pub closed: bool,
    pub depth: u32,
    /// "run/task" this sub-run reports to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub lead_pane: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_usage: Option<String>,
    pub unread: usize,
    pub tasks: Vec<TaskView>,
    /// Everything that needs someone, in this run and every sub-run below it.
    pub attention: Vec<Note>,
    /// What the human allowed every worker without asking again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<String>,
    /// The human's model per agent kind for workers started without one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, crate::models::Choice>,
    /// The lead's next step, as the `next:` line of its commands says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    /// The hacc account pool on this machine and where active workers run, most weekly quota
    /// to spend first; empty without hacc.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accounts: Vec<accounts::PoolEntry>,
}

impl RunView {
    pub fn lead_gone(&self) -> bool {
        self.lead.as_deref() == Some(NOT_RUNNING)
    }
    pub fn settled(&self) -> bool {
        self.tasks.iter().all(|t| t.status.settled())
    }
    pub fn tidy(&self) -> bool {
        self.settled() && self.unread == 0 && self.tasks.iter().all(|t| !t.uncleaned)
    }
}

/// Unix time of a local "%Y-%m-%dT%H:%M:%S" stamp.
pub fn epoch(ts: &str) -> Option<i64> {
    let p: Vec<i32> = ts
        .split(['-', 'T', ':'])
        .map(|x| x.parse().ok())
        .collect::<Option<_>>()?;
    let [y, mo, d, h, mi, s] = p[..] else {
        return None;
    };
    // SAFETY: tm is fully initialised before mktime reads it.
    let t = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        tm.tm_year = y - 1900;
        tm.tm_mon = mo - 1;
        tm.tm_mday = d;
        tm.tm_hour = h;
        tm.tm_min = mi;
        tm.tm_sec = s;
        tm.tm_isdst = -1;
        libc::mktime(&mut tm)
    };
    (t != -1).then_some(t as i64)
}

pub fn seconds_since(ts: &str) -> Option<i64> {
    Some(
        (SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs() as i64)
            .saturating_sub(epoch(ts)?)
            .max(0),
    )
}

pub fn ago(ts: &str) -> Option<String> {
    Some(match seconds_since(ts)? {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86400),
    })
}

/// Newest mail stamp per task, read and unread.
fn mail_times(d: &RunDir) -> BTreeMap<String, String> {
    let mut last = BTreeMap::new();
    for dir in ["mail/new", "mail/cur"] {
        let dir = d.0.join(dir);
        for f in ls(&dir) {
            if let Some(m) = rj::<Mail>(&dir.join(f)) {
                let e = last.entry(m.task).or_default();
                if m.at > *e {
                    *e = m.at;
                }
            }
        }
    }
    last
}

pub fn machine_or_host(m: &str) -> String {
    if m.is_empty() {
        cfg().host.clone()
    } else {
        m.to_string()
    }
}

/// Snapshot a local run and, with `recurse`, every sub-run (other machines over ssh).
pub fn view(d: &RunDir, panes: &mut Panes, recurse: bool) -> RunView {
    let m = d.meta();
    let h = invoke_here();
    let lead = panes.agent(&m.lead_machine, &m.lead_pane, m.lead_session.as_deref());
    let mails = mail_times(d);
    let mut attention = vec![];
    let note = |task: Option<&str>, what: String, fix: String| Note {
        run: m.id.clone(),
        task: task.map(String::from),
        what,
        fix,
        human: false,
    };
    let human = |n: Note| Note { human: true, ..n };
    let unread = d.new_mail().len();
    if unread > 0 {
        attention.push(note(
            None,
            format!("{unread} unread message(s)"),
            format!("{h} check --run {}", m.id),
        ));
    }
    let mut tasks = vec![];
    for t in d.tasks() {
        let at = t.attempts.last();
        let live = at
            .filter(|a| !a.pane.is_empty())
            .and_then(|a| panes.agent(&a.machine, &a.pane, a.session.as_deref()));
        let outbox = ls(&d.outbox(&t.id)).len();
        let uncleaned = at.is_some_and(|a| a.cleaned.is_none()) && t.status.settled();
        let last_activity = [
            at.map(|a| a.started.clone()),
            at.and_then(|a| a.ended.clone()),
            mails.get(&t.id).cloned(),
        ]
        .into_iter()
        .flatten()
        .filter(|s| epoch(s).is_some())
        .max();
        let id = Some(t.id.as_str());
        let status = live.as_ref().map(|l| l.status.as_str());
        if t.status.active() && status == Some(NOT_RUNNING) {
            attention.push(note(
                id,
                "agent not running; its pane is gone or runs another session".into(),
                format!("{h} cancel --run {} {} (or {h} doctor --fix)", m.id, t.id),
            ));
        } else if t.status.active() && status == Some("blocked") {
            let trust_root = at.and_then(|a| {
                crate::trust::waiting_root(&a.machine, &a.pane, &a.kind, a.path.as_deref()?)
            });
            attention.push(human(match trust_root {
                Some(root) => note(
                    id,
                    format!("waiting at the folder-trust dialog for {root}; ask the human"),
                    format!("if they approve: {h} trust --run {} {}", m.id, t.id),
                ),
                None => note(
                    id,
                    "stuck on a dialog; answer it if it is the coordinator's call, else ask the human"
                        .into(),
                    format!("{h} read --run {} {}", m.id, t.id),
                ),
            }));
        }
        if t.status == Status::Waiting {
            let since = last_activity.as_deref().and_then(ago).unwrap_or_default();
            attention.push(note(
                id,
                format!("asked a question {since} ago; waiting for your reply"),
                format!(
                    "{h} check --run {}, then {h} reply --run {} {} \"...\"",
                    m.id, m.id, t.id
                ),
            ));
        }
        if t.status.active() && outbox > 0 {
            attention.push(note(
                id,
                format!("{outbox} message(s) queued; delivered when the worker is idle"),
                format!("{h} read --run {} {}", m.id, t.id),
            ));
        }
        if t.status == Status::Failed && t.failures >= BREAKER {
            attention.push(note(
                id,
                format!("failed {} times", t.failures),
                format!("rethink the spec, then {h} start --force, or {h} cancel"),
            ));
        }
        if uncleaned && t.status == Status::Failed {
            attention.push(note(
                id,
                "failed; worktree and pane kept for you".into(),
                format!(
                    "{h} read --run {} {}, then {h} start (retry) or {h} clean --run {} {}",
                    m.id, t.id, m.id, t.id
                ),
            ));
        } else if uncleaned {
            let what = match at.and_then(|a| a.joined.as_deref()) {
                Some(owner) => format!("tab in {owner}'s checkout not closed"),
                None => "worktree not cleaned".into(),
            };
            attention.push(note(id, what, format!("{h} clean --run {} {}", m.id, t.id)));
        }
        let sub = t
            .child
            .as_deref()
            .and_then(|c| c.split_once(':'))
            .filter(|(host, _)| recurse && (t.status.active() || *host == cfg().host))
            .and_then(|(host, crun)| sub_view(host, crun, panes, &mut attention, &m.id, &t.id));
        tasks.push(TaskView {
            id: t.id.clone(),
            status: t.status,
            deps: t.deps.clone(),
            failures: t.failures,
            kind: at.map(|a| a.kind.clone()),
            agent: at.map(|a| a.agent.clone()),
            machine: at.map(|a| machine_or_host(&a.machine)),
            branch: at.map(|a| a.branch.clone()),
            path: at.and_then(|a| a.path.clone()),
            joined: at.and_then(|a| a.joined.clone()),
            outbox,
            uncleaned,
            last_activity,
            live: live.as_ref().map(|l| l.status.clone()),
            account: live.as_ref().and_then(|l| l.account.clone()),
            usage: live.and_then(|l| l.usage),
            choice: at.map(|a| a.choice.clone()).unwrap_or_default(),
            sub,
        });
    }
    let mut v = RunView {
        run: m.id.clone(),
        host: cfg().host.clone(),
        objective: m.objective.clone(),
        closed: m.closed,
        depth: m.depth,
        parent: m.parent.as_ref().map(|p| format!("{}/{}", p.run, p.task)),
        lead_pane: m.lead_pane.clone(),
        lead: lead.as_ref().map(|l| l.status.clone()),
        lead_kind: lead.as_ref().and_then(|l| l.kind.clone()),
        lead_account: lead.as_ref().and_then(|l| l.account.clone()),
        lead_usage: lead.and_then(|l| l.usage),
        unread,
        tasks,
        attention: vec![],
        grants: m.grants.clone(),
        models: m.models.clone(),
        next: next::lead(d),
        accounts: vec![],
    };
    if !v.closed && v.lead_gone() {
        attention.insert(
            0,
            note(
                None,
                "coordinator not running (pane gone or another session); nobody reads this run's mail"
                    .into(),
                format!("{h} doctor --fix closes it once its tasks settle"),
            ),
        );
    } else if !v.closed && v.parent.is_none() && !v.tasks.is_empty() && v.tidy() {
        attention.push(note(
            None,
            "every task settled and cleaned".into(),
            format!("{h} close --run {}", m.id),
        ));
    }
    v.attention = attention;
    v
}

fn sub_view(
    host: &str,
    run: &str,
    panes: &mut Panes,
    attention: &mut Vec<Note>,
    prun: &str,
    ptask: &str,
) -> Option<Box<RunView>> {
    let sub = if host == cfg().host {
        let dir = cfg().runs.join(run);
        dir.is_dir().then(|| view(&RunDir(dir), panes, true))
    } else {
        let args = ["tree", "--json", "--run", run].map(quote).join(" ");
        let cmd = format!("{} {args}", quote(&horch_on(host)));
        let r = super::run(ssh_login(host, &cmd), None);
        serde_json::from_str::<RunView>(&r.stdout).ok()
    };
    match sub {
        Some(mut v) => {
            attention.append(&mut v.attention);
            Some(Box::new(v))
        }
        None => {
            attention.push(Note {
                run: prun.into(),
                task: Some(ptask.into()),
                what: format!("could not read sub-run {run} on {host}"),
                fix: format!("check ssh to {host} and that it runs this horch version"),
                human: false,
            });
            None
        }
    }
}

// ---------- rendering ----------

fn icon(s: Status) -> &'static str {
    match s {
        Status::Pending => "·",
        Status::Ready => "○",
        Status::Running => "●",
        Status::Waiting => "?",
        Status::Managing => "⇶",
        Status::Completed => "✔",
        Status::Failed => "✖",
        Status::Cancelled => "⊘",
    }
}

fn who(kind: Option<&str>, account: Option<&str>, usage: Option<&str>) -> String {
    let mut s = kind.unwrap_or("").to_string();
    if let Some(a) = account {
        s += &format!("/{a}");
    }
    if let Some(u) = usage {
        s += &format!(" ({u})");
    }
    s
}

fn render_run(v: &RunView, pad: &str, out: &mut String) {
    let mut head = format!("{} {}", v.run, v.objective);
    if v.closed {
        head += "  (closed)";
    }
    let lead = match v.lead.as_deref() {
        Some(st) => format!(
            "coordinator {st} {}",
            who(
                v.lead_kind.as_deref(),
                v.lead_account.as_deref(),
                v.lead_usage.as_deref()
            )
        ),
        None => "coordinator ?".into(),
    };
    out.push_str(&format!("{head}  [{}]\n", lead.trim_end()));
    if !v.grants.is_empty() {
        out.push_str(&format!("{pad}grants: {}\n", v.grants.join("; ")));
    }
    if !v.models.is_empty() {
        out.push_str(&format!(
            "{pad}models: {}\n",
            crate::models::line(&v.models)
        ));
    }
    // A task working in another's checkout is drawn under that task.
    fn owner<'a>(v: &RunView, t: &'a TaskView) -> Option<&'a str> {
        t.joined
            .as_deref()
            .filter(|o| v.tasks.iter().any(|x| x.id == *o))
    }
    let top: Vec<&TaskView> = v.tasks.iter().filter(|t| owner(v, t).is_none()).collect();
    for (i, t) in top.iter().enumerate() {
        let cont = if i + 1 == top.len() { "   " } else { "│  " };
        render_task(t, pad, i + 1 == top.len(), out);
        let guests: Vec<&TaskView> = v
            .tasks
            .iter()
            .filter(|g| owner(v, g) == Some(t.id.as_str()))
            .collect();
        for (j, g) in guests.iter().enumerate() {
            render_task(g, &format!("{pad}{cont}"), j + 1 == guests.len(), out);
        }
    }
}

fn render_task(t: &TaskView, pad: &str, last: bool, out: &mut String) {
    let (branch, cont) = if last {
        ("└─ ", "   ")
    } else {
        ("├─ ", "│  ")
    };
    let mut line = format!("{} {:<12} {:<9}", icon(t.status), t.id, t.status.as_str());
    if !t.deps.is_empty() && t.status == Status::Pending {
        line += &format!(" after {}", t.deps.join(","));
    }
    if let Some(k) = &t.kind {
        line += &format!(
            "  {}@{}",
            who(Some(k), t.account.as_deref(), t.usage.as_deref()),
            t.machine.as_deref().unwrap_or("")
        );
    }
    let model = t.choice.describe();
    if !model.is_empty() {
        line += &format!("  {model}");
    }
    if t.status.active()
        && let Some(l) = &t.live
    {
        line += &format!("  {l}");
    }
    if let Some(a) = t.last_activity.as_deref().and_then(ago) {
        line += &format!("  {a} ago");
    }
    if let Some(o) = &t.joined {
        line += &format!("  in {o}'s checkout");
    }
    if t.uncleaned {
        line += if t.joined.is_some() {
            "  tab kept"
        } else {
            "  worktree kept"
        };
    }
    out.push_str(&format!("{pad}{branch}{}\n", line.trim_end()));
    if let Some(sub) = &t.sub {
        let inner = format!("{pad}{cont}   ");
        out.push_str(&format!("{pad}{cont}└─ "));
        render_run(sub, &inner, out);
    }
}

pub fn render(v: &RunView) -> String {
    let mut out = String::new();
    let (person, lead): (Vec<&Note>, Vec<&Note>) = v.attention.iter().partition(|n| n.human);
    for (title, notes) in [("waiting on a person", person), ("needs attention", lead)] {
        if notes.is_empty() {
            continue;
        }
        out.push_str(&format!("⚠ {title} ({})\n", notes.len()));
        for n in notes {
            let at = match &n.task {
                Some(t) => format!("{}/{t}", n.run),
                None => n.run.clone(),
            };
            out.push_str(&format!("  {at}: {}\n    → {}\n", n.what, n.fix));
        }
        out.push('\n');
    }
    render_run(v, "", &mut out);
    if let Some(n) = &v.next {
        out.push_str(&format!("next: {n}\n"));
    }
    out
}

// ---------- commands ----------

/// Runs on this machine that report to nobody.
fn root_runs() -> Vec<RunDir> {
    ls(&cfg().runs)
        .into_iter()
        .map(|r| RunDir(cfg().runs.join(r)))
        .filter(|d| rj::<Run>(&d.0.join("run.json")).is_some_and(|m| m.parent.is_none()))
        .collect()
}

pub fn cmd_tree(mut a: Args) {
    let json = a.flag("--json");
    let all = a.flag("--all");
    let mut panes = Panes::default();
    let dirs: Vec<RunDir> = if all {
        root_runs()
            .into_iter()
            .filter(|d| !d.meta().closed)
            .collect()
    } else {
        vec![RunDir::open(&current_run(a.opt("--run")))]
    };
    let pool = account_pool(&dirs);
    let mut views: Vec<RunView> = dirs.iter().map(|d| view(d, &mut panes, true)).collect();
    for v in &mut views {
        v.accounts = pool.clone();
    }
    if json {
        // --all is always an array, a single run always an object.
        let s = if all {
            serde_json::to_string_pretty(&views)
        } else {
            serde_json::to_string_pretty(&views[0])
        };
        println!("{}", s.expect("serializable"));
    } else if views.is_empty() {
        println!("(no open runs)");
    } else {
        let out: Vec<String> = views.iter().map(render).collect();
        print!("{}{}", accounts::pool_text(&pool), out.join("\n"));
    }
}

/// The account pool on this machine and on each machine an active worker runs on.
fn account_pool(dirs: &[RunDir]) -> Vec<accounts::PoolEntry> {
    let Some(first) = dirs.first() else {
        return vec![];
    };
    let mut machines = vec![String::new()];
    for d in dirs {
        for t in d.tasks().iter().filter(|t| t.status.active()) {
            if let Some(at) = t.attempts.last()
                && !machines.contains(&at.machine)
            {
                machines.push(at.machine.clone());
            }
        }
    }
    accounts::pool(first, &machines)
}

/// Find state that no longer matches herdr, and with --fix repair what is safe to repair.
pub fn cmd_doctor(mut a: Args) {
    let fix = a.flag("--fix");
    let mut panes = Panes::default();
    let mut left = 0;
    // The first finding not fixed: its action, or doctor --fix for one that --fix settles.
    let mut first: Option<String> = None;
    let mut say = |at: String, what: &str, action: String, fixed: bool| {
        if !fixed {
            left += 1;
            first.get_or_insert_with(|| match action.strip_prefix("--fix") {
                Some(_) => format!("{} doctor --fix", invoke_here()),
                None => action.clone(),
            });
        }
        println!("{at}: {what}\n    → {action}");
    };
    let runs: Vec<RunDir> = ls(&cfg().runs)
        .into_iter()
        .map(|r| RunDir(cfg().runs.join(r)))
        .filter(|d| d.0.join("run.json").is_file())
        .collect();
    let mut unaudited = 0;
    for d in &runs {
        let v = view(d, &mut panes, false);
        let run = &v.run;
        if v.closed {
            // What its last close left, or a close that never ran its audit (cancel --all, older horch).
            let recorded = cleanup::recorded(d);
            let missing = recorded.is_none();
            let uncleaned = v.tasks.iter().any(|t| t.uncleaned);
            if missing && !uncleaned {
                unaudited += 1;
            }
            let found = if fix && recorded.as_ref().is_none_or(|l| !l.is_empty()) {
                let mut l = cleanup::finish(d).left;
                l.retain(|l| &l.run == run);
                l
            } else {
                recorded.unwrap_or_default()
            };
            if !fix && missing && uncleaned {
                say(
                    run.clone(),
                    "closed without cleaning its worktrees",
                    format!("{} close --run {run} (or --fix)", invoke_here()),
                    false,
                );
            }
            for l in found {
                let (at, what) = cleanup::doctor_line(&l);
                say(at, &what, l.fix, false);
            }
            continue;
        }
        for t in &v.tasks {
            let at = format!("{run}/{}", t.id);
            if t.status.active() && t.live.as_deref() == Some(NOT_RUNNING) {
                if fix {
                    mark_lost(d, &t.id);
                    say(at, "agent not running", "cancelled as lost".into(), true);
                } else {
                    say(
                        at,
                        "agent not running",
                        "--fix cancels it as lost".into(),
                        false,
                    );
                }
            }
            let stale = ls(&d.outbox(&t.id));
            if t.status.settled() && !stale.is_empty() && !t.uncleaned {
                if fix {
                    let _ = fs::remove_dir_all(d.outbox(&t.id));
                }
                let at = format!("{run}/{}", t.id);
                let what = format!("{} undelivered message(s) for a settled task", stale.len());
                say(
                    at,
                    &what,
                    if fix {
                        "dropped".into()
                    } else {
                        "--fix drops them".into()
                    },
                    fix,
                );
            }
        }
        if fix {
            for (tid, r) in cleanup::clean_run(d, false) {
                let at = format!("{run}/{tid}");
                match r {
                    Ok(msg) => say(at, "worktree not cleaned", msg, true),
                    Err(k) => say(
                        at,
                        "worktree not cleaned",
                        match k.fix {
                            Some(f) => format!("kept: {}\n    → {f}", k.detail),
                            None => format!("kept: {}", k.detail),
                        },
                        false,
                    ),
                }
            }
        } else {
            for t in v.tasks.iter().filter(|t| t.uncleaned) {
                let held = d
                    .task(&t.id)
                    .attempts
                    .last()
                    .and_then(|a| cleanup::held(d, a));
                let action = match held {
                    Some(cmd) => format!(
                        "it shares its checkout and no record says which task joined; if this one did, {cmd}"
                    ),
                    None => format!("{} clean --run {run} (or --fix)", invoke_here()),
                };
                say(
                    format!("{run}/{}", t.id),
                    "worktree not cleaned",
                    action,
                    false,
                );
            }
        }
        let v = view(d, &mut panes, false);
        let parent_settled = d.meta().parent.is_some_and(|p| {
            rj::<Task>(&RunDir(cfg().runs.join(&p.run)).task_path(&p.task))
                .is_some_and(|t| t.status.settled())
        });
        if v.lead_gone() || parent_settled {
            let what = if parent_settled {
                "sub-run left open after its manager reported"
            } else {
                "coordinator not running"
            };
            if !v.tidy() {
                let why = if v.unread > 0 {
                    format!(
                        "{} unread message(s); read them with {} check --run {run}",
                        v.unread,
                        invoke_here()
                    )
                } else {
                    "tasks still open or worktrees kept; settle them before it can close".into()
                };
                say(run.clone(), what, why, false);
            } else if fix {
                let _l = d.lock();
                let mut m = d.meta();
                m.closed = true;
                d.save_meta(&m);
                say(run.clone(), what, "closed".into(), true);
            } else {
                say(run.clone(), what, "--fix closes it".into(), false);
            }
        } else if crate::heartbeat::enabled() && !crate::heartbeat::alive(d, run) {
            if fix {
                crate::heartbeat::ensure(run);
            }
            let action = if fix {
                "started"
            } else {
                "--fix starts it (any hook event does too)"
            };
            say(run.clone(), "heartbeat not running", action.into(), fix);
        }
    }
    // Workspaces: the repository workspaces a start opened, then any whose folder is gone.
    if fix {
        for msg in crate::workspaces::close_idle().closed {
            say(
                "workspace".into(),
                "repository workspace left by a start",
                msg,
                true,
            );
        }
    }
    let mut machines: BTreeSet<String> = runs
        .iter()
        .flat_map(|d| d.tasks())
        .flat_map(|t| t.attempts.into_iter().map(|a| a.machine))
        .collect();
    machines.insert(String::new());
    for machine in &machines {
        let Some(dead) = crate::workspaces::dead(machine) else {
            continue;
        };
        for w in dead {
            let at = format!(
                "workspace {} ({}) on {}",
                w.id,
                w.label,
                machine_or_host(machine)
            );
            let what = format!("its folder is gone: {}", w.checkout.unwrap_or_default());
            if fix && hx(machine, &["workspace", "close", &w.id]).ok() {
                say(at, &what, "closed".into(), true);
            } else {
                say(at, &what, "--fix closes it".into(), false);
            }
        }
    }
    if panes.0.values().any(Option::is_none) {
        println!("note: herdr did not answer on some machines; agents there were not checked");
    }
    if unaudited > 0 && !fix {
        println!(
            "note: {unaudited} closed run(s) were never audited for what they left; --fix audits them"
        );
    }
    if fix {
        cleanup::prune();
    }
    println!("note: linked worktrees horch did not create are hwt's to sweep (hwt sweep)");
    if let Some(n) = first {
        println!("next: {n}");
    }
    if left > 0 {
        exit(1);
    }
}

/// An active task whose agent is gone: settle it as cancelled so the run can move on.
fn mark_lost(d: &RunDir, tid: &str) {
    let child = {
        let _l = d.lock();
        let mut t = d.task(tid);
        t.status = Status::Cancelled;
        if let Some(last) = t.attempts.last_mut() {
            last.ended = Some(now());
            last.outcome = Some("lost".into());
        }
        d.save(&t);
        let _ = fs::remove_dir_all(d.outbox(tid));
        t.child
    };
    // Its sub-run may still have live workers; cancel them the usual way.
    if let Some((_, crun)) = child.as_deref().and_then(|c| c.split_once(':')) {
        self_cmd(&["cancel", "--run", crun, "--all"]);
    }
}
