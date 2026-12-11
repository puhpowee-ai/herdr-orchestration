# Accounts

Subscription quota left unused at a reset is lost. With hacc (herdr-accounts) on a worker's machine, `horch start` puts each new worker on the account with the most weekly quota to spend before its reset, among those under 90% on every shared limit and on every limit of the worker's own model, and `--account NAME` picks one yourself. A limit on one model counts only for a worker started on that model, with `--model` or the run's model for its kind. Without hacc, a worker runs on whatever account its shell selects, and nothing here applies.

`horch tree` heads the run with the account pool in that order, with each account's model limits, and `horch preflight` names the account each agent kind would get. Use the pool to decide how many workers to run at once, and on which model. When no account has room, `start` refuses and says when each one is usable again; when only the chosen model is out of room, it names the accounts with room for another. Adding an account is the person's call.

While a worker works, the heartbeat tells you once when its account nears a limit, with the `hacc switch` command that would move it. Switching restarts the worker, so only you decide.
