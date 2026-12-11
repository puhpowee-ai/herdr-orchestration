//! Spend subscription quota before it resets: the hacc account each new worker runs on.
//!
//! Subscription limits do not roll over: what is unused at reset is gone. So `start` puts a
//! worker on the account that must burn its weekly quota fastest to use it up, among those with
//! room now, and the heartbeat tells the lead when a working worker's account nears a limit.
//! A limit on one model counts only for a worker known to run on that model.
//! horch reads accounts through hacc's `horch-accounts 1` contract on the worker's machine.
//! Without it, workers run on whatever account their shell selects, as before. hacc is optional,
//! so every call to it is bounded: one that does not answer in time counts as no hacc.

use super::*;
use std::sync::Mutex;

/// A window at or above this share keeps an account from new workers until it resets.
const FULL: f64 = 90.0;
/// The lead hears once when a working worker's account reaches this share of a window.
const NEAR_LIMIT: f64 = 95.0;
/// A weekly window that has not started yet runs this long from its first use.
const WEEK_SECS: f64 = 7.0 * 24.0 * 3600.0;
/// A reset further ahead than this is not believed: no limit hacc reads is longer.
const FAR_SECS: f64 = 31.0 * 24.0 * 3600.0;
/// After hacc did not answer on a machine, this process leaves it alone for this long.
const QUIET_SECS: u64 = 600;
const KINDS: [&str; 2] = ["claude", "codex"];

/// One row of `hacc usage --json`.
#[derive(Deserialize)]
pub struct Account {
    kind: String,
    name: String,
    #[serde(default)]
    windows: Vec<Window>,
    /// Why hacc could not read the usage; with windows, they are the last it read.
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize)]
struct Window {
    /// "5h", "wk", "<n>h" or "<n>d" for limits every model draws on; otherwise one model's limit.
    label: String,
    percent: Option<f64>,
    /// Unix seconds; None for a window that has not started.
    resets_at: Option<f64>,
}

/// "wk", "5h", "<n>h", "<n>d": a period, which alone names a limit every model draws on.
fn period(l: &str) -> bool {
    l == "wk"
        || l.strip_suffix(['h', 'd'])
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Lowercase runs of letters and digits: "Vendor-Family-5" is vendor, family, 5.
fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

impl Window {
    /// A limit every model draws on, on an account of agent `kind`.
    fn shared(&self, kind: &str) -> bool {
        self.model(kind).is_none()
    }

    /// The model a model window limits: its label past a leading period, so "family" for both
    /// "family" and "5h family". None for a shared window: a period alone, or the account's agent
    /// kind with or without one, such as "claude" or "5h claude" on a claude account.
    fn model(&self, kind: &str) -> Option<&str> {
        let l = self.label.trim();
        let name = match l.split_once(' ') {
            Some((p, rest)) if period(p) => rest.trim(),
            _ => l,
        };
        (!period(l) && words(name) != [kind]).then_some(name)
    }

    /// Does this window, on an account of agent `kind`, limit `model`? A shared window limits
    /// every model. A model window does when the words of its model name appear, in order and next
    /// to each other, among the words of `model`, ignoring case and a leading word that is `kind`
    /// on either side: "family" limits "family" and "vendor-family-5", not "families", and
    /// "claude family" limits "family" on a claude account.
    fn limits(&self, kind: &str, model: Option<&str>) -> bool {
        let Some(name) = self.model(kind) else {
            return true;
        };
        let words = |s: &str| {
            let mut w = words(s);
            if w.len() > 1 && w[0] == kind {
                w.remove(0);
            }
            w
        };
        let (w, m) = (words(name), words(model.unwrap_or_default()));
        !w.is_empty() && m.windows(w.len()).any(|s| s == w)
    }

    fn used(&self) -> f64 {
        self.percent.unwrap_or(0.0).clamp(0.0, 100.0)
    }

    /// Seconds until the reset; None when it is unknown, already past, or implausibly far.
    fn left(&self, now: f64) -> Option<f64> {
        self.resets_at
            .map(|t| t - now)
            .filter(|s| *s > 0.0 && *s <= FAR_SECS)
    }

    fn resets(&self, now: f64) -> String {
        match self.left(now) {
            Some(s) => format!("in {}", span(s)),
            None => "at an unknown time".into(),
        }
    }
}

/// An account as `start` weighs it.
struct Rated<'a> {
    account: &'a Account,
    /// Percent of the weekly quota per hour it must use to spend it all before the reset;
    /// None when hacc read no weekly window.
    pressure: Option<f64>,
    /// The window at or above FULL, shared or on the worker's model, that resets last: the
    /// account takes no new worker on that model until then.
    full: Option<&'a Window>,
    /// hacc could not read the account's usage at all, so its room is unknown.
    unreadable: Option<&'a str>,
}

