//! What herdr's sidebar can show of a team, as metadata from the source `horch`.
//!
//! herdr colors a token only by rules on fixed values, and a run id is not one. So each root run
//! takes one of six color slots, and each agent reports its position in the tree and its name as
//! the token `team<slot>`: `director`, `manager <name>` or `worker <name>`. A sidebar that gives
//! `$team1`..`$team6` a color each shows a tree of runs in one color. `task` is horch's status
//! word for the task, with `managing` reported as `running`. A worker's pane also reports `repo`,
//! the repository's folder name, and its checkout as `checkout` and `changes`. A sidebar
//! without these rows shows what it always did.
//!
//! All of it is cosmetic: herdr is told without waiting for its answer, and a refusal changes
//! nothing in horch. A lookup, at init or when an older run is filled in, gets LOOKUP at most,
//! once per horch process, and runs outside every lock. A report herdr lost is sent again at the
//! next hook event of its pane.

use super::*;
use std::sync::Mutex;

pub const SLOTS: u8 = 6;

/// The longest a sidebar lookup may hold up a command; the two run side by side.
const LOOKUP: Duration = Duration::from_millis(500);

/// A herdr answer, or null if herdr does not give one within LOOKUP. Asked once per process:
/// a hook event that fills in several runs waits for a herdr that hangs only once.
fn lookup(machine: &str, args: &[&str]) -> serde_json::Value {
    static ANSWERS: Mutex<BTreeMap<String, serde_json::Value>> = Mutex::new(BTreeMap::new());
    let key = format!("{machine} {}", args.join(" "));
    if let Some(v) = ANSWERS.lock().ok().and_then(|a| a.get(&key).cloned()) {
        return v;
    }
    let mut c = Command::new(&cfg().herdr);
    if !machine.is_empty() {
        c.args(["--machine", machine]);
    }
    c.args(args);
    let v: serde_json::Value = run_bounded(c, LOOKUP)
        .and_then(|r| serde_json::from_str(&r.stdout).ok())
        .unwrap_or_default();
    if let Ok(mut a) = ANSWERS.lock() {
        a.insert(key, v.clone());
    }
    v
}

/// A herdr metadata report, sent without waiting: `--seq` lets herdr drop one that arrives
/// after a newer one.
fn report(machine: &str, args: &[String]) {
    send(machine, args, nanos() as u64);
}

fn send(machine: &str, args: &[String], seq: u64) {
    let seq = seq.to_string();
    let mut c = Command::new(&cfg().herdr);
    if !machine.is_empty() {
        c.args(["--machine", machine]);
    }
    c.args(args)
        .args(["--seq", &seq])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Ok(mut child) = c.spawn() {
        std::thread::spawn(move || child.wait());
    }
}

fn metadata(kind: &str, target: &str, tokens: &[String], flag: &str) -> Vec<String> {
    let mut args: Vec<String> = [kind, "report-metadata", target, "--source", "horch"]
        .map(String::from)
        .into();
    for t in tokens {
        args.extend([flag.to_string(), t.clone()]);
    }
    args
}

/// The name a task of this run shows: its id, after the name of the task leading a sub-run.
pub fn name(m: &Run, tid: &str) -> String {
    match &m.team {
        Some(lead) => format!("{lead} > {tid}"),
        None => tid.to_string(),
    }
}

/// The repository's folder name, which a worker's workspace label starts with.
pub fn repo_name(repo: &str) -> &str {
    let repo = repo.trim_end_matches('/');
    repo.rsplit('/').next().unwrap_or(repo)
}

/// The slots herdr shows on the lead's machine: `team<n>` tokens on its workspaces, from runs
/// of this machine or of a lead elsewhere whose workers run here; none if herdr does not answer.
fn visible(machine: &str) -> [bool; SLOTS as usize] {
    let mut seen = [false; SLOTS as usize];
    let v = lookup(machine, &["workspace", "list"]);
    let ws = json_at(&v, &["result", "workspaces"]).and_then(|w| w.as_array());
    for w in ws.into_iter().flatten() {
        let tokens = w.get("tokens").and_then(|t| t.as_object());
        for k in tokens.into_iter().flat_map(|t| t.keys()) {
            if let Some(s) = k.strip_prefix("team").and_then(|n| n.parse::<u8>().ok())
                && (1..=SLOTS).contains(&s)
            {
                seen[s as usize - 1] = true;
            }
        }
    }
    seen
}

/// The workspace of the root lead's pane, which is the person's own. A run that did not learn it
/// here learns it from the next hook event of that pane.
fn lead_workspace(m: &Run) -> Option<String> {
    let v = lookup(&m.lead_machine, &["pane", "get", &m.lead_pane]);
    Some(
        json_at(&v, &["result", "pane", "workspace_id"])?
            .as_str()?
            .into(),
    )
}

