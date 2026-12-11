//! The `next:` line: what the agent should do now, read from the run's state.
//!
//! Every command, wake-up and reminder ends with it, and `tree --json` carries it, so a lead
//! never has to work out its next step from the rules. The order below is the order of
//! urgency: someone waiting on the lead comes before new work, new work before cleanup.

use super::*;

/// Says how the wake-up comes, because a lead told only to end its turn may sleep or poll instead.
const WAIT: &str = "end your turn; horch wakes you when a worker writes, by typing into this pane, so do not sleep, wait or poll";

/// The lead's next step, or None once the run is closed and nothing it made is left.
pub fn lead(d: &RunDir) -> Option<String> {
    let m = d.meta();
    let (h, run) = (invoke_here(), &m.id);
    if m.closed {
        // Closed without its audit (cancel --all): close cleans up; after it, the first leftover.
        return match cleanup::recorded(d) {
            Some(left) => left.first().map(|l| l.fix.clone()),
            None => d
                .tasks()
                .iter()
                .any(|t| t.attempts.last().is_some_and(|a| a.cleaned.is_none()))
                .then(|| format!("{h} close --run {run}")),
        };
    }
    let new = d.new_mail();
    if !new.is_empty() {
        return Some(format!("{h} check --run {run}"));
    }
    if let Some((t, when)) = lead::unanswered(d).first() {
        return Some(format!(
            "{h} reply --run {run} {t} \"<answer>\"   ({t} asked {when} ago)"
        ));
    }
    let tasks = d.tasks();
    let place = |id: &str| {
        place(
            tasks
                .iter()
                .find(|t| t.id == id)
                .and_then(|t| t.attempts.last()),
        )
    };
    // A task that hit the breaker starts again only with --force.
    let start = |id: &str| {
        let force = if tasks.iter().any(|x| x.id == id && x.failures >= BREAKER) {
            " --force"
        } else {
            ""
        };
        format!("{h} start --run {run} {id} {}{force}", place(id))
    };
    if let Some(t) = lead::failed_kept(d, &new).first() {
        return Some(format!(
            "{h} read --run {run} {t}, then retry with {} or discard with {h} clean --run {run} {t}",
            start(t)
        ));
    }
    if let Some(t) = tasks
        .iter()
        .find(|t| t.status.active() && t.blocked_notified)
    {
        let t = &t.id;
        return Some(format!(
            "{h} read --run {run} {t}, then have the human answer its dialog in its pane, or {h} cancel --run {run} {t}   ({t} waits at a dialog)"
        ));
    }
    let active = tasks.iter().filter(|t| t.status.active()).count();
    if active < cfg().max_active
        && let Some(t) = tasks.iter().find(|t| t.status == Status::Ready)
    {
        return Some(start(&t.id));
    }
    if active > 0 {
        return Some(WAIT.into());
    }
    // Nothing runs and nothing can start: a pending task waits on one that will not complete.
    for t in tasks.iter().filter(|t| t.status == Status::Pending) {
        for dep in &t.deps {
            let tid = &t.id;
            match tasks.iter().find(|x| &x.id == dep).map(|x| x.status) {
                None => {
                    return Some(format!(
                        "{h} add --run {run} {dep} \"<spec>\"   ({tid} waits on it)"
                    ));
                }
                Some(Status::Failed | Status::Cancelled) => {
                    return Some(format!(
                        "{} to retry what {tid} waits on, or {h} cancel --run {run} {tid}",
                        start(dep)
                    ));
                }
                _ => {}
            }
        }
    }
    let unclean: Vec<&Attempt> = tasks
        .iter()
        .filter(|t| t.status.settled())
        .filter_map(|t| t.attempts.last().filter(|a| a.cleaned.is_none()))
        .collect();
    if !unclean.is_empty() {
        // Tasks that hold each other's checkout stay through any number of plain cleans.
        let held: Vec<String> = unclean.iter().filter_map(|a| cleanup::held(d, a)).collect();
        return Some(match held.first() {
            Some(cmd) if held.len() == unclean.len() => format!(
                "{cmd} if that task joined the checkout it shares (no record says which did); otherwise the same on the other task"
            ),
            _ => format!("{h} clean --run {run}"),
        });
    }
    if tasks.is_empty() {
        return Some(format!("{h} add --run {run} <id> \"<spec>\""));
    }
    let Some(p) = &m.parent else {
        return Some(format!("{h} close --run {run}"));
    };
    let done = format!("{h} done --run {} --task {}", p.run, p.task);
    let unmet: Vec<String> = tasks
        .iter()
        .filter(|t| t.status != Status::Completed)
        .map(|t| format!("{} {}", t.id, t.status.as_str()))
        .collect();
    Some(if unmet.is_empty() {
        format!("{done} --outcome succeeded \"<summary>\"   (every sub-task completed)")
    } else {
        format!(
            "{done} --outcome failed \"<why>\", or --outcome succeeded \"<summary>\" if the task is met without them   (every sub-task settled; {})",
            unmet.join(", ")
        )
    })
}

/// A worker's next step after it wrote to its lead, from its task's status.
pub fn worker(status: Status) -> &'static str {
    match status {
        Status::Waiting => "end your turn; the answer arrives in this pane",
        s if s.settled() => "end your turn",
        _ => {
            "end your turn unless you can go on without an answer; your coordinator's reply arrives in this pane"
        }
    }
}

/// Print the lead's next line, if there is one.
pub fn print(d: &RunDir) {
    if let Some(n) = lead(d) {
        println!("next: {n}");
    }
}

/// Where a retry of a task goes: the checkout it joined, or the repository it used.
pub fn place(last: Option<&Attempt>) -> String {
    match last {
        Some(a) if a.joined.is_some() => {
            format!("--join {}", a.joined.as_deref().unwrap_or_default())
        }
        Some(a) => format!("--repo {}", quote(&a.repo)),
        None => "--repo <path>".into(),
    }
}
