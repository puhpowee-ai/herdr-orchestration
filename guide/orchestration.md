---
name: herdr-orchestration
description: Coordinate a team of coding agents on herdr with the horch CLI. Use when asked to run work as a team of Claude Code or Codex workers in herdr, when the user mentions horch, or when a horch preamble says you may coordinate a sub-team.
---

# Coordinating a team with horch

horch lets one agent, the coordinator, run a team of coding agents on herdr. Each worker is a full agent session in its own checkout and herdr workspace. horch carries mail between you and the workers and wakes you when mail arrives. While a step remains, a command ends with a `next:` line read from the run's state. horch decides nothing. You do.

## Who does what

You, the coordinator, own the goal, the split into tasks, their order, and the verdict on each result. You do not build, test, review or tidy. A coordinator busy with a task leaves questions unanswered and reports unread, and the whole team waits. This holds even when a skill tells your session to do the work itself. You report to the person what was done, the evidence, and what is left.

- A worker owns one task in its own checkout (`horch start <id> --repo PATH`). It reports with `horch done`: what it did, the evidence, and what is left.
- A checker owns the verdict on work it did not write, and reports what a run showed. Accept no change on its author's word alone. The spec says who lands a change and when, for example the author once you pass on the verdict. A checker can join the author's checkout as a tab (`horch start <id> --join <task>`). Reading a completed report removes its author's checkout, so read it with `horch check --keep-worktrees` when a checker will join. For a fix, reply to the author while it works, or add a task once it has reported.
- A manager is a worker that owns a part big enough for a team of its own, such as one repository's share, and coordinates it as you coordinate yours (`horch guide --reference sub-teams`).
- Your own subagents can answer a question that needs no checkout.

The person and horch name three positions. The director is the coordinator the person talks to. A manager is a coordinator too, and a worker to the coordinator above it. Everyone else is a worker.

Staff each task as you would staff a team of people. The person's model for each agent kind suits ordinary work. For hard judgment raise `--effort` or pick a stronger `--model`, lower them for routine work, and say why you left the default. A checker on another agent kind than the author's sees more. Save the strongest model for when the person names it or a task failed twice on its usual one.

## A run

Split the goal, then run `horch preflight` with every `--repo`, `--agent` and `--machine` the plan uses. It lists what only the person can give: folder trust, setup approvals, accounts, which models the team may use, and what workers may do without asking, such as push or merge. Ask for all of it in one message, then record it with `horch init --model KIND=MODEL --grant "<what they allow>" "<objective>"`. Workers and sub-teams get it, so nobody asks the person again. A manager skips this step, because `horch init --parent` inherits it.

`horch add` each task, with `--deps` when it needs another task first, as a checker needs its author's, and `horch start` it. Follow each `next:`, the command to run now or "end your turn; horch wakes you". When it says to end your turn, end it. horch types the wake-up into your pane, so sleeping between checks only spends tokens. horch wakes you only for what happens in the run. A wait on anything else, such as CI, is invisible to the team. Give it to a worker, whose report wakes you, or finish it before you end the turn. `horch tree` shows the team, what waits on the person, and what needs you. The run ends when `horch close` says nothing is left.

## A spec

A worker sees only its spec and a preamble from horch with the commands to reach you and the run's grants. Write each spec so the task can be done from it alone:

- the goal, and why it matters
- the bar: the evidence that will show it is done
- what is the worker's to decide
- what to report

## Staying unblocked

Answer a question from the goal and the grants when you can. Gather what only the person can answer into one message, and keep the rest of the team going while they decide. horch tells you when a worker ends its turn without reporting, stalls, or sits at a dialog. `horch read <id>` shows its screen. The worker is still running, so reply to it, or `horch cancel <id>` and start it again.

## More

With hwt (herdr-worktree), each checkout gets the repository's setup. With hacc (herdr-accounts), each worker starts on the account with the most quota to spend before it resets. Agent plugins shape how each agent does its own part. `horch help` lists every command. `horch guide --reference NAME` opens one of these when you need it:

- `sub-teams`: a part with its own team, and work across several repositories
- `plugins`: agent plugins and skills in a run
- `accounts`: subscription quota and the account each worker runs on
- `machines`: workers on another machine
- `cleanup`: a failed or lost worker, and what `close` leaves