/// What a root run needs from herdr before it takes a slot: the slots herdr shows and its
/// lead's workspace, which the run keeps so close can clear it without asking herdr again. Both
/// lookups at once, so a herdr that does not answer costs LOOKUP. Call outside every lock.
pub fn look(m: &Run) -> ([bool; SLOTS as usize], Option<String>) {
    std::thread::scope(|s| {
        let seen = s.spawn(|| visible(&m.lead_machine));
        let ws = lead_workspace(m);
        (seen.join().unwrap_or_default(), ws)
    })
}

/// A slot neither an open root run on this machine nor herdr on the lead's machine shows; when
/// all are taken, the one least used. Among equals, the first from a start the run id picks.
/// Saves it in the run under a lock so two inits cannot both take one that is free. A slot is
/// fixed once chosen: a later start on another machine where it is in use does not recolor the
/// team.
pub fn claim_slot(d: &RunDir, m: &mut Run, seen: [bool; SLOTS as usize]) {
    let lock = File::create(cfg().state.join(".slots.lock"));
    let _l = lock.as_ref().map(|f| f.lock());
    let mut used = seen.map(usize::from);
    for r in ls(&cfg().runs).iter().filter(|r| **r != m.id) {
        if let Some(o) = rj::<Run>(&cfg().runs.join(r).join("run.json"))
            && !o.closed
            && o.parent.is_none()
            && let Some(s) = o.slot.filter(|s| (1..=SLOTS).contains(s))
        {
            used[s as usize - 1] += 1;
        }
    }
    // Ties break from a start the run id picks, not from slot 1: two leads on machines that
    // cannot see each other would otherwise both take the first color.
    let start =
        m.id.bytes()
            .fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b.into()))
            % SLOTS as u32;
    m.slot = (1..=SLOTS).min_by_key(|s| {
        (
            used[*s as usize - 1],
            (*s as u32 + SLOTS as u32 - 1 - start) % SLOTS as u32,
        )
    });
    d.save_meta(m);
}

/// A run an older horch started has no slot: give it one, the way init would have, and report
/// its team. Hook events call this, so open runs gain their tokens without a restart. A root
/// run learns its lead's workspace from that pane's next hook event. A sub-run takes its
/// parent's slot; when its parent run is on another machine it gets none, since a color of its
/// own would split its tree in two. Takes the run's lock: call without it.
pub fn adopt(d: &RunDir) {
    let open = |m: &Run| !m.closed && m.slot.is_none();
    let Some(m) = rj::<Run>(&d.0.join("run.json")).filter(open) else {
        return;
    };
    enum From {
        Herdr([bool; SLOTS as usize]),
        Parent(Option<u8>, String),
    }
    let from = match &m.parent {
        None => From::Herdr(visible(&m.lead_machine)),
        Some(p) => {
            let up = RunDir(cfg().runs.join(&p.run));
            adopt(&up);
            match rj::<Run>(&up.0.join("run.json")).filter(|u| u.slot.is_some()) {
                Some(u) => From::Parent(u.slot, name(&u, &p.task)),
                None => return,
            }
        }
    };
    let _l = d.lock();
    let Some(mut m) = rj::<Run>(&d.0.join("run.json")).filter(open) else {
        return;
    };
    match from {
        From::Parent(slot, team) => {
            m.slot = slot;
            m.team = Some(team);
            d.save_meta(&m);
        }
        From::Herdr(seen) => claim_slot(d, &mut m, seen),
    }
    // An older horch recorded a sub-run only on the task: take it as this attempt's.
    let mut tasks = d.tasks();
    for t in tasks.iter_mut().filter(|t| t.child.is_some()) {
        if let Some(at) = t.attempts.last_mut().filter(|a| !a.manages) {
            at.manages = true;
            d.save(t);
        }
    }
    report_lead(&m);
    for t in &tasks {
        report_task(&m, t);
    }
}

/// A worker that led a sub-run in this attempt is a manager for the rest of it.
fn role(at: &Attempt) -> &'static str {
    if at.manages { "manager" } else { "worker" }
}

/// The `task` token says how the work stands; leading a sub-run is the role's to say.
fn status(s: Status) -> &'static str {
    match s {
        Status::Managing => Status::Running.as_str(),
        s => s.as_str(),
    }
}

