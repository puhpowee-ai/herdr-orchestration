//! Keeping the lead's attention without a daemon.
//!
//! horch knows what the lead has not read (mail/new) and which workers wait for an answer
//! (status waiting, question read). It tells the lead when mail arrives and,
//! each time the lead ends a turn with something still open, reminds it, at most
//! `REMINDERS` times for the same thing. Every hook event also retries deliveries that a
//! missed event left behind. Nothing runs between events.

use super::*;

/// Reminders for the same unread mail or the same unanswered question.
const REMINDERS: u32 = 3;
/// Queued for this long, a delivery counts as missed by its event and the sweep retries it.
const MISSED_SECS: u64 = 30;

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct State {
    /// Newest mail the lead was told about.
    pointed: String,
    /// Reminders sent since then.
    reminders: u32,
    /// The lead has had a turn since it was last told.
    worked: bool,
    /// Reminders sent per unanswered question.
    asked: BTreeMap<String, u32>,
    /// Reminders sent per failed task the lead has not cleaned or retried.
    failed: BTreeMap<String, u32>,
}

fn path(d: &RunDir) -> PathBuf {
    d.0.join("lead.json")
}

fn load(d: &RunDir) -> State {
    rj(&path(d)).unwrap_or_default()
}

/// Mail arrived after the newest the lead was told about.
fn untold(s: &State, new: &[String]) -> bool {
    new.last()
        .is_some_and(|last| s.pointed.as_str() < last.as_str())
}

/// "question from a, done from b" for the unread mail, and the age of the oldest.
fn unread_summary(d: &RunDir, new: &[String]) -> String {
    let mails: Vec<Mail> = new
        .iter()
        .filter_map(|f| rj(&d.0.join("mail/new").join(f)))
        .collect();
    let mut what: Vec<String> = mails
        .iter()
        .map(|m| format!("{} from {}", m.typ, m.task))
        .collect();
    what.dedup();
    let age = mails
        .first()
        .and_then(|m| survey::ago(&m.at))
        .map(|a| format!(", oldest {a} ago"))
        .unwrap_or_default();
    format!("{}{age}", what.join(", "))
}

/// Tasks waiting for an answer to a question the lead has read (reply ends the wait): (task, asked how long ago).
pub fn unanswered(d: &RunDir) -> Vec<(String, String)> {
    let mails = |dir: &str| -> Vec<Mail> {
        let p = d.0.join(dir);
        ls(&p).iter().filter_map(|f| rj(&p.join(f))).collect()
    };
    let (unread, read) = (mails("mail/new"), mails("mail/cur"));
    d.tasks()
        .into_iter()
        .filter(|t| t.status == Status::Waiting)
        .filter(|t| !unread.iter().any(|m| m.task == t.id && m.typ == "question"))
        .map(|t| {
            let when = read
                .iter()
                .rev()
                .find(|m| m.task == t.id && m.typ == "question")
                .and_then(|m| survey::ago(&m.at))
                .unwrap_or_else(|| "a while".into());
            (t.id, when)
        })
        .collect()
}

/// Failed tasks whose report the lead has read and whose worktree it has not cleaned or retried.
pub fn failed_kept(d: &RunDir, new: &[String]) -> Vec<String> {
    let unread: Vec<Mail> = new
        .iter()
        .filter_map(|f| rj(&d.0.join("mail/new").join(f)))
        .collect();
    d.tasks()
        .into_iter()
        .filter(|t| t.status == Status::Failed)
        .filter(|t| t.attempts.last().is_some_and(|a| a.cleaned.is_none()))
        .filter(|t| !unread.iter().any(|m| m.task == t.id && m.typ == "done"))
        .map(|t| t.id)
        .collect()
}

/// The lead pane still runs the lead: herdr does not report another session there.
fn lead_present(meta: &Run) -> bool {
    match (
        &meta.lead_session,
        survey::session_of(&meta.lead_machine, &meta.lead_pane),
    ) {
        (Some(was), Some(now)) => *was == now,
        _ => true,
    }
}

fn say(meta: &Run, text: &str) -> Option<bool> {
    if !lead_present(meta) {
        return None;
    }
    let working = agent_status(&meta.lead_machine, &meta.lead_pane) == "working";
    let sent = prompt(&meta.lead_machine, &meta.lead_pane, text, true) == Delivery::Sent;
    retro::event(
        "wake",
        serde_json::json!({"run": meta.id, "bytes": text.len(), "sent": sent}),
    );
    sent.then_some(working)
}

/// "\nnext: ..." for text typed into the lead's pane.
fn next_line(d: &RunDir) -> String {
    next::lead(d)
        .map(|n| format!("\nnext: {n}"))
        .unwrap_or_default()
}

