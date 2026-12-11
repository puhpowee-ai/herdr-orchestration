# The sidebar's checkout line

A worker's pane reports `checkout` (`➜ <folder> git:(<branch>)`) and `changes` (`✗ ↑<n>`) from the source `horch-checkout`, read with git on the checkout's machine.

## Sub-features

- reported at `start`, at each hook event of the worker's pane, and at each heartbeat tick while the worker is `working`
- `↑<n>` counts from the attempt's base (`--base`, also with hwt); origin's default branch when there is none
- a checkout on another machine is read and reported there: the lead runs `horch _checkout PANE PATH [BASE]` over ssh, and that machine's hook reads path and base from lines 2 and 3 of `~/.local/state/horch/remote/panes/<pane>`
- `changes` is cleared when the checkout is clean and level with its base

## How to get to it (user POV)

Add `["$checkout", { token = "$changes", fg = "#e291a8" }]` to the agents rows in herdr's config (README, "herdr's sidebar") and start any worker.

## Driving it with the live harness

Read a pane's tokens with `herdr pane get <pane>` (`--machine` does not reach `pane get`; use `ssh <host> 'zsh -lc "herdr pane get <pane>"'`). To make `↑<n>` tell bases apart, give the fixture a branch ahead of `main`:

```sh
cd "$REPO" && git checkout -q -b side && for i in 1 2; do echo $i > s$i && git add . && git commit -qm s$i; done && git push -q origin side && git checkout -q main
bin/horch add c1 "Create c.txt containing c and commit it with message c. Then end your turn. Do not run any horch command and do not report."
bin/horch start c1 --repo "$REPO" --agent claude --base origin/side
bin/horch add w1 "Run these in order, each in the foreground, nothing in the background: (1) echo c > c.txt && git add c.txt && git commit -m c  (2) python3 -c 'import time; time.sleep(150)'. Then end your turn. Do not run any horch command and do not report."
bin/horch start w1 --repo "$REPO" --agent claude --base origin/side
```

Proof:
- right after `start`: `checkout` is set and `changes` is absent
- `c1` once idle: `changes=↑1` (with the default branch as base it would read `↑3`)
- `w1`: `↑1` appears while `agent_status` stays `working` the whole time, which only the heartbeat can do (no hook event fires without a status change)
- on another machine (repeat with `--machine <host>`, both machines on this build): the same values; the pane file there has the checkout path on line 2 and `origin/side` on line 3

## Gotchas

- Claude Code refuses a foreground `sleep`, and the worker then waits in the background and goes idle; a hook event then explains the update, not the heartbeat. Use `python3 -c 'import time; time.sleep(N)'` and say "nothing in the background".
- A task that reports `done` is cleaned at once, pane included; the specs above end the turn without reporting so the pane stays to read. `cancel --all` before `clean --force`.
- `close` the run before deleting the fixture: with the repository gone it cannot judge the branch.
- Do not name the worktree of the build under test after a word the guards look for in output: `close cancelled` expects no "checkout" in `close`'s output, which prints horch's own path.