/// `kind`'s accounts for a worker on `model` (None: not known), the most pressure first;
/// accounts with no weekly window come after those with one, and accounts whose usage hacc could
/// not read come last.
fn rank<'a>(accounts: &'a [Account], kind: &str, model: Option<&str>, now: f64) -> Vec<Rated<'a>> {
    let mut rated: Vec<Rated> = accounts
        .iter()
        .filter(|a| a.kind == kind)
        .map(|a| Rated {
            account: a,
            pressure: a.windows.iter().find(|w| w.label == "wk").map(|w| {
                let secs = w.left(now).unwrap_or(WEEK_SECS).max(60.0);
                (100.0 - w.used()) / (secs / 3600.0)
            }),
            full: a
                .windows
                .iter()
                .filter(|w| w.limits(kind, model) && w.used() >= FULL)
                .max_by(|x, y| {
                    let at = |w: &Window| w.left(now).unwrap_or(f64::INFINITY);
                    at(x).total_cmp(&at(y))
                }),
            unreadable: a.error.as_deref().filter(|_| a.windows.is_empty()),
        })
        .collect();
    rated.sort_by(|a, b| {
        let p = |r: &Rated| (r.unreadable.is_none(), r.pressure.unwrap_or(-1.0));
        let (pa, pb) = (p(a), p(b));
        pb.0.cmp(&pa.0)
            .then(pb.1.total_cmp(&pa.1))
            .then_with(|| a.account.name.cmp(&b.account.name))
    });
    rated
}

/// The accounts a new worker may run on, in the order start tries them. Several workers may
/// land on one account; that only spends its quota sooner.
fn usable<'r, 'a>(ranked: &'r [Rated<'a>]) -> impl Iterator<Item = &'r Rated<'a>> {
    ranked.iter().filter(|r| r.usable())
}

impl Rated<'_> {
    /// A new worker may start on it without being named.
    fn usable(&self) -> bool {
        self.full.is_none() && self.unreadable.is_none()
    }

    fn line(&self, now: f64) -> String {
        if let Some(e) = self.unreadable {
            return format!("usage unreadable ({e}); start uses it only when --account names it");
        }
        let wk = self.account.windows.iter().find(|w| w.label == "wk");
        let mut s = match (wk, self.pressure) {
            (Some(w), Some(p)) => format!(
                "{:.0}% left, resets {}, {p:.2}%/h",
                100.0 - w.used(),
                w.resets(now)
            ),
            _ => "no weekly limit read".into(),
        };
        let others: Vec<String> = self
            .account
            .windows
            .iter()
            .filter(|w| {
                !w.shared(&self.account.kind) && !self.full.is_some_and(|f| std::ptr::eq(f, *w))
            })
            .map(|w| format!("{} {:.0}%", w.label, w.used()))
            .collect();
        if !others.is_empty() {
            s += &format!("; model limits {}", others.join(", "));
        }
        if let Some(w) = self.full {
            s += &format!(
                "; {} at {:.0}%, usable again {}",
                w.label,
                w.used(),
                w.resets(now)
            );
        }
        s
    }

    fn entry(&self, machine: &str, kind: &str, now: f64) -> PoolEntry {
        let wk = self.account.windows.iter().find(|w| w.label == "wk");
        let at = |w: &Window| w.left(now).map(|s| (now + s) as u64);
        PoolEntry {
            machine: machine.into(),
            kind: kind.into(),
            name: self.account.name.clone(),
            usable: self.usable(),
            weekly_left_percent: wk.map(|w| (100.0 - w.used()).round() as u8),
            weekly_resets_at: wk.and_then(at),
            pressure: self.pressure.map(|p| (p * 100.0).round() / 100.0),
            full_window: self.full.map(|w| w.label.clone()),
            usable_again_at: self.full.and_then(at),
            model_windows: self
                .account
                .windows
                .iter()
                .filter(|w| !w.shared(kind))
                .map(|w| ModelWindow {
                    label: w.label.clone(),
                    used_percent: w.used().round() as u8,
                    resets_at: at(w),
                })
                .collect(),
            unreadable: self.unreadable.map(String::from),
            line: self.line(now),
        }
    }
}

