# herdr-orchestration

Let one coding agent run a team of them. Coordinator/worker orchestration for coding agents on [herdr](https://herdr.dev), driven by the `horch` command.

You talk to one agent, the director. It coordinates the team: it splits the work into tasks and starts a worker agent for each, every worker in its own git worktree. Workers send questions and reports back as mail. The coordinator is woken when mail arrives, answers, and moves on. A worker whose task turns out big can coordinate a team of its own, as a manager, so the team grows into a tree and shrinks back as work settles.

horch is one binary installed as a herdr plugin. If you run herdr, you need nothing else. All state is plain files.

> Status: experimental (0.11). Tested with Claude Code and Codex on macOS across two machines; installation verified on Linux (x86_64, arm64). Commands and state files may change.

## Quick start

```sh
herdr plugin install puhpowee-ai/herdr-orchestration
```

Then, in a herdr pane, tell your agent what you want and that it should use horch:

> Use horch; run `horch guide` first. Split it into tasks: the API change, the form, and the e2e test that depends on both. Start Codex workers in ~/src/app and keep me posted.

The coordinator runs `horch preflight` and asks you once for whatever needs a person, then `horch init`, `horch add` and `horch start`, and ends its turn. When a worker writes, horch types this into the coordinator's pane:

```
[horch] 1 unread message(s) in run r1204-161200-k3m: question from web.
next: horch check --run r1204-161200-k3m
```

The coordinator reads the mail, answers or starts the next task, and reports to you.

## How it works

```
director (your pane)                     run R0
 ├── api    codex    worktree horch/api-k3m        completed
 ├── form   codex    worktree horch/form-k3m       waiting (asked a question)
 └── e2e    claude   managing ──▶ run R1, led by the e2e worker
             ├── fixtures   codex
             └── flows      codex   (on another machine)
```

- **Tasks** have dependencies. A task becomes ready when every task it depends on has completed.
- **Workers** start in a fresh worktree branched from `origin/<default branch>` after a fetch. The first message a worker gets is a preamble with the exact commands for talking to its coordinator and the run's grants. It also says what a worker's skills mean here: "ask your human partner" is `horch ask`, a menu of ways to finish the branch is answered by `horch done`, and worktrees its own subagents made are its to remove. `start` notes each path the spec names that the worker's machine does not have. A word counts as a path when it starts with `~/` or with a top-level folder of the coordinator's machine, and does not follow an HTTP method, so `GET /usr/42` is a route, not a path.
- **herdr's list shows the team.** One worktree is one herdr workspace, labeled `<repo> · <task>`, and its tab is labeled with the task id. The label names the task because herdr draws a worktree as a child row under its repository with no branch. With a few rows in your herdr config, each team has a color, each worker shows its name and status, and a sub-team's workers read `<leading task> > <task>`; without them the list looks as it always did. See [herdr's sidebar](#herdrs-sidebar). horch leaves the order of workspaces to herdr, which keeps a repository's worktrees under it.
- **Joining a checkout.** A worker that only needs to look at another task's checkout, such as a reviewer or a check run, starts with `horch start <id> --join <task>`: a new tab labeled with its id in that task's workspace, and no worktree of its own. Its preamble says the checkout belongs to that task: read and run there, report to the coordinator, and commit only if the spec says so. Cleaning it closes only its tab, and the owner's checkout is not removed while a joined task is still open. A task with no live checkout cannot be joined. `tree` draws a joined task under the task whose checkout it shares.
- **Every output says what is next.** While a step remains, each command, wake-up, reminder and escalation ends with a `next:` line computed from the run's state: unread mail first, then a question waiting for an answer, a failed worker kept for the coordinator, a worker at a dialog, a ready task to start, and cleanup and close once everything settled. When there is nothing to do but wait, it says `end your turn; horch wakes you when a worker writes, by typing into this pane, so do not sleep, wait or poll`. `tree --json` carries the same line as `next`. `doctor` ends with the first finding it did not fix, and `close` with the first thing that stays. `guide` and `help` print text and no `next:` line, and so does `close` once nothing is left.
- **Mail, not screen scraping.** Workers run `horch ask`, `horch escalate` or `horch done`. The message lands in the coordinator's mailbox and the coordinator gets the one-line wake-up above.
- **Wake-ups respect the agent.** Claude Code reads input typed during a turn after its current step, so a Claude coordinator is woken right away. Codex takes input during a turn as a change of direction, so horch waits until a Codex agent is idle. Before sending a wake-up, preamble, reply, reminder, or cancellation notice, horch reads the visible Claude Code or Codex input box. A recognized draft or a blocked agent holds delivery. If horch cannot recognize the input box, it delivers only when the agent is idle or done.
- **Messages are confirmed, not just typed.** horch submits with `herdr agent prompt --wait`, which fails when the agent does not start working within five seconds. Text left sitting in the input box is submitted once; text that vanished stays queued and goes out at the next chance. After three failed tries to an idle worker, the coordinator gets an escalation, once.
- **Nothing waits unnoticed.** horch knows which mail the coordinator has not read and which workers wait on a question the coordinator read but did not answer. When the coordinator ends a turn with either still open, horch reminds it, at most three times for the same thing. A wake-up lists what arrived and from whom. If another agent session now runs in the coordinator's pane, horch does not type into it.
- **Missed events are retried.** Every hook event, from any pane, also delivers replies that have waited over thirty seconds for an idle worker and tells the coordinator about mail it was never told about.
- **A heartbeat per run catches quiet stalls.** herdr has no timer, so a run where everyone is quiet would wait forever. `init` starts one small `horch _heartbeat` process per run. It wakes every minute, retries missed deliveries, and tells the coordinator once per stretch when a working worker's screen has not changed for ten minutes, when a message has not reached its worker for five, or when a worker has waited at a dialog for ten. Timers, spinners and token counts do not count as change. A run with nothing wrong never wakes the coordinator. The heartbeat exits when its run closes; any hook event or `doctor --fix` restarts one that is gone. This follows [Orca](https://github.com/stablyai/orca), which turns each kind of stall into an escalation for the coordinator rather than waking it on a clock.
- **The hook watches every worker.** On herdr's `pane.agent_status_changed` event, horch delivers queued replies to workers that went idle, and tells the coordinator when a worker's turn ends without a report or stops at a dialog.
- **Held delivery.** If horch sees a draft in an eligible pane, it rechecks for up to two seconds. After that, the next idle or done status event retries delivery. Clearing a draft after the retry window may produce no event. Submitting a turn lets delivery resume when the turn settles, and `horch check` can read coordinator mail at any time. Herdr exposes the screen read and prompt submission as separate operations, so keystrokes that arrive between them can still race delivery.
- **Trees.** A worker runs `horch init --parent <run> --task <task>` to coordinate a sub-run; its task shows as `managing`. It can report `done` only after its sub-run settles, and reporting closes the sub-run. By default each coordinator runs at most 4 workers at once and trees are at most 3 levels deep.
- **Several machines.** `horch start --machine <host>` runs a worker on another herdr machine. Its commands and status changes reach the coordinator over ssh.
- **The right model for each task.** `horch init --model claude=<model>@<effort> --model codex=<model>` records the human's model per agent kind, and every worker of that kind that names none starts on it. `start --model MODEL [--effort LEVEL]` sets one task's model; `--model` replaces the run's model and its effort, and `--effort` alone keeps the run's model. horch passes them in the agent's own flags: `--model` and `--effort` for Claude Code, `-m` and `-c model_reasoning_effort=` for Codex. horch knows no model names. It refuses a model for an agent kind whose flags it does not know, rather than guess. Sub-runs inherit the run's models and cannot set their own, and the preamble names them. The attempt records the model, and `tree` and `tree --json` show it with each task and the run's models above the tasks. With no model set, every agent starts with no arguments, as before.

The worker preamble, pointer wake-ups, settling a task on its report, and the three-failure breaker come from [Orca](https://github.com/stablyai/orca)'s orchestration.

## Before you start

- **Workers run with your agent settings.** If your agent asks for approval before running commands, every worker will, and each dialog reaches the coordinator as an escalation. Decide how much autonomy workers get in your Claude Code or Codex config before starting a team.
- **Ask the human once.** `horch preflight --repo PATH [--agent KIND]... [--machine M]...` reads, without changing anything, what the run will need from a person: each agent kind's folder trust for each repository and machine, whether hwt's setup scripts for the repository are approved (when hwt makes the worktrees), which models the team may use, and what workers may do without asking. With `--model KIND=MODEL[@EFFORT]`, it lists those models, asks only about the agent kinds without one, and names the account each kind would get on its model. It also says which companion tools it found, [herdr-worktree](https://github.com/puhpowee-ai/herdr-worktree) and [herdr-accounts](https://github.com/puhpowee-ai/herdr-accounts), and what the run lacks without each. `init` prints the same tool line. The output groups items as "needs you" and "ready" and ends with a `next:` line.
- **Grants.** `horch init --grant "push branches" --grant "open PRs" "<objective>"` records what the human allowed every worker in the run without asking again. Each worker's preamble lists the grants and says to push, merge, deploy or act outside the machine only as far as the spec or the grants allow. Sub-runs inherit their parent's grants and cannot add their own. `tree` shows them.
- **New repositories ask for trust.** Claude Code and Codex ask once per repository, agent kind and machine, and remember the answer for the repository root. Trust given to a parent folder does not count. A worker that meets this dialog stops, and the first start in a repository is when every worker meets it. So `start` first reads the agent's trust record on the worker machine. It reads `.claude.json` or the Codex `config.toml`, in the directories the worker's interactive shell selects. If the agent has not trusted the repository, `start` stops before it creates anything and says to ask the human once. After the human approves, start again with `--trust-repo`. To approve in advance, set `HORCH_TRUSTED_ROOTS` to colon-separated folders: repositories under them start as if `--trust-repo` were given. If the record cannot be read, `start` goes ahead with a note, and a dialog escalates as before. If a worker does wait at the dialog, `tree` and the escalation name the repository, and `horch trust <task>` confirms it once the human approves. `HORCH_TRUST_CHECK=0` turns the check off. By default, horch escalates the startup dialog for a human to review. Use `horch start ... --repo PATH --trust-repo` to approve trust for that repository, or set `HORCH_TRUST_REPO=1` to opt in for every start in that environment. Trust is saved by the agent for the **whole repository**, including future changes, and its settings can run code automatically. Use this option only for a repository whose contents and settings you trust. Horch confirms only the recognized Claude Code or Codex startup dialog when it names the exact worktree created by the built-in backend or herdr-worktree and the displayed repository root resolves to `--repo` on the worker machine. All other dialogs still escalate.
- **git must work without prompts** on every machine that creates worktrees. horch fetches before branching and stops with an error if it cannot.
- **Dependency setup.** Use herdr-worktree, a herdr `worktree.created` plugin, or a custom backend to prepare dependencies for workers.

## Install

```sh
herdr plugin install puhpowee-ai/herdr-orchestration
```

herdr runs `scripts/install.sh`. It downloads the release binary for your platform (macOS or Linux, arm64 or x86_64), checks its sha256, puts it in the plugin as `bin/horch`, and links `~/.local/bin/horch` unless that name is taken. With no matching release it builds with `cargo` if you have it.

Install on every machine that runs a coordinator or workers. For remote workers, the coordinator checks PATH over ssh in the worker machine's login shell. The preamble uses `horch` if the shell resolves it to the plugin binary. Otherwise, it gives the plugin binary's full path.

Requirements: herdr 0.9.5 or later. For workers on other machines: ssh without prompts in both directions, and each machine's herdr machine label, ssh alias and short hostname must agree (or set `HORCH_HOST`).

From a checkout:

```sh
git clone https://github.com/puhpowee-ai/herdr-orchestration && cd herdr-orchestration
sh scripts/install.sh            # HORCH_BUILD_FROM_SOURCE=1 builds with cargo instead of downloading
herdr plugin link "$PWD"
```

### The guide and the skill

`horch guide` prints how to coordinate a team with horch: who does what, how a run goes from `preflight` to `close`, what a spec holds, and how the coordinator stays unblocked. It names roles and reasons and leaves the steps to the `next:` lines. References on sub-teams, plugins, accounts, other machines and cleanup open on demand. The text is compiled into the binary, so it always matches the installed version. `horch guide --references` lists the references, `--reference NAME` prints one, and `--full` prints the guide with all of them.

The install also writes a small `herdr-orchestration` skill to `~/.agents/skills/herdr-orchestration/SKILL.md` and, if `~/.claude` exists and has no skill of that name, links it as `~/.claude/skills/herdr-orchestration`. The skill only tells an agent to run `horch guide`. A reinstall replaces it while its `Installed by horch` line is intact; delete that line to keep your own edits. `HORCH_INSTALL_SKILL=0` skips the skill. `horch guide --stub` prints the file the install writes.

## Commands

Coordinator, from its herdr pane:

```sh
horch preflight --repo ~/src/app --agent codex # what the run needs from a person; ask them once
horch init --grant "push branches" "Add login" # start a run led by this pane; --grant and --model KIND=MODEL are repeatable
horch add api --spec-file api.md               # a task; ids match [a-z][a-z0-9_-]{0,27}
horch add web --deps api "Wire the form to the new API; tests pass"
horch start api --repo ~/src/app --agent codex # also --agent claude, --model M, --effort LEVEL, --machine M, --account NAME, --branch B, --base REF, --trust-repo
horch start review --join api --agent claude   # a tab in api's checkout, for a review or a check run
horch check                                    # read new mail; cleans up workers whose done report it shows
horch reply web "Use option A"                 # answer a worker; delivered when it is idle
horch ls                                       # this run
horch tree                                     # the run tree with live agents and what needs attention (--json, --all)
horch read web                                 # a worker's recent screen
horch cancel web                               # stop a worker (--all: the whole run)
horch clean                                    # remove worktrees of finished tasks (or: clean web)
horch close                                    # finish the run: tasks settled, mail read, worktrees removed
horch doctor                                   # find runs and tasks herdr no longer backs (--fix repairs)
horch trust web                                # after the human approves, confirm the folder-trust dialog web waits at
```

Workers, as their preamble tells them:

```sh
horch ask      --run R --task T "Which config file is canonical?"
horch escalate --run R --task T "CI secret missing"
horch done     --run R --task T --outcome succeeded "Did X. Found Y. Left Z. PR #12."
```

Start a run with `horch init --nudge-worker "<objective>"` to try a one-time reminder per worker attempt. When a running worker ends a turn without reporting, horch checks that its pane is idle and prompts it to send `done` or `ask`. An occupied input box defers the reminder. A subsequent reportless turn or a failed prompt escalates to the coordinator. Workers waiting after `ask`, approval dialogs, and manager stalls follow their usual paths. The reminder is opt-in while we measure how often it recovers reports and how often an idle notification arrives before a turn is actually over.

Every command refuses an option it does not take before it does anything, so a typo such as `check --keep-worktree` changes nothing. Text that starts with `--` goes after a lone `--`, as in `horch done --run R --task T --outcome failed -- "--single was ignored"`. A command that takes no text reads `--name=value` as `--name value`, as in `start t --model=m9`. A command that takes text (init, add, reply, ask, escalate, done) keeps every word as typed and refuses one that starts with `--name=` for one of its own options, because it could be the option or text; write `--name value` for the option, or put the text after a lone `--`.

Task status: `pending → ready → running ⇄ waiting → completed | failed | cancelled`, and `managing` while a worker coordinates a sub-run. A task that failed 3 times needs `start --force`.

If replies are queued when a worker runs `done`, horch prints them in the command output and refuses the report. The worker acts on the replies and runs `done` again. The coordinator can send replies until the task settles.

`read` shows recent history when available. If Herdr cannot read that history, for example when the worker is at a startup dialog, horch labels the output and shows the visible screen.

`cancel` drops queued replies and cancels any sub-run the worker coordinates. It interrupts a working agent only when its input box is empty. The cancellation notice waits for a clear input box. A cancelled task is not a failure and can be started again. Its worktree stays for inspection.

If agent startup fails after worktree creation, `start` returns the task to ready and reports the startup error, the last available pane output, and the rollback result. The built-in backend removes the new checkout and its workspace. It deletes a branch only if this start created it and its tip is still at the starting commit. If Git refuses to remove a dirty checkout, horch reports the cleanup error.

### Cleaning up

A worker's job ends when the coordinator reads its report. When `check` shows a `done` report:

- **completed**: horch removes the worker's pane and checkout right away. If the worker is still finishing its turn, horch waits up to 15 seconds; after that, the next hook event or heartbeat tick that finds the worker idle removes them. `check --keep-worktrees` skips this. If the worker led a sub-run, its own workers go first.
- **failed**: nothing is removed. A failure is the coordinator's to judge, so the worktree and pane stay for `read`. `check`, `tree` and the reminder at the end of the coordinator's turn (up to 3 times) say so until the coordinator retries with `start` or discards with `clean <task>`.

A task started with `--join` owns no checkout: cleaning it closes its tab, and the checkout it shares is removed with its owner, after every joined task in it is cleaned. `close` cleans joined tasks first. horch does not rely on the record of a join for that: while another uncleaned task records the same checkout, no task removes it. If a task file lost that record (horch 0.5.0 rewrites task files without it), cleaning names both tasks, and `clean --force` on the one that joined closes only its tab.

`clean` does the same for every settled task, or only for the tasks it names. Commits found nowhere else (on no remote, no other branch, and not in origin's default branch history, such as after a squash merge even when later commits changed the same lines; Git 2.38 or later) keep their branch: the checkout goes and the branch stays for the coordinator to merge or review. Uncommitted work keeps the whole worktree, and `--force` discards it. `clean` also stops processes still running in the removed worktree, such as background commands an interrupted agent left behind.

horch finds a checkout by its path, so one whose workspace was closed by hand is still removed: the built-in backend removes it with `git worktree remove`, and hwt contract 3 takes the path. A checkout deleted by hand leaves a git registration that would keep its branch checked out in a folder that is gone; horch drops that one registration.

`start` on a failed or cancelled task first cleans its previous attempt the same way, so the new worker continues on the kept branch. If the previous checkout has uncommitted work, `start` refuses and says how to look at it or discard it.

### Seeing the whole team

`tree` joins horch's state with what herdr sees now, with one `herdr agent list` per machine. It lists what waits on a person first, such as a worker at a folder-trust or other dialog, then what needs the coordinator, then the run's grants, the tasks, and the `next:` line. Each task shows its status, agent and machine, herdr's live status of the agent, how long ago it last changed, and whether its worktree is still there. If [herdr-accounts](https://github.com/puhpowee-ai/herdr-accounts) publishes the account and usage on a pane, `tree` shows those too. Items that need someone come first, each with the command that resolves it: unread mail, a question waiting for a reply, an agent stuck on a dialog, an agent that is no longer running, queued messages, a task at the failure breaker, a worktree left behind, and a run ready to close. Sub-runs of active tasks on other machines are read over ssh. `--json` prints the same snapshot for agents, with `"human": true` on the items that wait on a person. `--all` shows every open run on this machine and flags runs whose coordinator is no longer running.

horch records herdr's agent session id for the coordinator at `init`, and for each worker as soon as herdr knows it: at `start`, or at the worker's first status event within ten minutes of starting. A pane that now runs another session counts as not running, because the new session does not know about the run. Runs from before 0.4 have no recorded session, so a coordinator pane that is still open counts as running.

### herdr's sidebar

horch reports metadata tokens from the source `horch`, which herdr shows only where your config puts them:

- **`team1` … `team6`**: herdr colors a token only by rules on fixed values, and a run id is not one, so each root run takes one of six color slots and reports in it. The value is the agent's position in the tree of runs and its name. There are three positions: the `director` is the root run's agent, the coordinator who answers to you; a `manager` is a worker that runs a team of its own; and a `worker` is everyone else, joined checkers included. A worker becomes a manager when it starts its sub-run and stays one for the rest of that attempt, also while it waits on its coordinator and after it reports, so its position never changes with the status. A worker whose try to start a sub-run was refused, such as for depth, shows as a manager for the rest of that attempt too. A row with a position is a horch agent; a row without one is not. A worker reports `worker <task>`, such as `worker guard`; a worker of a sub-team names the task that coordinates it, such as `worker e2e > fixtures` or `manager e2e > api`, deeper levels chaining the same way, in its root run's slot, so one tree is one color. A sub-run never takes a slot of its own: when horch cannot learn its root's slot, such as for a run from before slots whose parent run is on another machine, the sub-team reports no `team` token rather than a second color, and its other tokens as usual. The director's pane and workspace report `director`, since the workspace already shows its own name, and `close` (or `cancel --all`) takes that token off again, because that workspace is yours and outlives the run. horch keeps the workspace from `init`, so this works after the director's pane is gone, and each `close` of a closed run sends it again, for a herdr that refused it. A run takes a slot that no other open root run on the coordinator's machine uses and that herdr does not already show there, such as the slot of a coordinator on another machine whose workers run here; with all six taken, the one used least. Among slots equally free, the run id picks, so leads on machines that cannot see each other rarely take the same color. A slot is fixed once chosen: if a worker later starts on a machine where another team shows that slot, both teams keep it. Each run's tokens come from the horch of the machine that holds the run, the coordinator's (for a sub-run, the manager's), so a run whose coordinator's machine has an older horch gets none until that horch is updated.
- **`task`**: how the task's work stands: `running`, `waiting`, `completed`, `failed` or `cancelled`, updated by whichever command or hook event changes it. A manager coordinating its sub-team reports `running`, since `manager` already says it leads one; `tree` and `ls` still show horch's own status, `managing`.
- **`run`** and, in a sub-team, **`lead`**: the run id and the task that coordinates it, on the workspace only.
- **`repo`**: the folder name of the worker's repository, the name its workspace label starts with, on a worker's pane only, a joined worker's included. herdr's agents panel orders rows by state or by workspace, never by team, so a worker's row does not sit under its director, and with the workspace label hidden nothing else there says which repository it works in. The director's pane reports none: its row shows its workspace's own name.
- **`checkout`** and **`changes`**: the worker's checkout, written the way oh-my-zsh's default prompt writes a folder, so a git user reads it without a legend: `➜ <worktree folder> git:(<branch>)`, then `changes` with `✗` while it has uncommitted changes or untracked files and `↑<n>` for the commits past the branch it started from (origin's default branch when horch does not know it). Two tokens, because herdr puts a separator between tokens and colors each one whole. On a worker's pane only, a joined worker's included, read and reported by horch on the worker's machine, from a source of its own (`horch-checkout`), when it starts, at each hook event of its pane, and at each heartbeat while it works, so a commit or a switch of branch shows within a minute. `changes` goes away when there is nothing to say.

A worker reports on its workspace and on its pane, since herdr's agents panel reads pane tokens only; `repo` goes on the pane alone. A worker started with `--join` shares its owner's workspace and reports on its own pane only. Workers on other machines get the same, through `herdr --machine`. Runs started by an older horch get a slot and their tokens at the next hook event, from any pane. Older state does not say which attempt of a task led its sub-run, so such a task counts as a manager for its current attempt. State from unreleased builds of this feature is taken as it is: a sub-run that such a build gave a color of its own keeps it.

Every report goes out without waiting for herdr, and a refusal changes nothing in horch. A herdr that hangs on a report leaves one waiting `herdr` process per report until it answers. A report herdr lost or refused is put right at the next hook event of its pane: each event of a worker's or the director's pane reports that pane's tokens again, one or two herdr calls that horch does not wait for. herdr's event does not name the agent session, so a pane whose session was replaced while its attempt is still open gets that task's tokens again at its next event. horch looks things up in herdr only when a root run takes its slot: at `init`, which slots herdr shows and the director's workspace, both at once; when older runs are filled in, which slots herdr shows, asked once per command however many runs it fills in. It waits half a second at most and holds no lock meanwhile. If herdr does not answer in time, the run takes a slot as if herdr showed none. A director whose workspace horch does not know, because herdr did not answer at `init` or an older horch started the run, learns it from the next event of its pane, which names the workspace, so `close` can clear it.

The config below hides the workspace label of a worker's workspace, which contains ` · `, so the colored name takes its place:

```toml
[ui.sidebar.spaces]
rows = [
  ["state_icon",
   { token = "workspace", rules = [{ contains = " · ", hide = true }] },
   { token = "$team1", fg = "#e06c75" }, { token = "$team2", fg = "#61afef" },
   { token = "$team3", fg = "#98c379" }, { token = "$team4", fg = "#e5c07b" },
   { token = "$team5", fg = "#c678dd" }, { token = "$team6", fg = "#56b6c2" },
   { token = "$task", rules = [{ equals = "running", dim = true },
                               { equals = "waiting", fg = "#e5c07b", bold = true },
                               { equals = "failed", fg = "#e06c75", bold = true },
                               { equals = "completed", dim = true },
                               { equals = "cancelled", dim = true }] }],
  ["branch", "git_status"],
]

[ui.sidebar.agents]
rows = [
  ["state_icon",
   { token = "workspace", rules = [{ contains = " · ", hide = true }] },
   { token = "$repo", fg = "#a8adc6" },
   { token = "$team1", fg = "#e06c75" }, { token = "$team2", fg = "#61afef" },
   { token = "$team3", fg = "#98c379" }, { token = "$team4", fg = "#e5c07b" },
   { token = "$team5", fg = "#c678dd" }, { token = "$team6", fg = "#56b6c2" },
   { token = "$task", rules = [{ equals = "running", dim = true },
                               { equals = "waiting", fg = "#e5c07b", bold = true },
                               { equals = "failed", fg = "#e06c75", bold = true },
                               { equals = "completed", dim = true },
                               { equals = "cancelled", dim = true }] }],
  ["$checkout", { token = "$changes", fg = "#e291a8" }],
  ["machine", "agent", "$hacc_account", "terminal_title_stripped"],
]
```

The spaces list then reads like this, each name in its team's color:

```
○ herdr-orchestration · director
  main
  ├─ ◐ manager e2e · running
  ├─ ◐ worker e2e > fixtures · running
  ├─ ◐ worker guard · running
  ├─ ○ worker docs · waiting
  └─ ○ worker lint · completed
```

and the agents panel, three lines per worker and two for the director:

```
◐ herdr-orchestration · worker guard · running
  ➜ horch-guard-k3m git:(horch/guard-k3m) · ✗ ↑2
  laptop · codex · work · Guard a stale pane
◐ herdr-orchestration · worker guard-check · running     (a worker joined to guard's checkout)
  ➜ horch-guard-k3m git:(horch/guard-k3m) · ✗ ↑2
  laptop · claude · personal · check the guard branch
○ herdr-orchestration · director
  laptop · claude · personal · horch director
```

The agents panel colors what it shares with the spaces list the same way: the repository like a workspace name (`#a8adc6`, the default theme's workspace name; without a color the token draws dimmer than the workspace name), the team and status as there, and the checkout like a space's branch line, which herdr's theme draws in its second-line color, with `changes` in the pink herdr's default theme gives a branch's ahead and behind counts (`#e291a8`; match it to your theme). The third line takes the theme's color too.

The repository comes first: a worker's from its `repo` token, the director's from its workspace's own name. `machine` is herdr's name for the machine the agent runs on. `$hacc_account` is the account [herdr-accounts](https://github.com/puhpowee-ai/herdr-accounts) reports; without it the second line skips it.

### Finishing

`close` ends a run. It refuses while a task is open or mail is unread. Then it removes what the run and every sub-run below it made, in every settled state (completed, failed or cancelled), with the same safety checks as `clean`:

- checkouts and their workspaces, workers below a manager before the manager
- local branches whose commits are found somewhere else, including kept branches merged since
- remote `horch/*` branches merged into origin's default branch, when the run has the grant `delete merged branches`; otherwise the audit names each with the `git push origin --delete` that removes it
- repository workspaces its starts opened, and its notes on other machines

It ends with an audit: one line for each thing that stays, with what and where it is, why (uncommitted work, commits found nowhere else, ignored files hwt will not drop, still in use or checked out elsewhere, not granted, its path now holds something else, unread reports, machine unreachable, or unknown), and the command that would finish the job. What horch could not check is listed as unknown, never as gone. Before it removes a checkout or deletes its branch, horch confirms the checkout at the recorded path is the worker's: in the run's repository and on the worker's branch, or detached at a commit that branch made (its tip, or one origin's default branch does not have). Anything else at that path is left alone and listed, and the worker's branch is judged on its own. A remote branch counts as a copy only after a fetch in the same pass answered, and a merged remote branch is deleted only if it still points at the commit horch judged. When nothing is left it says so in one line, and `close --json` prints the same. After the audit, `close` lists worktrees of the run's repositories that appeared after the run's first start there and that no horch run made, such as ones a worker's subagents created, and leaves them alone (`appeared` in `--json`). The `next:` line is the first fix, and running `close` again picks up from there. `cancel --all` closes a run without cleaning it; its `next:` line points at `close`. A sub-run closes when its coordinator reports `done`, and its coordinator's `check` or the root's `close` cleans it.

The state of a closed run whose audit found nothing left and that has no unread mail is deleted `HORCH_PRUNE_DAYS` (14) days later, by the next `init`, `close` or `doctor --fix` on the machine; a sub-run goes only with its run, never on its own.

`doctor` checks every run on this machine against herdr and prints what does not match. It exits 1 when findings remain. With `--fix` it does only what is safe:

- cancels an active task whose agent is gone (outcome `lost`), and cancels any sub-run it led
- removes worktrees of settled tasks, as `clean` would
- for closed runs, reports what their last close left and runs `close` again on them
- drops undelivered messages for settled tasks
- closes runs whose coordinator is gone, or sub-runs left open after their coordinator reported, once every task has settled, every worktree is removed and all mail is read
- closes idle repository workspaces that a start opened (below)
- closes workspaces whose folder no longer exists and that run no agent, on this machine and on every machine a run used

A run with a live coordinator is never closed by `doctor`; that is the coordinator's `close`. Linked worktrees that horch did not create are left alone (see `hwt sweep`).

`herdr worktree create` opens a workspace for the source repository when none is open, and `herdr worktree remove` leaves it open. Both worktree backends use it, so each first start in a repository used to leave a workspace behind. horch compares herdr's workspaces before and after `start` and records the repository workspace that appeared, in `~/.local/state/horch/repo-workspaces/`. The record is shared by every run on the machine. `clean`, `close` and `doctor --fix` close a recorded workspace when no worktree of that repository is open, no agent runs in it and it has one pane, focused or not. horch never closes the workspace of the pane it runs in (doctor included); a later command from elsewhere closes it. A repository workspace that was already open before the start is never recorded.

### What a run cost

`horch retro` shows where a run's time and tokens went, so you can see what to improve in how the team works. It is off until you run `horch retro on`, once per machine; `horch retro off` turns it off again. While it is off, horch reads and records nothing for it: a command only checks that the switch file is absent.

```
r1208-164458-cje  Show horch teams in herdr's sidebar
1h 49m · 14 task(s) (3 cancelled, 11 completed) · 12 attempt(s)

  task            agent  model                 time  new-in  cached    out  asks
  fix             claude claude-opus-5-5        20m    152k    5.5M    58k  1
  sidebar         claude claude-opus-5-5        18m    204k    6.3M    47k  0
  review2         codex  gpt-6.2-sol             6m    114k    2.7M    14k  0
  ... 11 more (--all)
  workers                                    1h 46m    1.2M   33.3M   258k
  coordinator                                          102k   18.7M    92k

notable
  longest task: fix took 20m of 1h 46m worked
  the coordinator used 35% of the run's tokens
  the coordinator made 124 call(s): the first read 162k tokens, the last 354k (median 272k)

friction
  horch  0 question(s) · 1 escalation(s) · 0 failed · 3 cancelled
         14 coordinator wake-up(s) (3k bytes typed) · 16 message(s) to workers · 1 turn(s) ended without a report · 2 refused command(s)
         fixed text: 12 preamble(s), 27k bytes besides the specs · guide read 2 time(s), 10k bytes
  hwt    new ×12 (median 5.2s, max 41.0s) · rm ×12 (median 10.0s, max 12.1s) · kept: dirty ×1
  hacc   claude work ×7 (wk 31% -> 48%) · codex side ×5
  left at close: 2 remote_branch unmerged
  accounts: claude work ×7 · codex side ×5
```

Time comes from the run's state. Tokens come from the session file each agent keeps on this machine (`~/.claude/projects`, `~/.codex/sessions`): `new-in` is input not read from cache, `cached` is input read from cache. The coordinator's row counts only what its session used while the run was open. Its calls line counts its model calls in that time and the context each read (input, cache read and cache write): a coordinator costs its calls times their context. `notable` names the largest items in the table and judges nothing.

The second and third `horch` lines come from a record horch keeps only while retro is on: one line in `events.jsonl` in its state directory, private to your user, for each message it types to an agent (the run, the task and the size, never the text), each command it refused (the command and the first line of the refusal) and each guide or preamble it printed (the size). The `hwt` and `hacc` lines come from those tools' own records, read through `hwt retro --json` and `hacc retro --json`. Each tool has its own switch (`hwt retro on`, `hacc retro on`), and a tool that is missing or switched off has no line.

retro reads token counts and timestamps only, never the text of a conversation. It sends nothing anywhere and writes nothing but the switch file and that record. Its output holds the run's objective and task ids, which are your words: check them before you paste it somewhere public. A worker on another machine, or a Codex account that keeps its sessions outside `CODEX_HOME`, shows `?`.

## Configuration

| Variable | Default | Meaning |
|---|---|---|
| `HORCH_MAX_ACTIVE` | 4 | running, waiting or managing tasks per run |
| `HORCH_MAX_DEPTH` | 3 | how deep sub-runs may nest |
| `HORCH_PRUNE_DAYS` | 14 | days a closed run with nothing left keeps its state; `0` keeps it |
| `HORCH_WORKTREE_CMD` | auto | Use `builtin` to force the built-in backend, or set a custom command |
| `HORCH_TRUST_REPO` | off | Set to `1` to opt in to repository trust with herdr-worktree or the built-in backend |
| `HORCH_TRUSTED_ROOTS` | | colon-separated folders; repositories under them start with `--trust-repo` |
| `HORCH_TRUST_CHECK` | on | Set to `0` to skip the folder-trust check before `start` |
| `HORCH_HEARTBEAT` | on | Set to `0` to run without the per-run heartbeat |
| `HORCH_ACCOUNTS` | on | Set to `0` to leave each worker's account to its shell even with herdr-accounts |
| `HORCH_HACC_TIMEOUT_SECS` | `5` | How long one hacc command may take before horch goes on as if hacc were absent |
| `HORCH_HEARTBEAT_SECS` | 60 | How often the heartbeat looks |
| `HORCH_STALL_SECS` / `HORCH_QUEUED_SECS` / `HORCH_BLOCKED_SECS` | 600 / 300 / 600 | When an unchanged working screen, an undelivered message, or a dialog is reported |
| `HORCH_REMOTE_ENV` | | exports for commands run over ssh, e.g. `GH_CONFIG_DIR=~/.config/gh-work` |
| `HORCH_HOST` | short hostname | this machine's name as other machines reach it |
| `HORCH_STATE` | `~/.local/state/horch` | state directory |
| `HORCH_INSTALL_SKILL` | on | Set to `0` when running `scripts/install.sh` to skip the herdr-orchestration skill |

`HORCH_WORKTREE_CMD` replaces the built-in worktree handling, for repositories that need setup:

```
$HORCH_WORKTREE_CMD [--machine M] new <repo> <branch> --agent <kind> --name <agent> [--base REF]
    creates the worktree, starts the agent in it, prints "pane: <id>", "workspace: <id>", "path: <path>"
$HORCH_WORKTREE_CMD [--machine M] rm <agent> [--force]
```

If `new` fails after creating resources, it should print any available placement fields for this invocation before exiting. Horch reads the pane if one was reported and calls `rm <agent>` without `--force`. The backend must scope that removal to resources created by this invocation and preserve existing branches, existing checkouts, and any new commits. A failure before creating resources should omit the placement fields.

### With herdr-worktree

Install [herdr-worktree](https://github.com/puhpowee-ai/herdr-worktree) on each worker machine where you want `hwt` to manage worktrees. With `HORCH_WORKTREE_CMD` unset, horch checks `hwt contract` in the target machine's login shell and caches the result for that machine for the run. Horch uses `hwt` when the command succeeds and prints `horch-backend 1`, `2` or `3`. With contract 2, cleanup passes `rm --keep-branch`, so commits found nowhere else keep their branch. With contract 1, `hwt rm` refuses to remove such a worktree. With contract 3, a checkout whose workspace was closed is removed by its path, and `hwt new` takes the account with `--env` and the agent's model flags after a lone `--`. No hwt release printed contract 3 before it took both. With an older hwt or a custom backend, `start --model` and `--effort` are refused, and a run's model is left out with a note. hwt refuses to drop ignored files, such as a build output, without `--force`; the audit names those files and the `clean --force` that discards them, and hwt keeps the tip under `refs/hwt-backup/`. An absent or incompatible `hwt` selects the built-in backend. Set `HORCH_WORKTREE_CMD=builtin` to force the built-in backend.

`horch start --trust-repo` and `HORCH_TRUST_REPO=1` pass `--trust` to `hwt new`, which approves the current repository setup and archive scripts. If setup fails, `start` reports the exit code and the log tail that `hwt` prints. `horch clean` delegates removal and its safety checks to `hwt rm`.

### With herdr-accounts

Subscription limits do not roll over: quota left unused at a reset is lost. With [herdr-accounts](https://github.com/puhpowee-ai/herdr-accounts) on the worker's machine, `start` puts each worker on the account that has to use its weekly quota fastest to spend it all before the reset. That rate is the percent left on the weekly window divided by the hours until it resets. An account takes no new worker while its 5-hour, weekly, or other shared window is at 90% or more. A window for a single model counts the same way, but only for a worker known to start on that model, by `start --model` or the run's model for its kind; for any other worker it does not count, because the agent moves to another model when one model's limit is reached. A window is a model's when its label is more than a period such as `wk`, `5h`, `<n>h` or `<n>d`, and more than the account's agent kind with or without a period: a `claude` or `5h claude` window on a claude account limits every worker of that account, like a shared one. It limits a model when the words of its label past a leading period appear in order and next to each other among the words of the model's name, where a word is a run of letters and digits and case is ignored. A leading word that names the account's agent kind is left out on both sides when more words follow, so a label that leads with the agent kind, should a tool report one, such as `claude <family>`, limits `<family>`. For example, a `<family>` or `5h <family>` window limits `<family>` and `vendor-<family>-5`, not another family, and a `<family>-40` window does not limit `<family>`. When only the chosen model is out of room on every account, `start` says so and names the accounts with room for another model. Several workers may share an account. An account whose usage hacc could not read ranks last and is never picked on its own. `start --account NAME` picks the account. When no account has room, `start` refuses and says when each one is usable again; adding an account is the human's call. If `hacc env` fails for the account picked, `start` says why and tries the next one with room. A task started with `--join` gets an account the same way, through the shell of the tab horch opens for it.

horch checks `hacc contract` in the worker machine's login shell, caches the answer for the run like hwt's, and reads `hacc usage --json` and `hacc env <kind> <name>`. An absent hacc, one that does not print `horch-accounts 1`, or a failed read leaves the account to the worker's shell, as before. Each hacc command may take 5 seconds (`HORCH_HACC_TIMEOUT_SECS`); one that takes longer counts as no hacc for the rest of that command, and for ten minutes in the heartbeat, and `preflight` and `start` say so. If hacc stops answering after it ranked the accounts, `start` starts nothing, because the shell's own account may be one without room. The account's environment is set before the agent starts. With the built-in backend, horch writes it to a private file on the worker machine, and the pane's shell sources and deletes that file. If the shell never sources the file, horch records its path on the attempt and deletes it, if it is still a file of the name horch gives it in the temporary folder, when the attempt is cleaned, cancelled, or its start is rolled back. With hwt it goes to `hwt new --env`, which needs contract 3; the account's store path is then a command argument of `hwt new`, visible in the process list while that command runs (no token is passed). With an older hwt or a custom backend the worker runs on its shell's account, and `--account` is refused. horch also clears `CLAUDE_CODE_OAUTH_TOKEN`, as `hacc run` does, because Claude Code prefers that token to the chosen account's login. The run state records only the account's name and that file's path, and the pane shows only the path of that file, never the values in it.

`tree` heads its output with the account pool on this machine and on every machine an active worker runs on, one line per account in order of that rate, with its model limits, for example `claude work: 84% left, resets in 2d 10h, 1.45%/h; model limits <family> 40%`. `tree --json` carries the same pool as `accounts`, each model window under `model_windows`. `preflight` lists the account `start` would pick, or puts "no account has room" under "needs you". When a working worker's account reaches 95% on a shared window or a window of the worker's model, the heartbeat tells the coordinator once, with a `next:` line that names `hacc switch <kind> <name> --pane <pane>` for the best other account. horch never switches by itself, because switching restarts the worker.

## State

```
~/.local/state/horch/runs/<run>/
  run.json            objective, coordinator pane, parent, depth, grants, sidebar color slot, team name and the coordinator's workspace
  tasks/<id>.json     status, deps, failures, attempts
  tasks/<id>.spec.md  what the worker was asked
  mail/new  mail/cur  the coordinator's mailbox
  outbox/<id>/        pending preambles, replies, and cancellation notices
  tries/<id>          failed deliveries to an idle worker since the last success
  lead.json           what the coordinator was told and reminded of
  heartbeat.pid       the run's heartbeat process
  watch/<id>.json     what the heartbeat saw of a worker, and what it already reported
  delivered/<id>/     replies surfaced in the worker’s done command
  leftovers.json      what the last close left in this run
```

State lives on the coordinator's machine. A worker machine keeps only a note of which machine coordinates each run.

## Limits

- One coordinator per run; a run cannot be handed to another pane yet.
- Dependencies work within a run, not across runs.
- Workers talk only to their coordinator, not to each other.
- A manager can merge its workers' branches directly only when they share its machine and repository; otherwise they push.
- Automatic pane delivery supports Claude Code and Codex. Other agents may start with `--agent`, and their messages stay queued because horch cannot verify their input boxes.

## Develop

```sh
cargo build --release && test/guards.sh
```

The guard tests run the binary without herdr or agents: dependencies, limits, the breaker, depth, manager gating, stall detection, cancellation, the mailbox, held delivery, `next:` lines, grants, preflight, cleanup and the closing audit, the guide matching the CLI, and the skill install. Edit the guide in `guide/`, then refresh the committed skill with `target/release/horch guide --stub > skills/herdr-orchestration/SKILL.md`. `cargo test` checks the composer parser. End-to-end checks with real agents are described for coding agents in `.claude/skills/verify/`.

## License

MIT
