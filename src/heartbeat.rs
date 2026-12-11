//! One small process per open run that turns quiet stalls into mail for the lead.
//!
//! herdr has no timer events, so a run where the lead and every worker are quiet would
//! otherwise wait forever. Every HORCH_HEARTBEAT_SECS the heartbeat retries missed
//! deliveries and looks for three stalls, each told to the lead once per stretch:
//! a working worker whose screen has not changed, a message that has not reached its
//! worker, and a worker left at a dialog. A run with nothing wrong costs the lead nothing.
//! It also reads each working worker's checkout again for the sidebar, which hook events alone
//! update only when the worker's status changes.
//! The heartbeat exits when its run closes; hook events restart it if it is gone.

use super::*;
use std::hash::{DefaultHasher, Hash};
use std::os::unix::process::CommandExt;

fn secs(var: &str, default: u64) -> u64 {
    std::env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

pub fn enabled() -> bool {
    std::env::var("HORCH_HEARTBEAT").as_deref() != Ok("0")
}

fn pid_path(d: &RunDir) -> PathBuf {
    d.0.join("heartbeat.pid")
}

fn recorded_pid(d: &RunDir) -> Option<u32> {
    fs::read_to_string(pid_path(d)).ok()?.trim().parse().ok()
}

/// The heartbeat of `run` is alive: its pid runs `horch _heartbeat --run <run>`.
pub fn alive(d: &RunDir, run: &str) -> bool {
    let Some(pid) = recorded_pid(d) else {
        return false;
    };
    let mut ps = Command::new("ps");
    ps.args(["-o", "command=", "-p", &pid.to_string()]);
    super::run(ps, None)
        .stdout
        .contains(&format!("_heartbeat --run {run}"))
}

/// Start the run's heartbeat unless one is alive. Detached: it outlives the caller.
pub fn ensure(run: &str) {
    if !enabled() {
        return;
    }
    let d = RunDir(cfg().runs.join(run));
    // Two hook events at once would otherwise both start one.
    let _l = d.lock();
    if alive(&d, run) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let child = Command::new(exe)
        .args(["_heartbeat", "--run", run])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
    if let Ok(c) = child {
        let _ = fs::write(pid_path(&d), c.id().to_string());
    }
}

/// What the heartbeat remembers about a task between ticks.
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Watch {
    /// Fingerprint of the worker's screen and when it last changed.
    screen: u64,
    changed: u64,
    told_stalled: bool,
    blocked_since: u64,
    told_blocked: bool,
    /// Oldest queued message the lead was told is not delivered.
    told_queued: String,
    /// The account the lead was told is near a limit, until it has room again.
    told_account: String,
}

/// The screen without what changes while nothing happens: the status line with its timer,
/// spinner verbs and token counts, and every digit.
fn fingerprint(screen: &str) -> u64 {
    let mut h = DefaultHasher::new();
    for line in screen.lines().filter(|l| !l.contains("esc to interrupt")) {
        line.chars()
            .filter(|c| c.is_alphabetic() || c.is_whitespace())
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .hash(&mut h);
    }
    h.finish()
}

/// A working worker's checkout to read for the sidebar: machine, pane, path and base.
type Checkout = (String, String, String, Option<String>);

/// One look at one run. Call under the run lock. Returns the checkouts to read after it.
fn tick_run(d: &RunDir) -> Vec<Checkout> {
    let mut checkouts = vec![];
    let run = d.meta().id;
    let (stall, queued, blocked) = (
        secs("HORCH_STALL_SECS", 600),
        secs("HORCH_QUEUED_SECS", 300),
        secs("HORCH_BLOCKED_SECS", 600),
    );
    let now = (nanos() / 1_000_000_000) as u64;
    let h = invoke_here();
    let wd = d.0.join("watch");
    // Each machine's accounts, read at most once per tick and only for a working worker that has one.
    let mut pools: BTreeMap<String, Option<Vec<accounts::Account>>> = BTreeMap::new();
    for mut t in d.tasks() {
        let id = t.id.clone();
        let path = wd.join(format!("{id}.json"));
        let Some(at) = t.attempts.last().filter(|_| t.status.active()) else {
            let _ = fs::remove_file(&path);
            continue;
        };
        let mut w: Watch = rj(&path).unwrap_or_default();
        let status = agent_status(&at.machine, &at.agent);
        // A dialog the hook never heard close: herdr says the worker moved on.
        if t.blocked_notified && matches!(status.as_str(), "working" | "idle" | "done") {
            t.blocked_notified = false;
            d.save(&t);
        }

        if status == "working"
            && let Some(p) = &at.path
        {
            checkouts.push((
                at.machine.clone(),
                at.pane.clone(),
                p.clone(),
                at.base.clone(),
            ));
        }

        if status == "working" && t.status != Status::Waiting {
            let screen = hx(
                &at.machine,
                &[
                    "agent",
                    "read",
                    &at.agent,
                    "--source",
                    "recent-unwrapped",
                    "--lines",
                    "80",
                ],
            );
            if screen.ok() {
                let f = fingerprint(&screen.stdout);
                if f != w.screen || w.changed == 0 {
                    (w.screen, w.changed, w.told_stalled) = (f, now, false);
                } else if now - w.changed >= stall && !w.told_stalled {
                    w.told_stalled = true;
                    post(
                        d,
                        "escalation",
                        &t.id,
                        &format!(
                            "[heartbeat] {id} is working but its screen has not changed for {}m. Last output:\n{}\nnext: {h} read --run {run} {id}, and stop it with {h} cancel --run {run} {id} if it is stuck",
                            (now - w.changed) / 60,
                            tail_text(&at.machine, &at.pane),
                        ),
                        "heartbeat",
                    );
                }
            }
        } else {
            (w.screen, w.changed, w.told_stalled) = (0, 0, false);
        }

        if let Some(name) = at.account.as_ref().filter(|_| status == "working") {
            let pool = pools
                .entry(at.machine.clone())
                .or_insert_with(|| accounts::read(Some(d), &at.machine));
            if let Some(p) = pool.as_deref() {
                let model = at.choice.model.as_deref();
                match accounts::near_limit(
                    p,
                    &at.kind,
                    model,
                    name,
                    &at.machine,
                    &at.pane,
                    now as f64,
                ) {
                    Some(text) if w.told_account != *name => {
                        w.told_account = name.clone();
                        post(
                            d,
                            "escalation",
                            &t.id,
                            &format!("[heartbeat] {id} {text}"),
                            "heartbeat",
                        );
                    }
                    Some(_) => {}
                    None => w.told_account.clear(),
                }
            }
        }

        if status == "blocked" {
            if w.blocked_since == 0 {
                w.blocked_since = now;
            } else if now - w.blocked_since >= blocked && !w.told_blocked {
                w.told_blocked = true;
                post(
                    d,
                    "escalation",
                    &t.id,
                    &format!(
                        "[heartbeat] {id} has waited at a dialog for {}m.\nnext: {h} tree --run {run}   (it may be the human's call)",
                        (now - w.blocked_since) / 60
                    ),
                    "heartbeat",
                );
            }
        } else {
            (w.blocked_since, w.told_blocked) = (0, false);
        }

        let od = d.outbox(&t.id);
        match ls(&od).into_iter().next() {
            Some(f)
                if f != w.told_queued
                    && fs::metadata(od.join(&f))
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|m| m.elapsed().ok())
                        .is_some_and(|e| e.as_secs() >= queued) =>
            {
                post(
                    d,
                    "escalation",
                    &t.id,
                    &format!(
                        "[heartbeat] A message queued for {id} has not reached it for over {}m (it is {status}). It goes out when {id} is idle.\nnext: {h} read --run {run} {id}",
                        queued / 60
                    ),
                    "heartbeat",
                );
                w.told_queued = f;
            }
            None => w.told_queued.clear(),
            _ => {}
        }

        let _ = fs::create_dir_all(&wd);
        wj(&path, &w);
    }
    checkouts
}

