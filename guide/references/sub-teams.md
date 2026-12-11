# Sub-teams and several repositories

A team's natural boundary is a repository. When the work spans several, the coordinator can start workers in each directly (`horch start <id> --repo PATH` per repository), or hand one repository's whole share to a manager who splits it there. Choose a manager when that share needs several workers and its own order of work; otherwise the extra layer only adds a hop for every question. Work that crosses repositories, such as an API change and the client that uses it, is linked with `--deps`, so the client starts once the API change has completed.

## Coordinating a sub-team

You become a manager when your task splits into parts that each need their own checkout. Small work stays with you.

From your worker pane, run `horch init --parent <run> --task <task> "<sub-goal>"` with the run and task from your preamble. Your task shows as `managing` in the parent run's `horch tree`, and your sub-run inherits the grants and models of the run above, so there is no preflight to ask for. From here you coordinate as the guide says: `horch add`, `horch start`, follow `next:`, within the limits `horch help` shows (`HORCH_MAX_ACTIVE` workers at once, `HORCH_MAX_DEPTH` levels deep). To start sub-workers on top of your own branch, pass `--base <your branch>`; on the same machine and repository their branches can be merged into yours directly.

Questions you cannot answer go up to your own coordinator with `horch ask`. When every sub-task has settled, integrate the work, run `horch clean`, and report up with `horch done`. horch refuses `done` while a sub-task is open, and reporting closes the sub-run.
