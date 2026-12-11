//! Folder trust, checked before a worker starts.
//!
//! Claude Code and Codex ask once per repository, agent kind and machine whether to trust it,
//! and remember the answer for the repository root (a parent folder's trust does not count).
//! A worker that meets that dialog stops until someone answers, and in a team the first start
//! in a repository is when every worker meets it at once. So `start` reads the agent's own
//! trust record on the worker machine first: a trusted repository starts as before, an
//! untrusted one starts only with --trust-repo or under HORCH_TRUSTED_ROOTS, and otherwise
//! `start` stops before creating anything and says what to ask the human.

use super::*;

pub enum State {
    Trusted,
    Untrusted,
    /// The record could not be read; start goes ahead and the dialog, if any, escalates.
    Unknown(String),
}

pub struct Check {
    /// The repository root as the agent keys it, when known.
    pub root: Option<String>,
    pub state: State,
}

/// Reads the trust record the worker's shell would use: hacc and others select an account
/// through CLAUDE_CONFIG_DIR / CODEX_HOME in the interactive shell.
const READ: &str = r#"
r=${1/#\~/$HOME}
common=$(git -C "$r" rev-parse --path-format=absolute --git-common-dir 2>/dev/null) || { echo "ERR $1 is not a git repository here"; exit 0; }
[ "${common##*/}" = .git ] || { echo "ERR unusual git directory $common"; exit 0; }
top=${common%/.git}
echo "ROOT $top"
echo "ROOT $(cd -P -- "$top" && pwd -P)"
env=$("${SHELL:-/bin/sh}" -ic 'printf "\nHORCH_ENV %s|%s\n" "${CLAUDE_CONFIG_DIR:-}" "${CODEX_HOME:-}"' </dev/null 2>/dev/null | sed -n 's/^HORCH_ENV //p' | tail -n 1)
claude_dir=${env%%|*}; codex_home=${env#*|}
case $2 in
  claude) f=${claude_dir:-$HOME}/.claude.json ;;
  codex) f=${codex_home:-$HOME/.codex}/config.toml ;;
esac
[ -f "$f" ] || { echo "MISSING $f"; exit 0; }
echo "FILE $f"
echo "---"
cat "$f"
"#;

pub fn check(machine: &str, kind: &str, repo: &str) -> Check {
    let unknown = |why: String| Check {
        root: None,
        state: State::Unknown(why),
    };
    if !matches!(kind, "claude" | "codex") {
        return unknown(format!("{kind} has no known trust record"));
    }
    let out = sh(machine, READ, &[repo, kind]);
    let (head, body) = out
        .stdout
        .split_once("\n---\n")
        .unwrap_or((out.stdout.as_str(), ""));
    let mut roots = vec![];
    for line in head.lines() {
        match line.split_once(' ') {
            Some(("ROOT", r)) if !roots.iter().any(|x| x == r) => roots.push(r.to_string()),
            Some(("ERR", why)) => return unknown(why.to_string()),
            // The agent never ran on this machine: it will ask.
            Some(("MISSING", _)) => {
                return Check {
                    root: roots.first().cloned(),
                    state: State::Untrusted,
                };
            }
            _ => {}
        }
    }
    if roots.is_empty() {
        return unknown(format!(
            "could not read {kind}'s trust record on {}",
            if machine.is_empty() {
                "this machine"
            } else {
                machine
            }
        ));
    }
    let trusted = match kind {
        "claude" => claude_trusts(body, &roots),
        _ => Some(codex_trusts(body, &roots)),
    };
    Check {
        root: roots.first().cloned(),
        state: match trusted {
            Some(true) => State::Trusted,
            Some(false) => State::Untrusted,
            None => State::Unknown(format!("{kind}'s trust record did not parse")),
        },
    }
}

/// `projects[<root>].hasTrustDialogAccepted` in ~/.claude.json.
fn claude_trusts(json: &str, roots: &[String]) -> Option<bool> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let projects = v.get("projects");
    Some(roots.iter().any(|r| {
        projects
            .and_then(|p| p.get(r))
            .and_then(|p| p.get("hasTrustDialogAccepted"))
            .and_then(|x| x.as_bool())
            == Some(true)
    }))
}

/// `[projects."<root>"] trust_level = "trusted"` in ~/.codex/config.toml.
fn codex_trusts(toml: &str, roots: &[String]) -> bool {
    let mut current: Option<&str> = None;
    for line in toml.lines().map(str::trim) {
        if line.starts_with('[') {
            current = line
                .strip_prefix("[projects.\"")
                .and_then(|l| l.strip_suffix("\"]"));
            continue;
        }
        if let Some(root) = current
            && roots.iter().any(|r| r == root)
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "trust_level"
            && value.trim() == "\"trusted\""
        {
            return true;
        }
    }
    false
}

