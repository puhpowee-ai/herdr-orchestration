# Recovery and cleanup

**A failed report** keeps the worker's pane and checkout so you can look: `horch read <id>` shows its screen. Start the task again with `horch start`, which continues on the kept branch, or discard it with `horch clean <id>`. A task that failed three times needs `horch start --force`.

**A worker that went quiet** is reported by horch: its turn ended without a report, its screen has not changed for a while, a message has not reached it, or it waits at a dialog. Read its screen, then reply, or `horch cancel <id>` to stop it. A cancelled task keeps its checkout and can be started again.

**A dialog only the person can answer**, such as folder trust for a new repository, shows first in `horch tree`. After they approve a trust dialog, `horch trust <id>` confirms it.

**When horch's state and herdr disagree**, for example after a pane was closed by hand or a coordinator is gone, `horch doctor` lists what does not match and `horch doctor --fix` repairs only what is safe. doctor never closes a run whose coordinator is still running; that is the coordinator's `horch close`.

## What cleaning keeps

`horch clean` removes the checkouts of settled tasks, or only of the tasks it names. A branch with commits found nowhere else is kept for you to merge or review, and uncommitted work keeps the whole checkout unless you pass `--force`.

`horch close` applies the same checks to the whole run tree, also deletes branches whose commits are merged, and ends with an audit of what stays: what, where, why, and the command that finishes it. Unknown is never reported as gone. Merged remote branches are deleted only with the grant `delete merged branches`; otherwise the audit names the command. Worktrees of the run's repositories that appeared during the run and that horch did not make, such as ones a worker's subagents created, are listed and left alone. `horch doctor` shows what closed runs left.

A task started with `--join` has only a tab in another task's checkout: cleaning it closes the tab, and the checkout stays with its owner, which is not removed while a joined task still works in it.