/// New mail arrived (or a hook found mail the lead was never told about). Call under the run lock.
pub fn mail_arrived(d: &RunDir) {
    let new = d.new_mail();
    let mut s = load(d);
    let Some(last) = new.last().filter(|_| untold(&s, &new)) else {
        return;
    };
    let meta = d.meta();
    let text = format!(
        "[horch] {} unread message(s) in run {}: {}.{}",
        new.len(),
        meta.id,
        unread_summary(d, &new),
        next_line(d)
    );
    if let Some(working) = say(&meta, &text) {
        s.pointed = last.clone();
        s.reminders = 0;
        // A lead told while working reads it in the turn under way.
        s.worked = working;
        wj(&path(d), &s);
    }
}

/// The lead started working: if something was open, its turn counts as seen.
pub fn lead_working(d: &RunDir) {
    let mut s = load(d);
    let new = d.new_mail();
    if !s.worked
        && (!new.is_empty() || !unanswered(d).is_empty() || !failed_kept(d, &new).is_empty())
    {
        s.worked = true;
        wj(&path(d), &s);
    }
}

/// The lead ended a turn. Tell it about new mail, or remind it of what it left open.
pub fn turn_ended(d: &RunDir) {
    let new = d.new_mail();
    let mut s = load(d);
    if untold(&s, &new) {
        return mail_arrived(d);
    }
    let waiting = unanswered(d);
    s.asked.retain(|t, _| waiting.iter().any(|(w, _)| w == t));
    let failed = failed_kept(d, &new);
    s.failed.retain(|t, _| failed.contains(t));
    if !s.worked {
        wj(&path(d), &s);
        return;
    }
    let meta = d.meta();
    let mut lines = vec![];
    if !new.is_empty() && s.reminders < REMINDERS {
        lines.push(format!(
            "{} message(s) are still unread after your last turn: {}.",
            new.len(),
            unread_summary(d, &new)
        ));
    }
    let mut asked = vec![];
    for (t, when) in &waiting {
        if s.asked.get(t).copied().unwrap_or(0) < REMINDERS {
            lines.push(format!(
                "{t} asked you a question {when} ago and is waiting."
            ));
            asked.push(t.clone());
        }
    }
    let mut reminded = vec![];
    for t in &failed {
        if s.failed.get(t).copied().unwrap_or(0) < REMINDERS {
            lines.push(format!(
                "{t} failed and its worktree and pane are kept for you."
            ));
            reminded.push(t.clone());
        }
    }
    if lines.is_empty() {
        s.worked = false;
        wj(&path(d), &s);
        return;
    }
    let text = format!(
        "[horch] Reminder for run {}:\n{}{}",
        meta.id,
        lines.join("\n"),
        next_line(d)
    );
    if let Some(working) = say(&meta, &text) {
        if !new.is_empty() {
            s.reminders += 1;
        }
        for t in asked {
            *s.asked.entry(t).or_default() += 1;
        }
        for t in reminded {
            *s.failed.entry(t).or_default() += 1;
        }
        s.worked = working;
        wj(&path(d), &s);
    }
}

fn queued_since(dir: &Path) -> Option<u64> {
    ls(dir)
        .iter()
        .filter_map(|f| fs::metadata(dir.join(f)).ok()?.modified().ok())
        .min()
        .and_then(|t| t.elapsed().ok())
        .map(|e| e.as_secs())
}

/// Retry what an event missed: replies queued for an idle worker, mail the lead was never
/// told about, cleanup of a worker that was busy when its report was read. Runs on every
/// hook event and heartbeat tick; touches herdr only for runs with something pending.
pub fn sweep() {
    for run in ls(&cfg().runs) {
        let d = RunDir(cfg().runs.join(&run));
        let open = rj::<Run>(&d.0.join("run.json")).is_some_and(|m| !m.closed);
        if !open {
            continue;
        }
        heartbeat::ensure(&run);
        cleanup::retry_deferred(&d);
        let late: Vec<String> = ls(&d.0.join("outbox"))
            .into_iter()
            .filter(|t| queued_since(&d.outbox(t)).is_some_and(|s| s >= MISSED_SECS))
            .collect();
        let unpointed = untold(&load(&d), &d.new_mail());
        if late.is_empty() && !unpointed {
            continue;
        }
        let _l = d.lock();
        for tid in late {
            let Some(t) = rj::<Task>(&d.task_path(&tid)) else {
                continue;
            };
            let Some(at) = t.attempts.last() else {
                continue;
            };
            if t.status.active() && ready_for_input(&agent_status(&at.machine, &at.agent)) {
                deliver_outbox(&d, &t, true);
            }
        }
        if unpointed {
            mail_arrived(&d);
        }
    }
}