/// HORCH_TRUSTED_ROOTS: colon-separated folders whose repositories the human trusts in advance.
/// Each root matches as written and, where it exists here, with symlinks resolved
/// (/var and /private/var on macOS): git reports the repository root resolved.
pub fn under_trusted_root(root: &str) -> bool {
    std::env::var("HORCH_TRUSTED_ROOTS")
        .unwrap_or_default()
        .split(':')
        .filter(|r| !r.is_empty())
        .flat_map(|r| {
            let written = expand(r);
            let resolved = fs::canonicalize(&written).ok();
            std::iter::once(written).chain(resolved)
        })
        .map(|r| r.to_string_lossy().trim_end_matches('/').to_string())
        .any(|r| root == r || root.starts_with(&format!("{r}/")))
}

/// Before `start` creates anything: may this worker start, and should horch confirm the dialog?
/// Returns the effective --trust-repo, or stops with what to ask the human.
pub fn preflight(machine: &str, kind: &str, repo: &str, trust_repo: bool) -> bool {
    if std::env::var("HORCH_TRUST_CHECK").as_deref() == Ok("0") {
        return trust_repo;
    }
    let c = check(machine, kind, repo);
    let on = if machine.is_empty() {
        "this machine"
    } else {
        machine
    };
    match c.state {
        State::Trusted => trust_repo,
        State::Untrusted if trust_repo => true,
        State::Untrusted if c.root.as_deref().is_some_and(under_trusted_root) => {
            println!(
                "{kind} on {on} has not trusted {} yet; it is under HORCH_TRUSTED_ROOTS, so horch confirms the dialog",
                c.root.as_deref().unwrap_or(repo)
            );
            true
        }
        State::Untrusted => die(&format!(
            "{kind} on {on} has not trusted {} yet, so the worker would stop at its folder-trust dialog. \
             Trust covers the whole repository and its settings can run code. Ask the human once, then start \
             with --trust-repo, or have them add a parent folder to HORCH_TRUSTED_ROOTS",
            c.root.as_deref().unwrap_or(repo)
        )),
        State::Unknown(why) => {
            eprintln!("note: could not check folder trust ({why}); a trust dialog would escalate");
            trust_repo
        }
    }
}

/// horch trust <task>: after the human approves, confirm the folder-trust dialog a worker waits at.
pub fn cmd_trust(mut a: Args) {
    let run = current_run(a.opt("--run"));
    let Some(tid) = a.0.first().cloned() else {
        die("usage: horch trust <task>")
    };
    let argv = vec![
        "trust".to_string(),
        "--run".into(),
        run.clone(),
        tid.clone(),
    ];
    forward_if_remote(&run, &argv);
    let d = RunDir::open(&run);
    let t = d.task(&tid);
    let Some(at) = t.attempts.last().filter(|_| t.status.active()) else {
        die(&format!("task '{tid}' has no running worker"));
    };
    let path = at.path.clone().unwrap_or_default();
    if accept_startup_trust(&at.machine, &at.pane, &at.agent, &at.kind, &path, &at.repo).is_none() {
        die(&format!(
            "{tid} is not at a folder-trust dialog horch recognizes for {path}. Look with {} read {tid}",
            invoke_here()
        ));
    }
    {
        let _l = d.lock();
        let mut t = d.task(&tid);
        t.blocked_notified = false;
        d.save(&t);
    }
    println!(
        "confirmed {}'s folder trust for {tid}; its preamble is delivered when it is idle",
        at.kind
    );
    next::print(&d);
}

/// The folder-trust dialog a blocked worker waits at, if that is what blocks it: the root it asks about.
pub fn waiting_root(machine: &str, pane: &str, kind: &str, path: &str) -> Option<String> {
    let screen = hx(machine, &["agent", "read", pane, "--source", "visible"]);
    if !screen.ok() {
        return None;
    }
    repository_trust_dialog(kind, path, &screen.stdout).map(|(root, _)| root.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_record() {
        let json = r#"{"projects":{"/r":{"hasTrustDialogAccepted":true},"/s":{"hasTrustDialogAccepted":false}}}"#;
        assert_eq!(claude_trusts(json, &["/r".into()]), Some(true));
        assert_eq!(claude_trusts(json, &["/s".into()]), Some(false));
        assert_eq!(claude_trusts(json, &["/x".into(), "/r".into()]), Some(true));
        // A parent folder's trust does not count.
        assert_eq!(claude_trusts(json, &["/r/sub".into()]), Some(false));
        assert_eq!(claude_trusts("{}", &["/r".into()]), Some(false));
        assert_eq!(claude_trusts("not json", &["/r".into()]), None);
    }

    #[test]
    fn codex_record() {
        let toml = "model = \"x\"\n\n[projects.\"/r\"]\ntrust_level = \"trusted\"\n\n[projects.\"/s\"]\ntrust_level = \"untrusted\"\n\n[other]\ntrust_level = \"trusted\"\n";
        assert!(codex_trusts(toml, &["/r".into()]));
        assert!(!codex_trusts(toml, &["/s".into()]));
        assert!(!codex_trusts(toml, &["/other".into()]));
        assert!(!codex_trusts(toml, &["/r/sub".into()]));
    }
}
