# Plugins and skills in a run

horch decides who does which job; a plugin shapes how each agent does its own. Every worker is a full session that loads whatever plugins its own runtime has, so you install and forward nothing. Names differ between plugin versions and between Claude Code (`superpowers:<name>`, `pstack:<name>`) and Codex (bare names), so each agent uses what its runtime lists and skips what it lacks.

## Where a skill and the run disagree

A skill that drives a whole plan in one session, such as superpowers' `subagent-driven-development` or `executing-plans`, or pstack's `poteto-mode` playbooks, speaks to the session that loads it. For you, the coordinator, your role wins: run its plan by handing each step that builds, tests, reviews or tidies to a worker, a checker or a sub-team. Both plugins rank the user's request above their own rules, and a request to coordinate a horch team is one.

Workers learn the rest from their preamble: "ask your human partner" means `horch ask`, and a finishing skill's menu (merge, push, PR, discard) is answered by `horch done`, because the checkout is horch's to remove, and a push or merge the grants do not give a worker is yours. If a worker stops at such a menu anyway, horch tells you its turn ended without a report, with the menu in the last output.

Work that needs its own checkout goes to a horch worker rather than to a skill's own worktree subagents: horch cleans only what it made. `horch close` lists worktrees that appeared in the run's repositories during the run, so you can see what such subagents left.

A coordinator with pstack can read its model sheet (`pstack-models.md`, written by its `setup-pstack`) for the person's choice of models, and record it with `horch init --model`.

A spec that points at a file, such as the `worker.md` line pstack's `poteto-mode` puts first in every kickoff, works only if the worker's machine has that file. `horch start` notes a path the worker's machine lacks.

## Who uses what

| | superpowers | pstack |
|---|---|---|
| coordinator | `brainstorming` next to `horch preflight`, so its questions reach the person in the same message; `writing-plans`, one `horch add` per plan task | the Multi-phase plan playbook (its graph is `--deps`, its files per change the spec's scope, its checks the bar); `architect` for an interface two tasks share; `interrogate` for a contested design |
| worker | `test-driven-development`, `systematic-debugging`, `verification-before-completion` for the evidence in `done` | `architect` before code that crosses a function boundary; the Feature and Bug fix playbooks; Opening a PR when the grants allow PRs |
| checker | `requesting-code-review`; the author weighs findings with `receiving-code-review` | `thermo-nuclear-review`, or `interrogate` for a risky change; `deslop`, `no-comments` and `unslop` for the tidy pass |

With both installed, give each step one owner: superpowers for the talk with the person, the plan, and test first; pstack for the shape before code, the verdict and the tidy pass. With neither, restate the goal, put open questions in the preflight message, give each spec its goal, scope and evidence, and have someone who did not write a change break it against its spec.