/// A task's tokens on its worker's pane, and on its workspace unless it joined another task's.
/// The pane also names the repository, since herdr's agents panel neither shows the hidden
/// workspace label nor sorts a worker under its director. A run without a slot reports all but
/// its `team` token.
pub fn report_task(m: &Run, t: &Task) {
    let Some(at) = t.attempts.last().filter(|a| a.cleaned.is_none()) else {
        return;
    };
    let mut own: Vec<String> = m
        .slot
        .map(|slot| format!("team{slot}={} {}", role(at), name(m, &t.id)))
        .into_iter()
        .chain([format!("task={}", status(t.status))])
        .collect();
    if at.joined.is_none()
        && let Some(ws) = &at.workspace
    {
        let mut tokens = vec![format!("run={}", m.id)];
        if let Some(p) = &m.parent {
            tokens.push(format!("lead={}", p.task));
        }
        tokens.extend(own.iter().cloned());
        report(&at.machine, &metadata("workspace", ws, &tokens, "--token"));
    }
    if !at.repo.is_empty() {
        own.push(format!("repo={}", repo_name(&at.repo)));
    }
    report(&at.machine, &metadata("pane", &at.pane, &own, "--token"));
}

/// The longest a checkout's git read may take, on this machine and over ssh.
const GIT: Duration = Duration::from_secs(2);
const GIT_REMOTE: Duration = Duration::from_secs(10);

/// The checkout's tokens have a source of their own, reported only from the checkout's machine:
/// herdr orders a source's reports by `--seq`, and the lead's clock and a worker machine's
/// differ, so a report of one could pass for older than the other's.
const CHECKOUT_SOURCE: &str = "horch-checkout";

/// What git says of a checkout: `git status --porcelain=v2 --branch`, then `# ahead <n>` with
/// the commits past its base.
const READ_CHECKOUT: &str = r##"cd "$1" || exit 1
git status --porcelain=v2 --branch || exit 1
echo "# ahead $(git rev-list --count "$2..HEAD" 2>/dev/null)""##;

/// A worker's checkout on its pane, the way oh-my-zsh's default prompt shows a folder:
/// `checkout=➜ <folder> git:(<branch>)`, and `changes` with `✗` for uncommitted changes and
/// `↑<n>` for commits past its base (origin's default branch when unknown). Two tokens, since
/// herdr puts a separator between tokens and colors each one whole. `machine` is the
/// checkout's, "" for this one; there horch reads and reports it itself (`_checkout`). Call
/// outside every lock, since git can take a moment.
pub fn report_checkout(machine: &str, pane: &str, path: &str, base: Option<&str>) {
    if !machine.is_empty() {
        let args: Vec<String> = ["horch", "_checkout", pane, path]
            .into_iter()
            .chain(base)
            .map(quote)
            .collect();
        run_bounded(ssh_login(machine, &args.join(" ")), GIT_REMOTE);
        return;
    }
    // Taken before the read, so of two reads the later one wins.
    let seq = nanos() as u64;
    let mut c = Command::new("bash");
    c.args([
        "-c",
        READ_CHECKOUT,
        "_",
        path,
        base.unwrap_or("origin/HEAD"),
    ]);
    let Some(out) = run_bounded(c, GIT).filter(|o| o.ok()) else {
        return;
    };
    let mut args: Vec<String> = ["pane", "report-metadata", pane, "--source", CHECKOUT_SOURCE]
        .map(String::from)
        .into();
    for t in checkout_tokens(repo_name(path), &out.stdout) {
        match t {
            Ok(set) => args.extend(["--token".into(), set]),
            Err(clear) => args.extend(["--clear-token".into(), clear.into()]),
        }
    }
    send("", &args, seq);
}

/// horch _checkout PANE PATH [BASE]: a lead on another machine asks for a checkout here.
pub fn cmd_checkout(a: Args) {
    let [pane, path, base @ ..] = &a.0[..] else {
        die("usage: horch _checkout <pane> <path> [base]")
    };
    report_checkout("", pane, path, base.first().map(String::as_str));
}

