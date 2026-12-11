//! Finishing: remove what a run made, and say what stays and why.
//!
//! Workers leave checkouts, workspaces and branches behind, sub-runs leave their own, and a
//! lead that finishes many runs should not have to hunt for them. `close` goes down the run
//! tree, removes everything it safely can, and ends with an audit: one line per thing that
//! stays, with what it is, where, why, and the command that would finish the job. Anything
//! horch could not check is listed as unknown, never as clean. The audit of each run is kept
//! in its directory, so `doctor` and the `next:` line read the same facts later.

use super::*;
use std::collections::BTreeSet;

/// The audit of one run, written by every close.
const AUDIT: &str = "leftovers.json";
/// Grant that lets close delete merged remote branches the run's workers pushed.
pub const DELETE_MERGED: &str = "delete merged branches";

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum What {
    Checkout,
    Branch,
    RemoteBranch,
    Workspace,
    Task,
    Run,
}

/// Why something stays. Only `Unknown` and `Unreachable` mean horch could not look.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    Uncommitted,
    /// Commits found nowhere else: on no remote, no other branch, not in origin's default branch.
    Unmerged,
    /// hwt refuses to drop ignored files, such as build output, without --force.
    IgnoredFiles,
    /// An agent, setup, or another worktree still uses it.
    InUse,
    /// Merged, but the run's grants do not allow deleting a remote branch.
    NotGranted,
    /// The checkout's path now holds something else, which horch leaves alone.
    Replaced,
    /// Messages to the lead that nobody read.
    Unread,
    Open,
    Unreachable,
    Unknown,
}

/// One thing a run made that is still there.
#[derive(Serialize, Deserialize, Clone)]
pub struct Leftover {
    pub what: What,
    /// A path, branch, workspace id or run id.
    pub at: String,
    /// The machine it is on.
    pub host: String,
    pub run: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The repository of a branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub why: Why,
    pub detail: String,
    /// The command that would finish the job, or what to do first.
    pub fix: String,
}

/// Why a checkout was not removed.
pub struct Kept {
    pub why: Why,
    pub detail: String,
    /// The command that frees it, when cleaning again would only keep it again.
    pub fix: Option<String>,
}

impl Kept {
    pub fn new(why: Why, detail: impl Into<String>) -> Kept {
        Kept {
            why,
            detail: detail.into(),
            fix: None,
        }
    }
}

/// What finishing a run tree did and left.
#[derive(Serialize, Deserialize, Default)]
pub struct Closing {
    pub cleaned: Vec<String>,
    pub left: Vec<Leftover>,
    /// Worktrees of the run's repositories that appeared during the run and that horch did
    /// not make: perhaps a worker's subagents', perhaps someone else's. horch leaves them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub appeared: Vec<String>,
}

pub fn host_name(machine: &str) -> String {
    if machine.is_empty() {
        cfg().host.clone()
    } else {
        machine.to_string()
    }
}

/// A machine that did not answer, or a local failure horch cannot explain.
pub fn failed(machine: &str, code: i32) -> Why {
    if !machine.is_empty() && code == 255 {
        Why::Unreachable
    } else {
        Why::Unknown
    }
}

/// `git ...` as the user would type it, on another machine prefixed with where.
fn on(machine: &str, cmd: String) -> String {
    if machine.is_empty() {
        cmd
    } else {
        format!("on {machine}: {cmd}")
    }
}

// ---------- one attempt ----------

