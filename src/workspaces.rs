//! Repository workspaces that herdr opens by itself.
//!
//! `herdr worktree create` opens a workspace for the source repository when none is open, so
//! that worktree workspaces group under it, and `herdr worktree remove` leaves it open. Both
//! worktree backends go through it, so every first start in a repository left one behind.
//! horch records the ones a start caused, in a registry shared by all runs on this machine,
//! and closes each once it is idle: no worktree of that repository open, no agent, one pane.
//! Each record names the run whose start opened it, so that run's close can say why one stays.

use super::*;

pub struct Ws {
    pub id: String,
    pub label: String,
    linked: bool,
    repo_root: Option<String>,
    pub checkout: Option<String>,
    agent: bool,
    panes: u64,
}

/// herdr's workspaces on a machine, or None if herdr did not answer.
pub fn list(machine: &str) -> Option<Vec<Ws>> {
    let r = hx(machine, &["workspace", "list"]);
    let v: serde_json::Value = serde_json::from_str(&r.stdout).ok()?;
    let all = json_at(&v, &["result", "workspaces"])?.as_array()?;
    Some(
        all.iter()
            .filter_map(|w| {
                let s = |p: &[&str]| json_at(w, p).and_then(|x| x.as_str()).map(String::from);
                Some(Ws {
                    id: s(&["workspace_id"])?,
                    label: s(&["label"]).unwrap_or_default(),
                    linked: json_at(w, &["worktree", "is_linked_worktree"])
                        .and_then(|x| x.as_bool())
                        .unwrap_or(false),
                    repo_root: s(&["worktree", "repo_root"]),
                    checkout: s(&["worktree", "checkout_path"]),
                    agent: s(&["agent_status"]).is_some_and(|st| st != "unknown"),
                    panes: json_at(w, &["pane_count"])
                        .and_then(|x| x.as_u64())
                        .unwrap_or(1),
                })
            })
            .collect(),
    )
}

/// Ids of the workspaces open now, to compare after a start.
pub fn snapshot(machine: &str) -> Vec<String> {
    list(machine)
        .unwrap_or_default()
        .into_iter()
        .map(|w| w.id)
        .collect()
}

fn registry() -> PathBuf {
    cfg().state.join("repo-workspaces")
}

/// After a start: record a repository workspace that appeared with the worker's workspace.
pub fn adopt(machine: &str, before: &[String], placed: &str, run: &str) {
    let Some(now) = list(machine) else { return };
    let Some(root) = now
        .iter()
        .find(|w| w.id == placed)
        .and_then(|w| w.repo_root.clone())
    else {
        return;
    };
    for w in &now {
        if w.id != placed
            && !w.linked
            && w.repo_root.as_deref() == Some(root.as_str())
            && !before.contains(&w.id)
        {
            let _ = fs::create_dir_all(registry());
            let name = format!("{}@{}", machine_label(machine), w.id.replace(':', "_"));
            let _ = fs::write(
                registry().join(name),
                format!("{machine}\n{}\n{run}\n", w.id),
            );
        }
    }
}

fn machine_label(machine: &str) -> &str {
    if machine.is_empty() { "local" } else { machine }
}

/// What `close_idle` closed, and the recorded workspaces it had to leave open, with why.
pub struct Idle {
    pub closed: Vec<String>,
    pub kept: Vec<cleanup::Leftover>,
}

/// Close recorded repository workspaces that are idle now.
pub fn close_idle() -> Idle {
    let mut lists: BTreeMap<String, Option<Vec<Ws>>> = BTreeMap::new();
    let mut idle = Idle {
        closed: vec![],
        kept: vec![],
    };
    for entry in ls(&registry()) {
        let path = registry().join(&entry);
        let text = fs::read_to_string(&path).unwrap_or_default();
        let mut lines = text.lines().map(String::from);
        let (machine, id, run) = (
            lines.next().unwrap_or_default(),
            lines.next().unwrap_or_default(),
            lines.next().unwrap_or_default(),
        );
        let mut keep = |why: Why, detail: &str| {
            idle.kept.push(cleanup::Leftover {
                what: cleanup::What::Workspace,
                at: id.clone(),
                host: cleanup::host_name(&machine),
                run: run.clone(),
                task: None,
                repo: None,
                why,
                detail: detail.into(),
                fix: format!(
                    "{} close --run {run} again once it is free, or close the workspace yourself",
                    invoke_here()
                ),
            })
        };
        let Some(all) = lists
            .entry(machine.clone())
            .or_insert_with(|| list(&machine))
            .as_ref()
        else {
            keep(
                cleanup::failed(&machine, 255),
                "a start opened this repository workspace; herdr did not answer",
            );
            continue;
        };
        let Some(w) = all.iter().find(|w| w.id == id) else {
            let _ = fs::remove_file(&path);
            continue;
        };
        let worktrees_open = all
            .iter()
            .any(|o| o.linked && o.repo_root.is_some() && o.repo_root == w.repo_root);
        let why = if worktrees_open {
            Some("another worktree of the repository is open")
        } else if w.agent {
            Some("an agent runs in it")
        } else if w.panes > 1 {
            Some("it has more than one pane")
        } else if hosts_caller(&machine, &id) {
            Some("it holds the pane running horch; a horch command from another pane closes it")
        } else {
            None
        };
        if let Some(why) = why {
            keep(
                Why::InUse,
                &format!("repository workspace a start opened ({}): {why}", w.label),
            );
            continue;
        }
        if hx(&machine, &["workspace", "close", &id]).ok() {
            let _ = fs::remove_file(&path);
            idle.closed.push(format!(
                "closed repository workspace {id} ({}) that a start opened",
                w.label
            ));
        } else {
            keep(
                Why::Unknown,
                &format!(
                    "repository workspace a start opened ({}): closing it failed",
                    w.label
                ),
            );
        }
    }
    idle
}

/// The workspace of the pane running horch, which must not close under it.
/// Focus does not count: a workspace focused by chance would otherwise pile up.
fn hosts_caller(machine: &str, id: &str) -> bool {
    machine.is_empty()
        && std::env::var("HERDR_PANE_ID")
            .is_ok_and(|p| p.split_once(':').is_some_and(|(w, _)| w == id))
}

/// Workspaces whose checkout no longer exists and that run no agent: a shell in a deleted folder.
pub fn dead(machine: &str) -> Option<Vec<Ws>> {
    let all = list(machine)?;
    let paths: Vec<&str> = all.iter().filter_map(|w| w.checkout.as_deref()).collect();
    let missing: Vec<String> = if machine.is_empty() {
        paths
            .iter()
            .filter(|p| !Path::new(p).exists())
            .map(|p| p.to_string())
            .collect()
    } else {
        sh(
            machine,
            r#"for p; do [ -e "$p" ] || echo "$p"; done"#,
            &paths,
        )
        .stdout
        .lines()
        .map(String::from)
        .collect()
    };
    Some(
        all.into_iter()
            .filter(|w| !w.agent && !hosts_caller(machine, &w.id))
            .filter(|w| w.checkout.as_ref().is_some_and(|p| missing.contains(p)))
            .collect(),
    )
}