/// The tokens for a checkout from READ_CHECKOUT's output: Ok to set, Err to clear.
fn checkout_tokens(folder: &str, out: &str) -> Vec<Result<String, &'static str>> {
    let mut head = "";
    let mut oid = "";
    let mut ahead = 0;
    let mut dirty = false;
    for l in out.lines() {
        if let Some(b) = l.strip_prefix("# branch.head ") {
            head = b;
        } else if let Some(o) = l.strip_prefix("# branch.oid ") {
            oid = o;
        } else if let Some(n) = l.strip_prefix("# ahead ") {
            ahead = n.trim().parse().unwrap_or(0);
        } else if !l.starts_with('#') {
            dirty = true;
        }
    }
    // A detached checkout shows its commit, as the prompt does.
    let branch = if head == "(detached)" {
        oid.get(..7).unwrap_or(oid)
    } else {
        head
    };
    let changes: Vec<String> = [
        dirty.then(|| "✗".to_string()),
        (ahead > 0).then(|| format!("↑{ahead}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    vec![
        Ok(format!("checkout=➜ {folder} git:({branch})")),
        if changes.is_empty() {
            Err("changes")
        } else {
            Ok(format!("changes={}", changes.join(" ")))
        },
    ]
}

/// A pane on this machine whose worker answers to a lead elsewhere, registered by a horch
/// before 0.10 without its checkout: the checkout is where the pane works, as herdr knows it.
pub fn report_checkout_of_pane(pane: &str) {
    let v = lookup("", &["pane", "get", pane]);
    if let Some(cwd) = json_at(&v, &["result", "pane", "cwd"]).and_then(|c| c.as_str()) {
        report_checkout("", pane, cwd, None);
    }
}

/// A task's status changed: tell herdr. The run may be unreadable mid-write; then skip it.
pub fn changed(d: &RunDir, t: &Task) {
    if let Some(m) = rj::<Run>(&d.0.join("run.json")) {
        report_task(&m, t);
    }
}

fn lead_tokens(m: &Run, flag: &str) {
    let Some(slot) = m.slot.filter(|_| m.parent.is_none()) else {
        return;
    };
    let tokens = [if flag == "--token" {
        format!("team{slot}=director")
    } else {
        format!("team{slot}")
    }];
    report(
        &m.lead_machine,
        &metadata("pane", &m.lead_pane, &tokens, flag),
    );
    if let Some(ws) = &m.lead_workspace {
        report(&m.lead_machine, &metadata("workspace", ws, &tokens, flag));
    }
}

/// `team<slot>=director` on a root lead's pane and workspace. A sub-lead keeps its task's
/// tokens, as a manager.
pub fn report_lead(m: &Run) {
    if !m.closed {
        lead_tokens(m, "--token");
    }
}

/// A root run closed: take its token off the lead's pane and workspace, which outlive it, also
/// when the pane is gone. Each close of a closed run sends this again, for a herdr that refused
/// it. When all six slots are taken another open run may share the slot; it reports its
/// director again.
pub fn clear_lead(m: &Run) {
    lead_tokens(m, "--clear-token");
    for r in ls(&cfg().runs).iter().filter(|r| **r != m.id) {
        if let Some(o) = rj::<Run>(&cfg().runs.join(r).join("run.json"))
            && o.parent.is_none()
            && o.slot == m.slot
            && o.lead_machine == m.lead_machine
        {
            report_lead(&o);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sub_team_names_chain() {
        let mut m: Run = serde_json::from_str(
            r#"{"id":"r1","objective":"o","lead_pane":"p","tag":"abc","slot":2}"#,
        )
        .unwrap();
        assert_eq!(name(&m, "e2e"), "e2e");
        m.team = Some("e2e".into());
        assert_eq!(name(&m, "fixtures"), "e2e > fixtures");
        m.team = Some(name(&m, "fixtures"));
        assert_eq!(name(&m, "data"), "e2e > fixtures > data");
    }

    #[test]
    fn repo_is_the_folder_name() {
        assert_eq!(
            repo_name("/Users/x/herdr-orchestration/"),
            "herdr-orchestration"
        );
        assert_eq!(repo_name("herdr-orchestration"), "herdr-orchestration");
    }

    #[test]
    fn checkout_reads_like_the_prompt() {
        let clean = "# branch.oid 0123456789abcdef\n# branch.head horch/p7-k3m\n# ahead 0\n";
        assert_eq!(
            checkout_tokens("horch-p7-k3m", clean),
            vec![
                Ok("checkout=➜ horch-p7-k3m git:(horch/p7-k3m)".into()),
                Err("changes"),
            ]
        );
        let busy = "# branch.oid 0123456789abcdef\n# branch.head (detached)\n? new.rs\n# ahead 2\n";
        assert_eq!(
            checkout_tokens("x", busy),
            vec![
                Ok("checkout=➜ x git:(0123456)".into()),
                Ok("changes=✗ ↑2".into()),
            ]
        );
        // No base to count from: rev-list prints nothing.
        let unknown = "# branch.oid 0123456789abcdef\n# branch.head b\n# ahead \n";
        assert_eq!(checkout_tokens("x", unknown)[1], Err("changes"));
    }

    #[test]
    fn managing_is_reported_as_running() {
        assert_eq!(status(Status::Managing), "running");
        assert_eq!(status(Status::Waiting), "waiting");
        assert_eq!(status(Status::Completed), "completed");
    }
}