/// Prints what sits at a checkout's path when it is not the attempt's checkout. $1 path, $2 repo, $3 branch.
pub const OCCUPANT: &str = concat!(include_str!("checkout.sh"), r#"occupant "$@""#);

/// The attempt's path holds something else: remove nothing there and delete no branch.
/// --force forgets the attempt's checkout; close then judges its branch on its own.
pub fn replaced(at: &Attempt, what: &str, force: bool) -> Result<Removed, Kept> {
    let p = at.path.as_deref().unwrap_or_default();
    if force {
        return Ok(Removed {
            msg: format!("left {p} alone: it now holds {what}; forgot this attempt's checkout"),
            branch_kept: true,
        });
    }
    Err(Kept::new(
        Why::Replaced,
        format!(
            "{p} now holds {what}, not this run's checkout of {}; horch leaves it alone",
            at.branch
        ),
    ))
}

pub fn unconfirmed(at: &Attempt) -> Kept {
    Kept::new(
        Why::Unknown,
        format!(
            "could not read repository {} to confirm {} is this run's checkout",
            at.repo,
            at.path.as_deref().unwrap_or_default()
        ),
    )
}

/// True only when the machine answered and the path does not exist; an unreachable machine is not proof.
pub fn checkout_gone(machine: &str, path: &str) -> bool {
    if machine.is_empty() {
        return !Path::new(path).exists();
    }
    sh(
        machine,
        r#"[ -e "$1" ] && echo present || echo gone"#,
        &[path],
    )
    .stdout
    .trim()
        == "gone"
}

/// A checkout deleted by hand stays registered in git, which keeps its branch "checked out" in
/// a folder that is gone. Drop that one registration, or say why it stays.
fn unregister(at: &Attempt, path: &str) -> String {
    if at.repo.is_empty() {
        return String::new();
    }
    let r = sh(
        &at.machine,
        r#"r=${1/#\~/$HOME}
git -C "$r" worktree list --porcelain | grep -Fqx "worktree $2" || exit 0
git -C "$r" worktree remove "$2" && echo removed"#,
        &[&at.repo, path],
    );
    match (r.ok(), r.stdout.trim()) {
        (true, "removed") => "; dropped its git worktree registration".into(),
        (true, _) => String::new(),
        (false, _) => format!("; its git worktree registration stays: {}", r.both().trim()),
    }
}

/// A joined attempt leaves the checkout to its owner: closing its tab ends it. A tab that was
/// not recorded is found from the pane.
fn close_tab(at: &Attempt) -> Result<Removed, Kept> {
    let tab = match at.tab.clone() {
        Some(tab) => tab,
        None => {
            let r = hx(&at.machine, &["pane", "get", &at.pane]);
            let tab = serde_json::from_str::<serde_json::Value>(&r.stdout)
                .ok()
                .and_then(|v| Some(json_at(&v, &["result", "pane", "tab_id"])?.as_str()?.into()));
            match tab {
                Some(tab) => tab,
                None if r.both().contains("pane_not_found") => {
                    return Ok(Removed {
                        msg: format!("its pane {} is already gone", at.pane),
                        branch_kept: at.joined.is_none(),
                    });
                }
                None => {
                    return Err(Kept::new(
                        failed(&at.machine, r.code),
                        format!(
                            "could not find the tab of pane {}: {}",
                            at.pane,
                            r.both().trim()
                        ),
                    ));
                }
            }
        }
    };
    let r = hx(&at.machine, &["tab", "close", &tab]);
    if !r.ok() && !r.both().contains("tab_not_found") {
        return Err(Kept::new(
            failed(&at.machine, r.code),
            format!("closing tab {tab} failed: {}", r.both().trim()),
        ));
    }
    let whose = at
        .joined
        .as_deref()
        .map_or("the shared".into(), |o| format!("{o}'s"));
    Ok(Removed {
        msg: format!("closed its tab in {whose} checkout"),
        branch_kept: at.joined.is_none(),
    })
}

/// Other tasks whose uncleaned attempts record the checkout of `at`, whatever else their fields
/// say, and whether each is marked as joined: an older horch that rewrites a task file drops
/// the fields that mark a joined attempt, which must not make a shared checkout look unshared.
fn sharers(d: &RunDir, at: &Attempt) -> Vec<(String, bool)> {
    let Some(path) = at.path.as_deref() else {
        return vec![];
    };
    let same = |p: &str| p.trim_end_matches('/') == path.trim_end_matches('/');
    d.tasks()
        .into_iter()
        .filter_map(|t| {
            let g = t.attempts.iter().find(|g| {
                g.agent != at.agent
                    && g.cleaned.is_none()
                    && g.machine == at.machine
                    && g.path.as_deref().is_some_and(same)
            })?;
            Some((t.id.clone(), g.joined.is_some()))
        })
        .collect()
}

/// When `at` shares its checkout with tasks of which none is recorded as joined, the two hold
/// each other: horch cannot tell the owner from the guest, and cleaning keeps both. Returns the
/// command that closes only this attempt's tab and lets the other task remove the checkout.
/// A sharer recorded as joined is the guest, so `at` owns the checkout and waits for it.
pub fn held(d: &RunDir, at: &Attempt) -> Option<String> {
    if at.joined.is_some() || at.tab.is_some() {
        return None;
    }
    let sharers = sharers(d, at);
    if sharers.is_empty() || sharers.iter().any(|(_, joined)| *joined) {
        return None;
    }
    let m = d.meta();
    let tid = at
        .agent
        .strip_suffix(&format!("-{}", m.tag))
        .unwrap_or(&at.agent);
    Some(format!(
        "{} clean --run {} {tid} --force",
        invoke_here(),
        m.id
    ))
}

/// Tasks in the order cleaning goes: those working in another task's checkout before its owner.
fn guests_first(d: &RunDir) -> Vec<Task> {
    let mut tasks = d.tasks();
    tasks.sort_by_key(|t| t.attempts.last().is_none_or(|a| a.joined.is_none()));
    tasks
}

pub fn remove_attempt(d: &RunDir, at: &Attempt, force: bool) -> Result<Removed, Kept> {
    accounts::remove_env_file(&at.machine, at.env_file.as_deref());
    let sharers = sharers(d, at);
    let held = held(d, at);
    let removed = match at.path.as_deref() {
        _ if at.joined.is_some() || at.tab.is_some() => close_tab(at)?,
        // Without the record of a join, horch cannot tell which task owns the checkout. The
        // lead can: --force on the one that joined closes its tab and leaves the checkout.
        _ if held.is_some() && force => close_tab(at)?,
        _ if !sharers.is_empty() => {
            let path = at.path.as_deref().unwrap_or_default();
            let ids: Vec<&str> = sharers.iter().map(|(id, _)| id.as_str()).collect();
            let mut kept = Kept::new(
                Why::InUse,
                format!(
                    "{} still work(s) in {path}; it goes once they are cleaned",
                    ids.join(", ")
                ),
            );
            if let Some(cmd) = held {
                kept.detail += &format!(
                    ". No record says which of them joined it (an older horch drops that record); \
                     if this task joined it, {cmd} closes only its tab"
                );
                kept.fix = Some(format!(
                    "on the task that joined the checkout: {cmd} (closes only its tab)"
                ));
            }
            return Err(kept);
        }
        // A checkout that is already gone has nothing left to remove; asking the backend
        // would fail on every clean and keep the task "not cleaned" forever.
        Some(p) if checkout_gone(&at.machine, p) => Removed {
            msg: format!("{p} is already gone{}", unregister(at, p)),
            branch_kept: false,
        },
        _ => wt_rm(d, at, force)?,
    };
    // The pane is gone, so its note on the worker machine would only misroute a later pane.
    if !at.machine.is_empty() {
        sh(
            &at.machine,
            r#"rm -f ~/.local/state/horch/remote/panes/"$1""#,
            &[&at.pane.replace(':', "_")],
        );
    }
    Ok(removed)
}

pub fn mark_cleaned(d: &RunDir, tid: &str, n: u32, removed: &Removed) {
    let _l = d.lock();
    let mut t = d.task(tid);
    if let Some(at) = t.attempts.iter_mut().find(|a| a.n == n) {
        at.cleaned = Some(now());
        at.branch_kept = removed.branch_kept;
    }
    d.save(&t);
}

/// Remove the checkout of a settled task's last attempt, keeping what would be lost.
/// None when there is nothing to clean. Does not go into a sub-run.
fn clean_attempt(d: &RunDir, t: &Task, force: bool) -> Option<Result<String, Kept>> {
    let at = t.attempts.last()?;
    if !t.status.settled() || at.cleaned.is_some() {
        return None;
    }
    Some(remove_attempt(d, at, force).map(|removed| {
        mark_cleaned(d, &t.id, at.n, &removed);
        removed.msg
    }))
}

/// Clean a settled task: first the sub-run it led, then its own checkout.
pub fn clean_task(d: &RunDir, t: &Task, force: bool) -> Option<Result<String, Kept>> {
    let sub = t.child.as_deref().filter(|_| t.status.settled()).map(|c| {
        let closing = finish_child(d, c);
        let run = c.split_once(':').map_or(c, |(_, r)| r);
        match closing.left.len() {
            0 => format!("sub-run {run} cleaned; "),
            n => format!(
                "sub-run {run} left {n} thing(s), listed by {} doctor; ",
                invoke_here()
            ),
        }
    });
    let own = clean_attempt(d, t, force);
    match (sub, own) {
        (Some(s), Some(Ok(msg))) => Some(Ok(s + &msg)),
        (Some(s), None) => Some(Ok(s.trim_end_matches("; ").to_string())),
        (_, own) => own,
    }
}

/// Clean every settled task of a run. Returns (task, result) per task tried.
pub fn clean_run(d: &RunDir, force: bool) -> Vec<(String, Result<String, Kept>)> {
    guests_first(d)
        .into_iter()
        .filter_map(|t| Some((t.id.clone(), clean_task(d, &t, force)?)))
        .collect()
}

/// The lead read the report while the worker was busy: hook events and the heartbeat call
/// this until the worker is idle and its cleanup ran, once.
pub fn retry_deferred(d: &RunDir) {
    let due: Vec<Task> = d
        .tasks()
        .into_iter()
        .filter(|t| {
            t.status == Status::Completed
                && t.attempts
                    .last()
                    .is_some_and(|a| a.clean_due && a.cleaned.is_none())
        })
        .collect();
    if due.is_empty() {
        return;
    }
    // Events arrive in bursts; one cleaner per run is enough.
    let Ok(lock) = File::create(d.0.join(".cleanup.lock")) else {
        return;
    };
    if lock.try_lock().is_err() {
        return;
    }
    for t in due {
        let at = t.attempts.last().expect("filtered");
        if agent_status(&at.machine, &at.agent) == "working" {
            continue;
        }
        if let Some(Err(_)) = clean_task(d, &t, false) {
            // It needs the lead now; close and the next: line take it from here.
            let _l = d.lock();
            let mut t = d.task(&t.id);
            if let Some(a) = t.attempts.last_mut() {
                a.clean_due = false;
            }
            d.save(&t);
        }
    }
    workspaces::close_idle();
}

// ---------- branches ----------

/// Per branch whose checkout is gone: delete the local branch once nothing would be lost, and
/// check the remote branch. $1 repo, $2 branch, $3 check the remote branch, $4 may delete it.
/// Prints "local <state>" and "remote <state>".
const BRANCH: &str = concat!(
    include_str!("merged.sh"),
    r#"
r=${1/#\~/$HOME}; br=$2
g() { git -C "$r" "$@" 2>/dev/null; }
if ! g rev-parse --git-dir >/dev/null; then echo "local unknown"; echo "remote unknown"; exit; fi
fetched=1; g fetch -q --prune origin || fetched=0
ref=refs/heads/$br
wt=$(g worktree list --porcelain | grep -B2 -Fx "branch $ref" | sed -n 's/^worktree //p' | head -n 1)
if ! g show-ref --verify --quiet "$ref"; then echo "local absent"
elif [ -n "$wt" ]; then echo "local checked-out $wt"
# Remote-tracking refs and origin's default branch count only after the fetch above answered.
elif [ -n "$(g for-each-ref --contains "$ref" --format='%(refname)' refs/heads/ | grep -vx "$ref")" ] ||
     { [ $fetched = 1 ] && { [ -n "$(g for-each-ref --contains "$ref" refs/remotes/)" ] || merged "$ref"; }; }; then
  if g branch -D "$br" >/dev/null; then echo "local deleted"; else echo "local unknown"; fi
elif [ $fetched = 1 ]; then echo "local unmerged"
else echo "local unknown"; fi
if [ "$3" != 1 ]; then echo "remote skip"
elif [ $fetched = 0 ]; then echo "remote unknown"
elif ! g show-ref --verify --quiet "refs/remotes/origin/$br"; then echo "remote absent"
elif merged "refs/remotes/origin/$br"; then
  # The lease: a push that landed since the fetch keeps the branch.
  if [ "$4" != 1 ]; then echo "remote merged"
  elif g push -q origin --force-with-lease="$br:$(g rev-parse "refs/remotes/origin/$br")" --delete "$br"; then echo "remote deleted"
  else echo "remote undeleted"; fi
else echo "remote unmerged"; fi
"#
);

fn granted(grants: &[String]) -> bool {
    grants
        .iter()
        .any(|g| g.trim().eq_ignore_ascii_case(DELETE_MERGED))
}

/// Settle the branches of a run whose checkouts are gone. `replaced` names the tasks whose
/// checkout's path now holds something else: their branch is judged on its own.
fn branches(d: &RunDir, m: &Run, replaced: &BTreeSet<String>, c: &mut Closing) {
    let h = invoke_here();
    let tasks = d.tasks();
    let busy: BTreeSet<(&str, &str)> = tasks
        .iter()
        .filter(|t| !replaced.contains(&t.id))
        .flat_map(|t| &t.attempts)
        .filter(|a| a.cleaned.is_none())
        .map(|a| (a.machine.as_str(), a.branch.as_str()))
        .collect();
    let mut seen = BTreeSet::new();
    let grant = granted(&m.grants);
    for (t, a) in tasks
        .iter()
        .flat_map(|t| t.attempts.iter().map(move |a| (t, a)))
    {
        // horch names its branches horch/...; another name is only ours once cleanup kept it.
        let ours = a.branch.starts_with("horch/");
        // A joined attempt's branch is its owner's, judged with the owner's attempt.
        if a.joined.is_some()
            || a.repo.is_empty()
            || !(ours || a.branch_kept)
            || busy.contains(&(a.machine.as_str(), a.branch.as_str()))
            || !seen.insert((&a.machine, &a.repo, &a.branch))
        {
            continue;
        }
        let flag = |b: bool| if b { "1" } else { "0" };
        let r = sh(
            &a.machine,
            BRANCH,
            &[&a.repo, &a.branch, flag(ours), flag(grant)],
        );
        let state = |side: &str| {
            r.stdout
                .lines()
                .find_map(|l| l.strip_prefix(side)?.strip_prefix(' '))
                .unwrap_or("unknown")
                .to_string()
        };
        let (repo, br, run) = (quote(&a.repo), &a.branch, &m.id);
        let left = |what: What, why: Why, detail: &str, fix: String| Leftover {
            what,
            at: br.clone(),
            host: host_name(&a.machine),
            run: run.clone(),
            task: Some(t.id.clone()),
            repo: Some(a.repo.clone()),
            why,
            detail: detail.into(),
            fix,
        };
        let again = format!("{h} close --run {run}");
        let unknown = if r.code == 255 && !a.machine.is_empty() {
            (Why::Unreachable, "the machine did not answer")
        } else {
            (
                Why::Unknown,
                "could not read the repository or fetch origin",
            )
        };
        let local = state("local");
        match local.as_str() {
            "deleted" => c.cleaned.push(format!("{}: deleted merged branch {br}", t.id)),
            "absent" => {}
            l if l.starts_with("checked-out ") => c.left.push(left(
                What::Branch,
                Why::InUse,
                &format!("checked out in {}", &l["checked-out ".len()..]),
                on(
                    &a.machine,
                    format!("switch that checkout to another branch or remove it, then {again}"),
                ),
            )),
            "unmerged" => c.left.push(left(
                What::Branch,
                Why::Unmerged,
                "its commits are found nowhere else",
                on(
                    &a.machine,
                    format!(
                        "push and merge it, then {again}; or discard it: git -C {repo} branch -D {br}"
                    ),
                ),
            )),
            _ => c.left.push(left(
                What::Branch,
                unknown.0,
                unknown.1,
                format!("{again} once it answers"),
            )),
        }
        let delete = on(
            &a.machine,
            format!("git -C {repo} push origin --delete {br}"),
        );
        match state("remote").as_str() {
            "deleted" => c
                .cleaned
                .push(format!("{}: deleted merged remote branch {br}", t.id)),
            "absent" | "skip" => {}
            "merged" => c.left.push(left(
                What::RemoteBranch,
                Why::NotGranted,
                &format!("merged; the run's grants do not include \"{DELETE_MERGED}\""),
                delete,
            )),
            "unmerged" => c.left.push(left(
                What::RemoteBranch,
                Why::Unmerged,
                "not merged into origin's default branch; an open pull request?",
                format!("merge or close it, then {again}"),
            )),
            "undeleted" => c.left.push(left(
                What::RemoteBranch,
                Why::Unknown,
                "merged, but deleting it on origin failed, or it moved since the check",
                delete,
            )),
            _ => c.left.push(left(
                What::RemoteBranch,
                unknown.0,
                unknown.1,
                format!("{again} once it answers"),
            )),
        }
    }
}

// ---------- worktrees horch did not make ----------

/// Each repository's worktrees when the run first started a worker in it.
const BEFORE: &str = "worktrees-before.json";

/// Prints "<path>\t<branch>" for each linked worktree of repository $1.
const WORKTREES: &str = r#"r=${1/#\~/$HOME}
git -C "$r" worktree list --porcelain | awk '
  /^worktree / { if (n++) print p "\t" b; p = substr($0, 10); b = "" }
  /^branch / { b = substr($0, 19) }
  END { if (n) print p "\t" b }' | tail -n +2"#;

fn worktrees(machine: &str, repo: &str) -> Option<Vec<(String, String)>> {
    let r = sh(machine, WORKTREES, &[repo]);
    r.ok().then(|| {
        r.stdout
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .map(|(p, b)| (p.to_string(), b.to_string()))
            .collect()
    })
}

/// Remember the repository's worktrees the first time the run starts a worker in it, so close
/// can tell which appeared since.
pub fn note_worktrees(d: &RunDir, machine: &str, repo: &str) {
    let Ok(lock) = File::create(d.0.join(".worktrees-before.lock")) else {
        return;
    };
    if lock.lock().is_err() {
        return;
    }
    let path = d.0.join(BEFORE);
    let mut before: BTreeMap<String, Vec<String>> = rj(&path).unwrap_or_default();
    let key = format!("{machine}\t{repo}");
    if before.contains_key(&key) {
        return;
    }
    if let Some(list) = worktrees(machine, repo) {
        before.insert(key, list.into_iter().map(|(p, _)| p).collect());
        wj(&path, &before);
    }
}

/// Worktrees of this run's repositories that were not there at its first start and that no
/// horch run on this machine records as a worker's checkout.
fn appeared(d: &RunDir) -> Vec<String> {
    let before: BTreeMap<String, Vec<String>> = rj(&d.0.join(BEFORE)).unwrap_or_default();
    if before.is_empty() {
        return vec![];
    }
    let trim = |p: &str| p.trim_end_matches('/').to_string();
    let horch: BTreeSet<(String, String)> = ls(&cfg().runs)
        .into_iter()
        .flat_map(|r| RunDir(cfg().runs.join(r)).tasks())
        .flat_map(|t| t.attempts)
        .filter_map(|a| Some((a.machine, trim(a.path.as_deref()?))))
        .collect();
    let mut out = vec![];
    for (key, old) in before {
        let (machine, repo) = key.split_once('\t').unwrap_or(("", &key));
        for (path, branch) in worktrees(machine, repo).unwrap_or_default() {
            if old.iter().any(|o| trim(o) == trim(&path))
                || horch.contains(&(machine.to_string(), trim(&path)))
            {
                continue;
            }
            let on = if machine.is_empty() {
                String::new()
            } else {
                format!(" on {machine}")
            };
            let branch = if branch.is_empty() {
                "detached".to_string()
            } else {
                format!("branch {branch}")
            };
            out.push(format!("{path} ({branch}) of {repo}{on}"));
        }
    }
    out
}

// ---------- the run tree ----------

/// Finish a run and every sub-run below it: mark it closed, remove what is safe to remove,
/// and record and return what stays. Running it again picks up where it stopped.
pub fn finish(d: &RunDir) -> Closing {
    {
        let _l = d.lock();
        let mut m = d.meta();
        if !m.closed {
            m.closed = true;
            d.save_meta(&m);
        } else if m.parent.is_none() {
            // Again, for a herdr that refused it the first time.
            sidebar::clear_lead(&m);
        }
    }
    let m = d.meta();
    let (h, run) = (invoke_here(), m.id.clone());
    let mut c = Closing::default();
    let unread = d.new_mail().len();
    if unread > 0 {
        c.left.push(Leftover {
            what: What::Run,
            at: run.clone(),
            host: host_name(""),
            run: run.clone(),
            task: None,
            repo: None,
            why: Why::Unread,
            detail: format!("{unread} unread message(s) to the coordinator"),
            fix: format!("{h} check --run {run}, then {h} close --run {run}"),
        });
    }
    let mut replaced = BTreeSet::new();
    for t in guests_first(d) {
        // Workers below a sub-lead go before the sub-lead's own checkout; a live sub-lead's are its own.
        if let Some(child) = t.child.as_ref().filter(|_| t.status.settled()) {
            let sub = finish_child(d, child);
            c.cleaned.extend(sub.cleaned);
            c.left.extend(sub.left);
            c.appeared.extend(sub.appeared);
        }
        let left = |what: What, at: String, host: String, why: Why, detail: String, fix| Leftover {
            what,
            at,
            host,
            run: run.clone(),
            task: Some(t.id.clone()),
            repo: None,
            why,
            detail,
            fix,
        };
        let at = t.attempts.last();
        if !t.status.settled() {
            c.left.push(left(
                What::Task,
                t.id.clone(),
                host_name(at.map_or("", |a| a.machine.as_str())),
                Why::Open,
                format!("still {}", t.status.as_str()),
                format!(
                    "{h} cancel --run {run} {}, then {h} close --run {run}",
                    t.id
                ),
            ));
            continue;
        }
        match clean_attempt(d, &t, false) {
            None => {}
            Some(Ok(msg)) => c.cleaned.push(format!("{}: {msg}", t.id)),
            Some(Err(k)) => {
                let at = at.expect("an attempt was tried");
                let path = at.path.clone().unwrap_or_else(|| at.agent.clone());
                let fix = k.fix.unwrap_or_else(|| match k.why {
                    Why::Uncommitted | Why::Unmerged => format!(
                        "look at it; to discard it, {h} clean --run {run} {} --force",
                        t.id
                    ),
                    Why::IgnoredFiles => format!(
                        "if they are build output, {h} clean --run {run} {} --force (hwt keeps the tip under refs/hwt-backup/)",
                        t.id
                    ),
                    Why::Replaced => {
                        replaced.insert(t.id.clone());
                        format!(
                            "to stop listing it, {h} clean --run {run} {} --force (removes nothing there)",
                            t.id
                        )
                    }
                    _ => format!("{h} close --run {run} again once it is free or answers"),
                });
                c.left.push(left(
                    What::Checkout,
                    path,
                    host_name(&at.machine),
                    k.why,
                    k.detail,
                    fix,
                ));
            }
        }
    }
    branches(d, &m, &replaced, &mut c);
    c.appeared.extend(appeared(d));
    // Each machine a worker ran on keeps a note that routes this run's commands here.
    let machines: BTreeSet<String> = d
        .tasks()
        .into_iter()
        .flat_map(|t| t.attempts)
        .map(|a| a.machine)
        .filter(|m| !m.is_empty())
        .collect();
    for machine in machines {
        let r = sh(
            &machine,
            r#"rm -f ~/.local/state/horch/remote/runs/"$1""#,
            &[&run],
        );
        if !r.ok() {
            c.left.push(Leftover {
                what: What::Run,
                at: format!("~/.local/state/horch/remote/runs/{run}"),
                host: machine.clone(),
                run: run.clone(),
                task: None,
                repo: None,
                why: failed(&machine, r.code),
                detail: format!("could not remove this run's note: {}", r.both().trim()),
                fix: format!("{h} close --run {run} again once {machine} answers"),
            });
        }
    }
    let idle = workspaces::close_idle();
    c.cleaned.extend(idle.closed);
    c.left
        .extend(idle.kept.into_iter().filter(|l| l.run == run));
    let own: Vec<&Leftover> = c.left.iter().filter(|l| l.run == run).collect();
    wj(&d.0.join(AUDIT), &own);
    c
}

/// Finish the sub-run `child` ("host:run") that a task of `d` led.
fn finish_child(d: &RunDir, child: &str) -> Closing {
    let Some((host, crun)) = child.split_once(':') else {
        return Closing::default();
    };
    let parent = d.meta().id;
    let h = invoke_here();
    let left = |why: Why, detail: String| Closing {
        appeared: vec![],
        cleaned: vec![],
        left: vec![Leftover {
            what: What::Run,
            at: crun.into(),
            host: host.into(),
            run: parent.clone(),
            task: None,
            repo: None,
            why,
            detail,
            fix: format!("{h} close --run {parent} again once it answers"),
        }],
    };
    if host == cfg().host {
        let cd = cfg().runs.join(crun);
        return if cd.join("run.json").is_file() {
            finish(&RunDir(cd))
        } else {
            left(Why::Unknown, "no state for this sub-run here".into())
        };
    }
    let cmd = [
        horch_on(host),
        "close".into(),
        "--run".into(),
        crun.into(),
        "--json".into(),
    ]
    .iter()
    .map(|a| quote(a))
    .collect::<Vec<_>>()
    .join(" ");
    let r = run(ssh_login(host, &cmd), None);
    match serde_json::from_str::<Closing>(r.stdout.trim()) {
        Ok(c) => c,
        Err(_) if r.code == 255 => left(Why::Unreachable, "the machine did not answer".into()),
        Err(_) => left(
            Why::Unknown,
            format!("close there failed: {}", r.both().trim()),
        ),
    }
}

/// What the last close of a run left, or None if it was never audited.
pub fn recorded(d: &RunDir) -> Option<Vec<Leftover>> {
    rj(&d.0.join(AUDIT))
}

/// Delete the state of closed runs whose audit found nothing left and that have no unread mail,
/// HORCH_PRUNE_DAYS after the audit. A run goes with every sub-run kept on this machine, and only
/// when all of them qualify; a sub-run goes only with its run, never on its own.
pub fn prune() {
    let days = cfg().prune_days;
    if days == 0 {
        return;
    }
    let runs: Vec<(String, Run)> = ls(&cfg().runs)
        .into_iter()
        .filter_map(|r| Some((r.clone(), rj(&cfg().runs.join(&r).join("run.json"))?)))
        .collect();
    let old = |r: &str| {
        let audit = cfg().runs.join(r).join(AUDIT);
        rj::<Vec<Leftover>>(&audit).is_some_and(|l| l.is_empty())
            && RunDir(cfg().runs.join(r)).new_mail().is_empty()
            && fs::metadata(&audit)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|e| e.as_secs() >= u64::from(days) * 86_400)
    };
    for (id, m) in &runs {
        if m.parent.is_some() {
            continue;
        }
        let mut tree = vec![id.clone()];
        let mut i = 0;
        while i < tree.len() {
            let below = runs
                .iter()
                .filter(|(_, c)| c.parent.as_ref().is_some_and(|p| p.run == tree[i]))
                .map(|(c, _)| c.clone());
            tree.extend(below.collect::<Vec<_>>());
            i += 1;
        }
        let all_done = tree
            .iter()
            .all(|r| runs.iter().any(|(id, m)| id == r && m.closed && old(r)));
        if all_done {
            for r in tree {
                let _ = fs::remove_dir_all(cfg().runs.join(r));
            }
        }
    }
}

// ---------- close ----------

fn describe(l: &Leftover) -> String {
    let what = match l.what {
        What::Checkout => "checkout",
        What::Branch => "branch",
        What::RemoteBranch => "remote branch",
        What::Workspace => "workspace",
        What::Task => "task",
        What::Run => "run",
    };
    let owner = match &l.task {
        Some(t) => format!("{}/{t}", l.run),
        None => l.run.clone(),
    };
    let repo = l
        .repo
        .as_ref()
        .map(|r| format!(" of {r}"))
        .unwrap_or_default();
    format!(
        "{what} {}{repo} ({owner} on {}): {}",
        l.at, l.host, l.detail
    )
}

/// Leftovers that differ only in their name, one entry for all: the names listed once and one
/// fix that takes them all, as `git branch -D` and `git push origin --delete` do.
fn grouped(left: &[Leftover]) -> Vec<Leftover> {
    fn shape(l: &Leftover) -> (What, Why, &str, &str, &str, Option<&str>, String) {
        let fix = if l.at.is_empty() {
            l.fix.clone()
        } else {
            l.fix.replace(&l.at, "\0")
        };
        (
            l.what,
            l.why,
            &l.detail,
            &l.host,
            &l.run,
            l.repo.as_deref(),
            fix,
        )
    }
    let mut groups: Vec<Vec<&Leftover>> = Vec::new();
    for l in left {
        match groups.iter_mut().find(|g| shape(g[0]) == shape(l)) {
            Some(g) => g.push(l),
            None => groups.push(vec![l]),
        }
    }
    groups
        .into_iter()
        .map(|g| {
            let mut one = g[0].clone();
            if g.len() > 1 {
                let names: Vec<&str> = g.iter().map(|l| l.at.as_str()).collect();
                one.fix = shape(g[0]).6.replace('\0', &names.join(" "));
                one.at = names.join(", ");
                let tasks: Vec<&str> = g.iter().filter_map(|l| l.task.as_deref()).collect();
                one.task = (!tasks.is_empty()).then(|| tasks.join(", "));
            }
            one
        })
        .collect()
}

/// Print an audit: one line per kind of leftover with its fix, or one line saying nothing is left.
fn print_audit(left: &[Leftover]) {
    if left.is_empty() {
        println!("nothing left: every checkout, workspace and branch the run made is gone");
        return;
    }
    println!("left {}:", left.len());
    for l in grouped(left) {
        println!("  {}\n    → {}", describe(&l), l.fix);
    }
}

pub fn doctor_line(l: &Leftover) -> (String, String) {
    let at = match &l.task {
        Some(t) => format!("{}/{t}", l.run),
        None => l.run.clone(),
    };
    (at, describe(l))
}

pub fn cmd_close(mut a: Args) {
    let argv = a.argv("close");
    let run = current_run(a.opt("--run"));
    let json = a.flag("--json");
    match a.0.first().map(String::as_str) {
        None => {}
        Some("--keep-worktrees") => die(
            "close --keep-worktrees is gone: close now removes every checkout it can without losing work. \
             To keep checkouts, do not close yet; check --keep-worktrees keeps them as you read reports",
        ),
        Some(x) => die(&format!(
            "close: unknown argument {x}; usage: close [--run R] [--json]"
        )),
    }
    forward_if_remote(&run, &argv);
    let d = RunDir::open(&run);
    let m = d.meta();
    let h = invoke_here();
    if let Some(p) = m.parent.as_ref().filter(|_| !m.closed) {
        die(&format!(
            "{run} is a sub-run; it closes when its manager reports done to {}/{}",
            p.run, p.task
        ));
    }
    let open: Vec<String> = d
        .tasks()
        .into_iter()
        .filter(|t| !t.status.settled())
        .map(|t| t.id)
        .collect();
    if !open.is_empty() && m.parent.is_none() {
        die(&format!(
            "tasks still open: {}. Wait for their reports, or {h} cancel them",
            open.join(", ")
        ));
    }
    let unread = d.new_mail().len();
    if unread > 0 && m.parent.is_none() {
        die(&format!(
            "{unread} unread message(s). Read them first: {h} check --run {run}"
        ));
    }
    let c = finish(&d);
    prune();
    if json {
        println!("{}", serde_json::to_string(&c).expect("serializable"));
        return;
    }
    let tasks = d.tasks();
    let count = |s: Status| tasks.iter().filter(|t| t.status == s).count();
    for msg in &c.cleaned {
        println!("{msg}");
    }
    println!(
        "closed {run}: {} completed, {} failed, {} cancelled",
        count(Status::Completed),
        count(Status::Failed),
        count(Status::Cancelled),
    );
    print_audit(&c.left);
    if !c.appeared.is_empty() {
        println!(
            "appeared during the run, not made by horch, left alone (if this run's workers or their subagents made one, remove it with git worktree remove):"
        );
        for a in &c.appeared {
            println!("  {a}");
        }
    }
    if let Some(l) = grouped(&c.left).first() {
        println!("next: {}", l.fix);
    }
}