/// One account of the pool, as `tree --json` shows it.
#[derive(Serialize, Deserialize, Clone)]
pub struct PoolEntry {
    /// "" for the machine horch runs on.
    pub machine: String,
    pub kind: String,
    pub name: String,
    /// start may pick it without --account.
    pub usable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly_left_percent: Option<u8>,
    /// Unix seconds; absent when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly_resets_at: Option<u64>,
    /// Percent of the weekly quota per hour to spend it all before the reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressure: Option<f64>,
    /// The window at 90% or more that keeps new workers off it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_window: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usable_again_at: Option<u64>,
    /// Limits on one model each, which count only for a worker started on that model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_windows: Vec<ModelWindow>,
    /// Why hacc could not read its usage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreadable: Option<String>,
    #[serde(skip)]
    line: String,
}

/// One model's limit on an account, as `tree --json` shows it.
#[derive(Serialize, Deserialize, Clone)]
pub struct ModelWindow {
    /// hacc's label, such as a model family name, after a period for a limit shorter than a week.
    pub label: String,
    pub used_percent: u8,
    /// Unix seconds; absent when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<u64>,
}

/// "2d 4h", "3h 10m", "25m".
fn span(secs: f64) -> String {
    let m = (secs.max(0.0) / 60.0).round() as u64;
    match m {
        1440.. => format!("{}d {}h", m / 1440, m % 1440 / 60),
        60.. => format!("{}h {}m", m / 60, m % 60),
        _ => format!("{m}m"),
    }
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn on(machine: &str) -> &str {
    if machine.is_empty() {
        "this machine"
    } else {
        machine
    }
}

// ---------- hacc on a machine ----------

/// How long one hacc command may take.
fn limit() -> Duration {
    Duration::from_secs(
        std::env::var("HORCH_HACC_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(5),
    )
}

/// Machines where hacc did not answer in this process, and when.
static UNANSWERED: Mutex<BTreeMap<String, Instant>> = Mutex::new(BTreeMap::new());

/// `hacc <args>` in the login shell on `machine`, bounded by `limit`. Errs, without running it,
/// while an earlier call on that machine in this process went unanswered.
fn hacc(machine: &str, args: &str) -> Result<Out, String> {
    let unanswered = || {
        format!(
            "hacc did not answer within {}s on {}",
            limit().as_secs(),
            on(machine)
        )
    };
    let mut quiet = UNANSWERED.lock().unwrap_or_else(|e| e.into_inner());
    if quiet
        .get(machine)
        .is_some_and(|t| t.elapsed().as_secs() < QUIET_SECS)
    {
        return Err(unanswered());
    }
    drop(quiet);
    match run_bounded(login_cmd(machine, &format!("exec hacc {args}")), limit()) {
        Some(out) => Ok(out),
        None => {
            quiet = UNANSWERED.lock().unwrap_or_else(|e| e.into_inner());
            quiet.insert(machine.into(), Instant::now());
            Err(unanswered())
        }
    }
}

/// hacc's contract on `machine`: 1 when horch can plan accounts there, 0 when hacc is missing,
/// older, or account planning is off. Errs when the machine or hacc did not answer, which is
/// not cached, so a later command asks again.
pub fn probe(machine: &str) -> Result<u32, String> {
    if std::env::var("HORCH_ACCOUNTS").as_deref() == Ok("0") {
        return Ok(0);
    }
    let r = hacc(machine, "contract")?;
    if !machine.is_empty() && r.code == 255 {
        return Err(format!(
            "probing hacc on {machine} over ssh failed: {}",
            r.both().trim()
        ));
    }
    Ok(u32::from(
        r.ok() && r.stdout.trim_end() == "horch-accounts 1",
    ))
}

/// The accounts on `machine`, or None when horch does not plan accounts there. With a run, the
/// contract probe is cached for the run like hwt's.
pub fn read(d: Option<&RunDir>, machine: &str) -> Option<Vec<Account>> {
    try_read(d, machine).ok().flatten()
}

/// As `read`, but Errs when hacc or the machine did not answer, which is not the same as no hacc.
fn try_read(d: Option<&RunDir>, machine: &str) -> Result<Option<Vec<Account>>, String> {
    let contract = match d {
        Some(d) => cached_contract(d, "account-tools", machine, probe),
        None => probe(machine),
    }?;
    if contract != 1 {
        return Ok(None);
    }
    let r = hacc(machine, "usage --json")?;
    Ok(serde_json::from_str(&r.stdout).ok().filter(|_| r.ok()))
}

/// The environment that runs an agent on a chosen account, whatever its shell inherited.
pub struct Chosen {
    pub name: String,
    /// (variable, value); an empty value clears the variable.
    env: Vec<(String, String)>,
}

impl Chosen {
    /// `--env KEY=VALUE` arguments for `hwt new`, which exports them before the agent starts.
    pub fn hwt_args(&self) -> Vec<String> {
        self.env
            .iter()
            .flat_map(|(k, v)| ["--env".into(), format!("{k}={v}")])
            .collect()
    }

    /// Sets the environment in `pane`'s shell before the agent starts. The values go through a
    /// private file the shell sources and deletes, so the scrollback shows only its path.
    /// Returns the file's path: it stays when the shell never runs the line.
    pub fn export(&self, machine: &str, pane: &str) -> Result<String, String> {
        let lines: String = self
            .env
            .iter()
            .map(|(k, v)| match v.as_str() {
                "" => format!("unset {k}\n"),
                v => format!("export {k}={}\n", quote(v)),
            })
            .collect();
        let script = format!(
            "set -e\numask 077\nf=$(mktemp \"${{TMPDIR:-/tmp}}/horch-env.XXXXXX\")\n\
             cat > \"$f\" <<'HORCH_ENV'\n{lines}HORCH_ENV\nprintf %s \"$f\"\n"
        );
        let file = sh(machine, &script, &[]);
        if !file.ok() {
            return Err(format!(
                "writing account {}'s environment failed: {}",
                self.name,
                file.both().trim()
            ));
        }
        let path = file.stdout.trim().to_string();
        let q = quote(&path);
        // The leading space keeps the command out of shell history where the shell honors it.
        let typed = hx(
            machine,
            &[
                "pane",
                "run",
                pane,
                &format!(" . {q}; command rm -f -- {q}"),
            ],
        );
        if typed.ok() {
            return Ok(path);
        }
        remove_env_file(machine, Some(&path));
        Err(format!(
            "setting account {} in {pane} failed: {}",
            self.name,
            typed.both().trim()
        ))
    }
}

/// Delete the private environment file of an attempt, if the worker's shell left it. The path
/// comes from a task file, so it is deleted only when it names a file of the kind `export`
/// writes: `horch-env.XXXXXX` in the temporary folder.
pub fn remove_env_file(machine: &str, path: Option<&str>) {
    if let Some(p) = path {
        sh(machine, ENV_FILE_RM, &[p]);
    }
}

const ENV_FILE_RM: &str = r#"f=$1; dir=${f%/*}; t=${TMPDIR:-/tmp}
while [ "${dir%/}" != "$dir" ]; do dir=${dir%/}; done
while [ "${t%/}" != "$t" ]; do t=${t%/}; done
[ "$dir" = "$t" ] || exit 0
case ${f##*/} in horch-env.??????) [ -f "$f" ] && [ ! -L "$f" ] && rm -f -- "$f" ;; esac
exit 0"#;

/// What `hacc env KIND NAME` prints, as (variable, value) pairs.
fn parse_env(kind: &str, out: &str) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = vec![];
    let mut set = |k: &str, v: String| {
        env.retain(|(x, _)| x != k);
        env.push((k.into(), v));
    };
    // Claude Code prefers this token to any stored login, so a worker would run on whichever
    // account the token belongs to. `hacc run` clears it too; `hacc env` leaves it to the caller.
    if kind == "claude" {
        set("CLAUDE_CODE_OAUTH_TOKEN", String::new());
    }
    for line in out.lines() {
        if let Some(vars) = line.strip_prefix("unset ") {
            vars.split_whitespace().for_each(|k| set(k, String::new()));
        } else if let Some((k, v)) = line.strip_prefix("export ").and_then(|l| l.split_once('=')) {
            let v = v
                .strip_prefix('\'')
                .and_then(|v| v.strip_suffix('\''))
                .map_or_else(|| v.to_string(), |v| v.replace("'\\''", "'"));
            set(k, v);
        }
    }
    env
}

/// `hacc env KIND NAME` on `machine`. Ok(None) when hacc did not answer in time.
fn env_of(machine: &str, kind: &str, name: &str) -> Result<Option<Chosen>, String> {
    let Ok(out) = hacc(machine, &format!("env {} {}", quote(kind), quote(name))) else {
        return Ok(None);
    };
    if !out.ok() {
        return Err(format!("hacc env failed: {}", out.both().trim()));
    }
    Ok(Some(Chosen {
        env: parse_env(kind, &out.stdout),
        name: name.into(),
    }))
}

/// The account a new `kind` worker on `machine` runs on: `named`, or the one with the most
/// pressure among those with room now for `model`. None leaves the account to the worker's shell:
/// no hacc, a hacc that does not answer in time, or a backend that cannot set it (`settable`
/// false). Errs when no account has room, or `named` cannot be applied.
pub fn for_start(
    d: &RunDir,
    machine: &str,
    kind: &str,
    model: Option<&str>,
    named: Option<&str>,
    settable: bool,
) -> Result<Option<Chosen>, String> {
    let accounts = try_read(Some(d), machine).unwrap_or_else(|e| {
        if named.is_none() {
            println!("note: account planning skipped: {e}; the worker runs on its shell's account");
        }
        None
    });
    let Some(accounts) = accounts else {
        return match named {
            Some(_) => Err(format!(
                "--account needs hacc with `hacc contract` printing horch-accounts 1 on {}, answering within {}s",
                on(machine),
                limit().as_secs()
            )),
            None => Ok(None),
        };
    };
    if !settable {
        if named.is_some() {
            return Err(
                "--account needs the built-in worktree backend or hwt with contract 3 (new --env)"
                    .into(),
            );
        }
        println!(
            "note: the worktree backend cannot set the account before the agent starts \
             (it needs hwt with contract 3); the worker runs on its shell's account"
        );
        return Ok(None);
    }
    if let Some(name) = named {
        return match env_of(machine, kind, name) {
            Ok(Some(c)) => Ok(Some(c)),
            Ok(None) => Err(format!(
                "hacc env {kind} {name} did not answer within {}s on {}",
                limit().as_secs(),
                on(machine)
            )),
            Err(e) => Err(format!("account {name} on {}: {e}", on(machine))),
        };
    }
    let now = unix_now();
    let ranked = rank(&accounts, kind, model, now);
    if ranked.is_empty() {
        return Ok(None);
    }
    let room = usable(&ranked).count();
    if room == 0 {
        return Err(no_room(&accounts, kind, model, machine, now));
    }
    let mut failed = vec![];
    for r in usable(&ranked) {
        let name = &r.account.name;
        match env_of(machine, kind, name) {
            // The shell's account may be one the ranking left out, so start nothing.
            Ok(None) => {
                return Err(format!(
                    "hacc stopped answering on {} while setting account {kind} {name}; the shell's \
                     own account may have no room. Start again, or name one with --account",
                    on(machine)
                ));
            }
            Ok(Some(c)) => {
                println!(
                    "account: {kind} {name}, {} (the most weekly quota to spend before its reset, of {room} with room)",
                    r.line(now)
                );
                return Ok(Some(c));
            }
            Err(e) => {
                println!("skipped account {kind} {name}: {e}");
                failed.push(format!("\n  {name}: {e}"));
            }
        }
    }
    Err(format!(
        "no {kind} account with room on {} could be set: {}",
        on(machine),
        failed.concat()
    ))
}

/// Why no `kind` account has room for a worker on `model`, and when each has room again. When
/// only `model`'s own limits are in the way, it says which accounts have room for another model.
fn no_room(
    accounts: &[Account],
    kind: &str,
    model: Option<&str>,
    machine: &str,
    now: f64,
) -> String {
    let each: String = rank(accounts, kind, model, now)
        .iter()
        .map(|r| format!("\n  {}: {}", r.account.name, r.line(now)))
        .collect();
    let other: Vec<String> = match model {
        Some(_) => usable(&rank(accounts, kind, None, now))
            .map(|r| r.account.name.clone())
            .collect(),
        None => vec![],
    };
    match model {
        Some(m) if !other.is_empty() => format!(
            "no {kind} account on {} has room for model {m} now; its limit on each is at {FULL:.0}% or more:{each}\n\
             {} {} room for a model without such a limit. Start with another --model, or wait until one above is usable again",
            on(machine),
            other.join(", "),
            if other.len() == 1 { "has" } else { "have" },
        ),
        _ => format!(
            "no {kind} account on {} has room now; each has a window at {FULL:.0}% or more, or usage hacc could not read:{each}\n\
             Adding an account (hacc add) is the human's call. --account NAME starts on one anyway",
            on(machine)
        ),
    }
}

/// The pool on each machine, most pressure first; empty without hacc.
pub fn pool(d: &RunDir, machines: &[String]) -> Vec<PoolEntry> {
    let now = unix_now();
    let mut out = vec![];
    for m in machines {
        let Some(accounts) = read(Some(d), m) else {
            continue;
        };
        for kind in KINDS {
            out.extend(
                rank(&accounts, kind, None, now)
                    .iter()
                    .map(|r| r.entry(m, kind, now)),
            );
        }
    }
    out
}

/// The pool as `tree` heads the run with it, one line per account.
pub fn pool_text(pool: &[PoolEntry]) -> String {
    let mut out = String::new();
    let mut machine = None;
    for e in pool {
        if machine != Some(&e.machine) {
            if machine.is_some() {
                out.push('\n');
            }
            machine = Some(&e.machine);
            let at = if e.machine.is_empty() {
                String::new()
            } else {
                format!(" on {}", e.machine)
            };
            out += &format!(
                "accounts{at}, most weekly quota to spend first (start picks the first with room):\n"
            );
        }
        out += &format!("  {} {}: {}\n", e.kind, e.name, e.line);
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// preflight items for each agent kind on `machine`, whose workers run on `models` where it
/// names their kind: (needs the human, text).
pub fn preflight(
    machine: &str,
    kinds: &[String],
    models: &BTreeMap<String, models::Choice>,
) -> Vec<(bool, String)> {
    let Some(accounts) = read(None, machine) else {
        return vec![];
    };
    let now = unix_now();
    let mut out = vec![];
    for kind in kinds {
        let model = models.get(kind).and_then(|c| c.model.as_deref());
        let ranked = rank(&accounts, kind, model, now);
        if ranked.is_empty() {
            continue;
        }
        let on_model = model.map(|m| format!(" on model {m}")).unwrap_or_default();
        out.push(match usable(&ranked).next() {
            Some(r) => (
                false,
                format!(
                    "{kind}{on_model} on {}: start picks {} ({})",
                    on(machine),
                    r.account.name,
                    r.line(now)
                ),
            ),
            None => (true, no_room(&accounts, kind, model, machine, now)),
        });
        // Each model limit with its share on every account, for the human's choice of models.
        let mut limits: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for r in &ranked {
            for w in r.account.windows.iter().filter(|w| !w.shared(kind)) {
                limits.entry(w.label.as_str()).or_default().push(format!(
                    "{} {:.0}%",
                    r.account.name,
                    w.used()
                ));
            }
        }
        for (label, each) in limits {
            out.push((
                false,
                format!(
                    "{kind} on {} has a {label} limit, which counts only for workers on that model: {}",
                    on(machine),
                    each.join(", ")
                ),
            ));
        }
    }
    out
}

/// What the lead should hear when `name` is at NEAR_LIMIT on a window that limits `model`,
/// ending with a `next:` line; None while it has room.
pub fn near_limit(
    accounts: &[Account],
    kind: &str,
    model: Option<&str>,
    name: &str,
    machine: &str,
    pane: &str,
    now: f64,
) -> Option<String> {
    let mine = accounts.iter().find(|a| a.kind == kind && a.name == name)?;
    let w = mine
        .windows
        .iter()
        .filter(|w| w.limits(kind, model) && w.used() >= NEAR_LIMIT)
        .max_by(|x, y| x.used().total_cmp(&y.used()))?;
    let ranked = rank(accounts, kind, model, now);
    let other = usable(&ranked).find(|r| r.account.name != name);
    let at = if machine.is_empty() {
        String::new()
    } else {
        format!("on {machine}: ")
    };
    let next = match other {
        Some(r) => format!(
            "{at}hacc switch {kind} {} --pane {pane}   (restarts the worker on {} with its conversation; {}. Your call: horch never switches)",
            r.account.name,
            r.account.name,
            r.line(now)
        ),
        None => format!(
            "no other {kind} account has room now; let it run to the limit, or ask the human about adding one (hacc add)"
        ),
    };
    Some(format!(
        "runs on {kind} account {name}, whose {} limit is at {:.0}% (resets {}). It stops when the limit is reached.\nnext: {next}",
        w.label,
        w.used(),
        w.resets(now)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: f64 = 1_000_000.0;
    const H: f64 = 3600.0;

    /// "name kind wk:16@58h 5h:3@2h fable:95@58h !why", percent@hours-until-reset ("-" for
    /// none); "!why" is hacc's read error; "_" in a label is a space.
    fn acct(spec: &str) -> Account {
        let mut it = spec.split_whitespace();
        let (name, kind) = (it.next().unwrap(), it.next().unwrap());
        let (errors, windows): (Vec<&str>, Vec<&str>) = it.partition(|w| w.starts_with('!'));
        let windows = windows
            .into_iter()
            .map(|w| {
                let (label, rest) = w.split_once(':').unwrap();
                let (p, h) = rest.split_once('@').unwrap();
                Window {
                    label: label.replace('_', " "),
                    percent: p.parse().ok(),
                    resets_at: h.parse::<f64>().ok().map(|h| NOW + h * H),
                }
            })
            .collect();
        Account {
            kind: kind.into(),
            name: name.into(),
            windows,
            error: errors.first().map(|e| e[1..].to_string()),
        }
    }

    fn pick(specs: &[&str], kind: &str) -> Result<String, Vec<String>> {
        let accounts: Vec<Account> = specs.iter().map(|s| acct(s)).collect();
        let (kind, model) = match kind.split_once('/') {
            Some((k, m)) => (k, Some(m)),
            None => (kind, None),
        };
        let ranked = rank(&accounts, kind, model, NOW);
        usable(&ranked)
            .next()
            .map(|r| r.account.name.clone())
            .ok_or_else(|| ranked.iter().map(|r| r.line(NOW)).collect())
    }

    #[test]
    fn choice() {
        let cases: &[(&str, &[&str], &str, &str)] = &[
            // The example from the design: a sooner reset beats more quota left.
            (
                "pressure",
                &["a claude wk:16@58", "b claude wk:21@89"],
                "claude",
                "a",
            ),
            (
                "other kinds are ignored",
                &["a codex wk:0@1", "b claude wk:50@100"],
                "claude",
                "b",
            ),
            (
                "short window full",
                &["a claude wk:10@10 5h:90@1", "b claude wk:50@100"],
                "claude",
                "b",
            ),
            (
                "weekly full",
                &["a claude wk:92@1", "b claude wk:50@100"],
                "claude",
                "b",
            ),
            (
                "other shared window full",
                &["a codex wk:10@10 2d:95@20", "b codex wk:50@100"],
                "codex",
                "b",
            ),
            (
                "a model window does not exclude when the model is not known",
                &["a claude wk:10@10 fable:99@10", "b claude wk:50@100"],
                "claude",
                "a",
            ),
            (
                "nor for another model",
                &["a claude wk:10@10 fable:99@10", "b claude wk:50@100"],
                "claude/opus",
                "a",
            ),
            (
                "it excludes for its own model, named any way",
                &["a claude wk:10@10 fable:90@10", "b claude wk:50@100"],
                "claude/Claude-Fable-5",
                "b",
            ),
            (
                "a short model window counts too",
                &["a claude wk:10@10 5h_fable:95@1", "b claude wk:50@100"],
                "claude/fable",
                "b",
            ),
            (
                "a label with the agent kind before the model limits the model",
                &["a claude wk:10@10 claude_fable:99@10", "b claude wk:50@100"],
                "claude/fable",
                "b",
            ),
            (
                "and the model named with the kind",
                &[
                    "a claude wk:10@10 5h_claude_fable:99@10",
                    "b claude wk:50@100",
                ],
                "claude/claude-fable-5",
                "b",
            ),
            (
                "but not a longer word",
                &["a claude wk:10@10 claude_fable:99@10", "b claude wk:50@100"],
                "claude/unfable",
                "a",
            ),
            (
                "nor a more specific model's limit",
                &["a claude wk:10@10 opus-40:99@10", "b claude wk:50@100"],
                "claude/opus",
                "a",
            ),
            (
                "nor another kind's name",
                &["a claude wk:10@10 codex_fable:99@10", "b claude wk:50@100"],
                "claude/fable",
                "a",
            ),
            (
                "a label that is the agent kind is a shared window",
                &["a claude wk:10@10 claude:95@10", "b claude wk:50@100"],
                "claude",
                "b",
            ),
            (
                "for every model of that kind, with a period too",
                &["a claude wk:10@10 5h_claude:95@1", "b claude wk:50@100"],
                "claude/claude-fable-5",
                "b",
            ),
            (
                "a word inside another word is not the model",
                &["a claude wk:10@10 fable:99@10", "b claude wk:50@100"],
                "claude/fables",
                "a",
            ),
            (
                "just under the line",
                &["a claude wk:10@10 5h:89.9@1", "b claude wk:50@100"],
                "claude",
                "a",
            ),
            // A weekly window that has not started counts as a full week.
            (
                "unstarted week",
                &["a claude wk:0@-", "b claude wk:20@100"],
                "claude",
                "b",
            ),
            (
                "no weekly window ranks last",
                &["a codex 5h:0@1", "b codex wk:90@100 5h:0@1"],
                "codex",
                "a",
            ),
            (
                "unreadable is not room",
                &["a claude !refused", "b claude wk:80@100"],
                "claude",
                "b",
            ),
            (
                "unreadable ranks after no weekly window",
                &["a codex !refused", "b codex 5h:0@1"],
                "codex",
                "b",
            ),
            (
                "last numbers read stand when a later read failed",
                &["a claude wk:10@10 !refused", "b claude wk:50@100"],
                "claude",
                "a",
            ),
            (
                "a past reset is unknown, not urgent",
                &["a claude wk:50@-1", "b claude wk:50@100"],
                "claude",
                "b",
            ),
            (
                "an implausibly far reset is unknown",
                &["a claude wk:10@2000", "b claude wk:10@100"],
                "claude",
                "b",
            ),
            (
                "over 100 percent is full",
                &["a claude wk:150@1", "b claude wk:50@100"],
                "claude",
                "b",
            ),
            (
                "ties by name",
                &["b claude wk:50@50", "a claude wk:50@50"],
                "claude",
                "a",
            ),
        ];
        for (what, specs, kind, want) in cases {
            assert_eq!(pick(specs, kind).as_deref(), Ok(*want), "{what}");
        }
    }

    #[test]
    fn no_room_says_when_each_is_usable_again() {
        let got = pick(
            &["a claude wk:95@30 5h:99@2", "b claude wk:20@100 5h:93@0.5"],
            "claude",
        )
        .unwrap_err();
        assert_eq!(
            got,
            vec![
                "80% left, resets in 4d 4h, 0.80%/h; 5h at 93%, usable again in 30m",
                "5% left, resets in 1d 6h, 0.17%/h; wk at 95%, usable again in 1d 6h",
            ]
        );
        assert_eq!(pick(&[], "claude"), Err(vec![]));
        assert_eq!(
            pick(&["a claude !refused"], "claude"),
            Err(vec![
                "usage unreadable (refused); start uses it only when --account names it".into()
            ])
        );
    }

    #[test]
    fn out_of_range_input_reads_as_unknown() {
        let lines = |spec: &str| {
            let a = [acct(spec)];
            rank(&a, "claude", None, NOW)[0].line(NOW)
        };
        assert_eq!(
            lines("a claude wk:-20@-5"),
            "100% left, resets at an unknown time, 0.60%/h"
        );
        assert_eq!(
            lines("a claude wk:150@10"),
            "0% left, resets in 10h 0m, 0.00%/h; wk at 100%, usable again in 10h 0m"
        );
        assert_eq!(
            lines("a claude wk:95@-3"),
            "5% left, resets at an unknown time, 0.03%/h; wk at 95%, usable again at an unknown time"
        );
    }

    #[test]
    fn near_limit_names_the_best_other_account() {
        let accounts: Vec<Account> = [
            "a claude wk:96@30",
            "b claude wk:20@100",
            "c claude wk:10@50 5h:91@1",
        ]
        .iter()
        .map(|s| acct(s))
        .collect();
        let told = near_limit(&accounts, "claude", None, "a", "", "w1:p2", NOW).unwrap();
        assert!(told.starts_with("runs on claude account a, whose wk limit is at 96%"));
        assert!(
            told.contains("\nnext: hacc switch claude b --pane w1:p2"),
            "{told}"
        );
        assert!(near_limit(&accounts, "claude", None, "b", "", "p", NOW).is_none());
        let alone = near_limit(&accounts[..1], "claude", None, "a", "m2", "p", NOW).unwrap();
        assert!(
            alone.contains("next: no other claude account has room now"),
            "{alone}"
        );
    }

    #[test]
    fn env_clears_what_the_shell_inherited() {
        let out = "unset CLAUDE_SECURESTORAGE_CONFIG_DIR HACC_CLAUDE_ACTIVE\n\
                   export CLAUDE_SECURESTORAGE_CONFIG_DIR='/s/it'\\''s'\n\
                   export HACC_CLAUDE='work'\n";
        let env = parse_env("claude", out);
        let get = |k: &str| env.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str());
        assert_eq!(get("CLAUDE_CODE_OAUTH_TOKEN"), Some(""));
        assert_eq!(get("HACC_CLAUDE_ACTIVE"), Some(""));
        assert_eq!(get("CLAUDE_SECURESTORAGE_CONFIG_DIR"), Some("/s/it's"));
        assert_eq!(get("HACC_CLAUDE"), Some("work"));
        assert_eq!(env.len(), 4);
        let codex = parse_env(
            "codex",
            "unset CODEX_HOME HACC_CODEX_ACTIVE\nexport HACC_CODEX='login'\n",
        );
        assert_eq!(
            codex,
            vec![
                ("CODEX_HOME".into(), String::new()),
                ("HACC_CODEX_ACTIVE".into(), String::new()),
                ("HACC_CODEX".into(), "login".into())
            ]
        );
    }
}
