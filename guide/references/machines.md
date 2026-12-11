# Workers on other machines

`horch start <id> --repo PATH --machine M` starts a worker on herdr machine M; PATH is the repository's path there. The run's state stays on your machine, and the worker's commands and status changes reach you over ssh, so a remote worker coordinates, asks and reports like any other.

Each machine needs horch installed, git that works without prompts, and ssh without prompts in both directions. Its herdr machine label, ssh alias and short hostname must agree, or set `HORCH_HOST`. Pass every machine to `horch preflight --machine M`, since folder trust and accounts are per machine.

A worker on another machine shares no files with you. Its branch reaches you only when it pushes, so grant pushing, and a spec must not point at files only your machine has: `horch start` notes a path in the spec that the worker's machine lacks.

When a machine does not answer, `horch close` lists what stays there as unreachable. Run it again once the machine is back.