/// horch _heartbeat --run R [--once]
pub fn cmd_heartbeat(mut a: Args) {
    let run = a.opt("--run").unwrap_or_else(|| die("--run is required"));
    let once = a.flag("--once");
    let every = Duration::from_secs(secs("HORCH_HEARTBEAT_SECS", 60).max(1));
    loop {
        if !once {
            std::thread::sleep(every);
        }
        let d = RunDir(cfg().runs.join(&run));
        let open = rj::<Run>(&d.0.join("run.json")).is_some_and(|m| !m.closed);
        if !open {
            let _ = fs::remove_file(pid_path(&d));
            return;
        }
        if !once && recorded_pid(&d) != Some(std::process::id()) {
            return; // another heartbeat took over
        }
        lead::sweep();
        let checkouts = {
            let _l = d.lock();
            tick_run(&d)
        };
        for (machine, pane, path, base) in checkouts {
            sidebar::report_checkout(&machine, &pane, &path, base.as_deref());
        }
        if once {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fingerprint;

    #[test]
    fn fingerprint_ignores_timers_and_spinners() {
        let a = "Reading src/main.rs\n✻ Cogitating… (5m 3s · ↓ 2.3k tokens · esc to interrupt)\n";
        let b = "Reading src/main.rs\n✶ Pondering… (6m 9s · ↓ 2.9k tokens · esc to interrupt)\n";
        assert_eq!(fingerprint(a), fingerprint(b));
        let codex1 = "• Ran cargo test\n• Working (5m 03s • esc to interrupt)\n";
        let codex2 = "• Ran cargo test\n• Working (7m 41s • esc to interrupt)\n";
        assert_eq!(fingerprint(codex1), fingerprint(codex2));
        assert_ne!(
            fingerprint("Reading src/main.rs\n"),
            fingerprint("Reading src/main.rs\nEditing src/lead.rs\n")
        );
    }
}
