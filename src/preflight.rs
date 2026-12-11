//! `horch preflight`: everything a run will need from a person, read before it starts.
//!
//! A worker that meets a folder-trust dialog or an unapproved hwt setup script stops until
//! a person answers, and the first start in a repository is when every worker meets them at
//! once. preflight reads the same records `start` would meet, for each repository, agent
//! kind and machine the lead names, and changes nothing. The lead asks the human once.

use super::*;

/// What a companion tool on one machine adds, and what the run does without it.
enum Hwt {
    Used(u32),
    Missing,
    /// HORCH_WORKTREE_CMD chose another backend.
    Bypassed,
    Unreachable(String),
}

fn hwt_on(machine: &str) -> Hwt {
    if !cfg().worktree_cmd.is_empty() {
        return Hwt::Bypassed;
    }
    match probe_hwt(machine) {
        Ok(0) => Hwt::Missing,
        Ok(c) => Hwt::Used(c),
        Err(e) => Hwt::Unreachable(e),
    }
}

enum Hacc {
    /// hacc speaks horch-accounts 1: start picks each worker's account.
    Plans,
    Found,
    Missing,
    /// hacc or its machine did not answer; horch goes on as if hacc were absent.
    Silent(String),
}

fn hacc_on(machine: &str) -> Hacc {
    match accounts::probe(machine) {
        Ok(1) => Hacc::Plans,
        Err(e) => Hacc::Silent(e),
        Ok(_) if login(machine, "command -v hacc >/dev/null").ok() => Hacc::Found,
        Ok(_) => Hacc::Missing,
    }
}

fn hwt_text(h: &Hwt) -> String {
    match h {
        Hwt::Used(c) => format!(
            "hwt found (contract {c}): new worktrees get the repository's setup, and removal keeps unmerged work"
        ),
        Hwt::Missing => "hwt not found: worktrees are plain git checkouts with no repository setup (dependencies, env files)".into(),
        Hwt::Bypassed => format!("hwt not used: HORCH_WORKTREE_CMD={} makes the worktrees", cfg().worktree_cmd),
        Hwt::Unreachable(e) => e.clone(),
    }
}

fn hacc_text(h: Hacc) -> String {
    match h {
        Hacc::Plans => {
            "hacc found: each worker starts on the account with the most weekly quota to spend before its reset, and tree shows the pool".into()
        }
        Hacc::Found => {
            "hacc found without account planning (it needs `hacc contract` to print horch-accounts 1, and HORCH_ACCOUNTS not 0): workers use their shell's account, and tree shows each agent's account and usage".into()
        }
        Hacc::Missing => {
            "hacc not found: tree shows no account or usage, and an agent at its usage limit waits for the human to switch accounts".into()
        }
        Hacc::Silent(why) => format!(
            "{why}; horch goes on as if hacc were absent, so workers use their shell's account"
        ),
    }
}

/// One line for `init`: the companion tools on this machine.
pub fn tools_line(machine: &str) -> String {
    format!(
        "tools: {}; {}",
        hwt_text(&hwt_on(machine)),
        hacc_text(hacc_on(machine))
    )
}

enum Setup {
    NoScripts,
    Approved,
    Unapproved,
    Unknown(String),
}

/// (identity, setup, archive) from the review `hwt trust <repo>` prints before it asks.
fn parse_review(stderr: &str) -> Option<(&str, &str, &str)> {
    let rest = &stderr[stderr.find("Repository: ")? + "Repository: ".len()..];
    let (identity, rest) = rest.split_once("\nSetup script:\n")?;
    let (setup, rest) = rest.split_once("\nArchive script:\n")?;
    let (archive, _) = rest.split_once("\nhwt: review the scripts above")?;
    Some((identity, setup, archive))
}

/// The key hwt files an approval under: sha256 over each script with its length before it.
fn scripts_hash(setup: &str, archive: &str) -> Option<String> {
    let mut bytes = vec![];
    for s in [setup, archive] {
        bytes.extend((s.len() as u64).to_be_bytes());
        bytes.extend(s.as_bytes());
    }
    ["sha256sum", "shasum -a 256"].iter().find_map(|tool| {
        let mut words = tool.split(' ');
        let mut c = Command::new(words.next()?);
        c.args(words);
        let out = run(c, Some(&bytes));
        let hex = out.stdout.split_whitespace().next()?;
        (out.ok() && hex.len() == 64).then(|| hex.to_string())
    })
}

/// Has the human approved the setup hwt would run for `repo` on `machine`? Reads only: with
/// no terminal on stdin, `hwt trust` prints the scripts and approves nothing.
fn setup_of(machine: &str, repo: &str) -> Setup {
    let review = hwt(machine, &["trust", repo]);
    let Some((identity, setup, archive)) = parse_review(&review.stderr) else {
        let why = review.both();
        return Setup::Unknown(why.trim().lines().last().unwrap_or("no output").into());
    };
    if setup.is_empty() && archive.is_empty() {
        return Setup::NoScripts;
    }
    let Some(hash) = scripts_hash(setup, archive) else {
        return Setup::Unknown("no sha256sum or shasum to compare its approvals".into());
    };
    let list = hwt(machine, &["trust", "--list", "--json"]);
    let entries: Vec<serde_json::Value> = serde_json::from_str(&list.stdout).unwrap_or_default();
    if entries
        .iter()
        .any(|e| e["identity"] == identity && e["hash"] == hash.as_str())
    {
        Setup::Approved
    } else {
        Setup::Unapproved
    }
}

/// horch preflight [--repo PATH]... [--agent KIND]... [--machine M]... [--model KIND=MODEL[@EFFORT]]...
pub fn cmd_preflight(mut a: Args) {
    let mut many = |name| std::iter::from_fn(|| a.opt(name)).collect::<Vec<String>>();
    let repos = many("--repo");
    let given = many("--model");
    let kinds = Some(many("--agent"))
        .filter(|k| !k.is_empty())
        .unwrap_or_else(|| vec!["codex".into()]);
    let machines = Some(many("--machine"))
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| vec![String::new()]);
    if !a.0.is_empty() {
        die(
            "usage: horch preflight [--repo PATH]... [--agent codex|claude]... [--machine M]... [--model KIND=MODEL[@EFFORT]]...",
        );
    }
    let models = models::defaults(given.clone()).unwrap_or_else(|e| die(&e));
    let trust_repo = std::env::var("HORCH_TRUST_REPO").as_deref() == Ok("1");
    let (mut needs, mut ready): (Vec<String>, Vec<String>) = (vec![], vec![]);
    let mut item = |needs_you: bool, topic: &str, text: String| {
        let line = format!("{topic:<7} {text}");
        if needs_you {
            needs.push(line)
        } else {
            ready.push(line)
        }
    };
    for m in &machines {
        let on = if m.is_empty() {
            "this machine"
        } else {
            m.as_str()
        };
        let hwt = hwt_on(m);
        for repo in &repos {
            for kind in &kinds {
                let c = trust::check(m, kind, repo);
                let root = c.root.as_deref().unwrap_or(repo);
                match c.state {
                    trust::State::Trusted => {
                        item(false, "trust", format!("{kind} on {on} trusts {root}"))
                    }
                    trust::State::Untrusted if trust_repo => item(
                        false,
                        "trust",
                        format!(
                            "{kind} on {on} has not trusted {root}; HORCH_TRUST_REPO=1 confirms the dialog"
                        ),
                    ),
                    trust::State::Untrusted if trust::under_trusted_root(root) => item(
                        false,
                        "trust",
                        format!(
                            "{kind} on {on} has not trusted {root}; it is under HORCH_TRUSTED_ROOTS, so horch confirms the dialog"
                        ),
                    ),
                    trust::State::Untrusted => item(
                        true,
                        "trust",
                        format!(
                            "{kind} on {on} has not trusted {root}. Trust covers the whole repository and its settings can run code. \
                             If the human agrees, start with --trust-repo (or they add a parent folder to HORCH_TRUSTED_ROOTS)"
                        ),
                    ),
                    trust::State::Unknown(why) => item(
                        true,
                        "trust",
                        format!(
                            "could not read {kind}'s trust record on {on} for {repo} ({why}); a dialog there would stop the worker"
                        ),
                    ),
                }
            }
            if !matches!(hwt, Hwt::Used(_)) {
                continue;
            }
            match setup_of(m, repo) {
                Setup::NoScripts => {
                    item(false, "setup", format!("{repo} has no hwt setup scripts"))
                }
                Setup::Approved => item(
                    false,
                    "setup",
                    format!("the human approved {repo}'s current hwt setup scripts on {on}"),
                ),
                Setup::Unapproved if trust_repo => item(
                    false,
                    "setup",
                    format!(
                        "{repo}'s hwt setup scripts are not approved on {on}; HORCH_TRUST_REPO=1 approves them at start"
                    ),
                ),
                Setup::Unapproved => item(
                    true,
                    "setup",
                    format!(
                        "hwt runs {repo}'s setup scripts in every new worktree, and the human has not approved them on {on}. \
                         They review with `hwt trust {repo}` and approve with --yes; --trust-repo on start also approves them"
                    ),
                ),
                Setup::Unknown(why) => item(
                    true,
                    "setup",
                    format!("could not read hwt's setup review for {repo} on {on}: {why}"),
                ),
            }
        }
        let unreachable = matches!(hwt, Hwt::Unreachable(_));
        item(unreachable, "tools", format!("{on}: {}", hwt_text(&hwt)));
        if !unreachable {
            item(false, "tools", format!("{on}: {}", hacc_text(hacc_on(m))));
            for (needs_you, text) in accounts::preflight(m, &kinds, &models) {
                item(needs_you, "account", text);
            }
        }
    }
    let unset: Vec<&str> = kinds
        .iter()
        .map(String::as_str)
        .filter(|k| !models.contains_key(*k) && models::takes_model(k))
        .collect();
    if !models.is_empty() {
        item(
            false,
            "models",
            format!(
                "workers start on {}, unless start names another with --model; other kinds run on their agent's default",
                models::line(&models)
            ),
        );
    }
    if !unset.is_empty() {
        item(
            true,
            "models",
            format!(
                "which models may {} workers use, and which by default? Skip this if the human already said; \
                 without an answer each runs on its agent's default. Record the default with horch init --model {}=<model>",
                unset.join(" and "),
                unset[0]
            ),
        );
    }
    item(
        true,
        "grants",
        "what may workers do without asking (for example push branches, open PRs, merge)? \
         Skip this if the human already said. Record it with horch init --grant"
            .into(),
    );
    let h = invoke_here();
    for (title, lines) in [("needs you", &needs), ("ready", &ready)] {
        if !lines.is_empty() {
            println!("{title} ({})", lines.len());
            for l in lines {
                println!("  {l}");
            }
            println!();
        }
    }
    let init_models: String = given.iter().map(|g| format!(" --model {g}")).collect();
    let init = format!("{h} init{init_models} --grant \"<what they allow>\" \"<objective>\"");
    if needs.len() > 1 {
        println!(
            "next: ask the human the {} items under \"needs you\" in one message, then {init}",
            needs.len()
        );
    } else {
        println!("next: {init}   (ask about grants first unless the human already said)");
    }
}
