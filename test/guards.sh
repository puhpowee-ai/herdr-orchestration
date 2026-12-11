#!/usr/bin/env bash
# Guard tests for horch. Runs in an isolated HORCH_STATE without herdr or agents.
set -u
HORCH=${HORCH:-"$(cd "$(dirname "$0")/.." && pwd)/target/release/horch"}
export HORCH_STATE=$(mktemp -d) HERDR_PANE_ID=test:p1 HERDR_BIN_PATH=/usr/bin/false HORCH_WORKTREE_CMD=builtin
# The folder-trust preflight reads the real agents' records; the trust section turns it on with a fake HOME.
export HORCH_TRUST_CHECK=0 HORCH_HEARTBEAT=0
# Account planning reads hacc; the accounts section turns it on with a fake hacc.
export HORCH_ACCOUNTS=0
unset HORCH_TRUSTED_ROOTS
fail=0
ok() { echo "PASS $1"; }
ng() { echo "FAIL $1"; fail=1; }
# Task files are pretty-printed JSON with top-level fields indented by two spaces.
status() { sed -n 's/^  "status": "\(.*\)",$/\1/p' "$1"; }
jset() { sed -i.bak "s/^  \"$2\": .*,\$/  \"$2\": $3,/" "$1" && rm "$1.bak"; }
setst() { jset "$1" status "\"$2\""; }

R=$("$HORCH" init "guard test"); D=$HORCH_STATE/runs/$R

# deps
"$HORCH" add a "x" >/dev/null; "$HORCH" add b --deps a "y" >/dev/null
[ "$(status $D/tasks/b.json)" = pending ] && ok "deps: dependent task waits" || ng "deps pending"
"$HORCH" done --run "$R" --task a --outcome succeeded "x" >/dev/null 2>&1
[ "$(status $D/tasks/b.json)" = ready ] && ok "deps: done promotes dependents" || ng "deps promote"

# active limit
for i in 1 2 3 4 5; do "$HORCH" add w$i "x" >/dev/null; done
for i in 1 2 3 4; do setst $D/tasks/w$i.json running; done
out=$("$HORCH" start w5 --repo /tmp 2>&1) && ng "limit" || { [[ $out == *"limit 4"* ]] && ok "limit: fifth start refused" || ng "limit: $out"; }

# breaker
jset "$D/tasks/b.json" failures 3; setst "$D/tasks/b.json" failed
out=$("$HORCH" start b --repo /tmp 2>&1) && ng "breaker" || { [[ $out == *"failed 3 times"* ]] && ok "breaker: third failure blocks start" || ng "breaker: $out"; }

# depth limit, and the parent is restored
out=$(HORCH_MAX_DEPTH=0 HERDR_PANE_ID=test:p2 "$HORCH" init --parent "$R" --task w1 "sub" 2>&1) && ng "depth" || \
  { [[ $out == *"depth 1 exceeds"* ]] && ok "depth: over the limit refused" || ng "depth: $out"; }
[ "$(status $D/tasks/w1.json)" = running ] && ok "depth: parent task restored" || ng "depth undo"

# manager
C=$(HERDR_PANE_ID=test:p2 "$HORCH" init --parent "$R" --task w1 "sub"); CD=$HORCH_STATE/runs/$C
[ "$(status $D/tasks/w1.json)" = managing ] && ok "manager: parent task managing" || ng "managing"
out=$(HERDR_PANE_ID=test:p2 "$HORCH" init --parent "$R" --task w1 "second sub" 2>&1) && ng "manager: second sub-run went through" ||
  { [[ $out == *"already leads sub-run $C"* ]] && [ "$(status $D/tasks/w1.json)" = managing ] && grep -q "\"child\": \".*:$C\"" $D/tasks/w1.json &&
    ok "manager: a second sub-run is refused and the first stays linked" || ng "manager second: $out $(grep child $D/tasks/w1.json)"; }
"$HORCH" add w6 "x" >/dev/null; setst $D/tasks/w6.json running
C6=$(HERDR_PANE_ID=test:p6 "$HORCH" init --parent "$R" --task w6 "sub"); HERDR_PANE_ID=test:p6 "$HORCH" cancel --run "$C6" --all >/dev/null 2>&1
C7=$(HERDR_PANE_ID=test:p6 "$HORCH" init --parent "$R" --task w6 "next sub" 2>/dev/null)
[ -n "$C7" ] && grep -q "\"child\": \".*:$C7\"" $D/tasks/w6.json && ok "manager: after its sub-run is closed, a task can lead a new one" || ng "manager after close: $C7"
# A refused init undoes only its own mark: not a cancel that came between.
c7=$(sed -n 's/^  "child": "\(.*\)",*$/\1/p' $D/tasks/w6.json); "$HORCH" cancel --run "$R" w6 >/dev/null 2>&1
"$HORCH" _managing --run "$R" --task w6 --undo "$c7" >/dev/null 2>&1
[ "$(status $D/tasks/w6.json)" = cancelled ] && ok "manager: an undo after the task was cancelled leaves it cancelled" || ng "manager undo: $(status $D/tasks/w6.json)"
HERDR_PANE_ID=test:p2 "$HORCH" add s1 "y" >/dev/null; setst $CD/tasks/s1.json running
out=$("$HORCH" done --run "$R" --task w1 --outcome succeeded "x" 2>&1) && ng "gate" || \
  { [[ $out == *"sub-tasks still open: s1"* ]] && ok "manager: done refused while sub-tasks open" || ng "gate: $out"; }

# A reader that went away (| head) does not stop a command midway or make it panic.
P=$(mktemp -d); PR=$(HORCH_STATE=$P "$HORCH" init "pipe" 2>/dev/null)
late() { HORCH_STATE=$P sh -c 'sleep 0.3; exec "$@" 2>>"$0/err"' "$P" "$HORCH" "$@" | true; echo "${PIPESTATUS[0]}" >> "$P/codes"; }
late add --run "$PR" p1 "x"; late add --run "$PR" p2 "x"; late cancel --run "$PR" --all
[ ! -s "$P/err" ] && [ "$(sort -u "$P/codes")" = 0 ] && [ "$(status "$P/runs/$PR/tasks/p2.json")" = cancelled ] &&
  grep -q '"closed": true' "$P/runs/$PR/run.json" && ok "pipe: with its reader gone, a command finishes quietly" || ng "pipe: $(cat "$P/err" "$P/codes")"

# Color slots in a state of their own: each open root run takes a free one; a sub-run takes its root's.
S=$(mktemp -d)
sh_() { HORCH_STATE=$S HERDR_PANE_ID=${SP:-s:lead} "$HORCH" "$@" 2>/dev/null; }
slot() { sed -n 's/^  "slot": \([0-9]*\),*$/\1/p' "$S/runs/$1/run.json"; }
team() { sed -n 's/^  "team": "\(.*\)",*$/\1/p' "$S/runs/$1/run.json"; }
roots=(); for i in 1 2 3 4 5 6; do roots+=("$(sh_ init "root $i")"); done
got=$(for r in "${roots[@]}"; do slot $r; done | sort | tr '\n' ' ')
[ "$got" = "1 2 3 4 5 6 " ] && ok "slots: six open root runs take six different slots" || ng "slots free: $got"
freed=$(slot "${roots[2]}"); sh_ cancel --run "${roots[2]}" --all >/dev/null; r7=$(sh_ init "root 7")
[ "$(slot $r7)" = "$freed" ] && ok "slots: a closed run's slot is free again" || ng "slots reuse: $(slot $r7) for $freed"
r8=$(sh_ init "root 8")
[[ "$(slot $r8)" == [1-6] ]] && ok "slots: with all six taken, a run still takes one" || ng "slots full: $(slot $r8)"
sh_ add --run "${roots[1]}" e2e "x" >/dev/null; setst "$S/runs/${roots[1]}/tasks/e2e.json" running
c1=$(SP=s:e2e sh_ init --parent "${roots[1]}" --task e2e "sub")
SP=s:e2e sh_ add --run "$c1" fixtures "x" >/dev/null; setst "$S/runs/$c1/tasks/fixtures.json" running
c2=$(SP=s:fx sh_ init --parent "$c1" --task fixtures "sub sub")
[ "$(slot $c1)" = "$(slot "${roots[1]}")" ] && [ "$(slot $c2)" = "$(slot "${roots[1]}")" ] && ok "slots: a sub-run and its sub-runs take the root run's slot" || ng "slots inherit: $(slot $c1) $(slot $c2)"
[ "$(team $c1)" = e2e ] && [ "$(team $c2)" = "e2e > fixtures" ] &&
  ok "slots: a sub-team's name chains the tasks that lead it" || ng "slots name: $(team $c1) / $(team $c2)"
r9=$(sh_ init "root 9")
[ "$(slot $r9)" != "$(slot $r8)" ] && [[ "$(slot $r9)" == [1-6] ]] && ok "slots: with all six taken, the next run takes one used least" || ng "slots least used: $(slot $r9) after $(slot $r8)"
# A run an older horch started has no slot; the next hook event gives it one.
r10=$(sh_ init "old"); had=$(slot $r10); python3 - "$S/runs/$r10/run.json" <<'PY'
import json, sys
p = sys.argv[1]; d = json.load(open(p)); del d["slot"]; json.dump(d, open(p, "w"), indent=2)
PY
HORCH_STATE=$S "$HORCH" _status "" s:nobody idle
[ -n "$had" ] && [ "$(slot $r10)" = "$had" ] && ok "slots: a hook event gives an older run a slot" || ng "slots adopt: $(slot $r10) for $had"
# A slot herdr already shows, such as one a lead on another machine took for workers here, is not free.
printf '#!/bin/sh\n[ "$1 $2" = "workspace list" ] && echo %s\n' \''{"result":{"workspaces":[{"workspace_id":"x","tokens":{"run":"elsewhere","team1":"other"}},{"workspace_id":"y","tokens":{"team3":"director"}}]}}'\' > "$S/herdr"
chmod +x "$S/herdr"; rm -rf "$S/runs"
r11=$(HERDR_BIN_PATH=$S/herdr sh_ init "next to another lead")
[[ "$(slot $r11)" == [2456] ]] && ok "slots: a slot herdr shows on the lead's machine is not free" || ng "slots visible: $(slot $r11)"
# An older sub-run whose parent run is on another machine cannot learn its root's slot: it takes
# none rather than a second color for its tree, and so do the sub-runs below it.
sh_ add --run "$r11" e2e "x" >/dev/null; setst "$S/runs/$r11/tasks/e2e.json" running
c3=$(SP=s:e2e sh_ init --parent "$r11" --task e2e "remote parent"); python3 - "$S/runs/$c3/run.json" <<'PY'
import json, sys
p = sys.argv[1]; d = json.load(open(p))
d.pop("slot"); d.pop("team"); d["parent"]["run"] = "r-on-another-machine"
json.dump(d, open(p, "w"), indent=2)
PY
HORCH_STATE=$S "$HORCH" _status "" s:nobody idle
SP=s:e2e sh_ add --run "$c3" fixtures "x" >/dev/null; setst "$S/runs/$c3/tasks/fixtures.json" running
c4=$(SP=s:fx sh_ init --parent "$c3" --task fixtures "below it")
[ -z "$(slot $c3)" ] && [ -z "$(slot $c4)" ] && [ -n "$c4" ] &&
  ok "slots: a sub-run whose root's slot is out of reach takes no color of its own" || ng "slots split tree: '$(slot $c3)' '$(slot $c4)'"
rm -rf "$S"

# stalled manager is reported once
setst $CD/tasks/s1.json completed
before=$(ls $D/mail/new | wc -l)
"$HORCH" _status "" test:p2 idle
after=$(ls $D/mail/new | wc -l)
[ $((after - before)) = 1 ] && grep -q "idle without reporting" $D/mail/new/*escalation* && ok "stall: lead told" || ng "stall ($before -> $after)"
"$HORCH" _status "" test:p2 idle
[ $(ls $D/mail/new | wc -l) -eq $after ] && ok "stall: only once" || ng "stall repeated"

# A queued reply is surfaced before reporting done, including for managers.
jset "$D/tasks/w1.json" attempts '[{"n":1,"agent":"w1-test","kind":"codex","machine":"","pane":"test:worker","repo":"unused","branch":"test","started":"-"}]'
out=$("$HORCH" reply --run "$R" w1 "first reply" && "$HORCH" reply --run "$R" w1 "second reply")
[[ $out == *"queued until it is idle"* ]] && ok "outbox: reply queues for unavailable worker" || ng "outbox: $out"
before=$(ls "$D/mail/new" | wc -l)
if "$HORCH" done --run "$R" --task w1 --outcome failed "premature report" >"$D/worker-output" 2>"$D/worker-error"; then
  ng "outbox: done accepted despite queued replies"
elif [[ $(cat "$D/worker-output") == *"first reply"*"second reply"* ]] &&
     grep -q 'run done again' "$D/worker-error" &&
     [ "$(status "$D/tasks/w1.json")" = managing ] &&
     grep -q '"closed": false' "$CD/run.json" &&
     [ "$(ls "$D/mail/new" | wc -l)" -eq "$before" ] &&
     [ -z "$(ls "$D/outbox/w1")" ] &&
     grep -q 'first reply' "$D/delivered/w1/"*.md &&
     grep -q 'second reply' "$D/delivered/w1/"*.md; then
  ok "outbox: done surfaces and archives replies without changing task state"
else
  ng "outbox: queued replies were not handled"
fi

# shrink
"$HORCH" done --run "$R" --task w1 --outcome succeeded "x" >/dev/null 2>&1 && ok "manager: done once sub-run settles" || ng "gate open"
grep -q '"closed": true' $CD/run.json && ok "shrink: sub-run closed" || ng "closed"

out=$("$HORCH" reply --run "$R" w1 "late reply" 2>&1) && ng "outbox: reply accepted after done" || \
  { [[ $out == *"is completed; reply refused"*"add a task: "*"add --run $R <id>"* ]] && [ -z "$(ls "$D/outbox/w1")" ] && ok "outbox: late reply refused, naming add for a fix" || ng "outbox: $out"; }

# mailbox
n=$(ls $D/mail/new | wc -l); "$HORCH" check --run "$R" >/dev/null
[ $(ls $D/mail/new | wc -l) -eq 0 ] && [ $(ls $D/mail/cur | wc -l) -ge $n ] && ok "check: moves mail to cur" || ng "check"

# Reporting reminder: stub Herdr input and status, while using real horch state.
mkdir "$HORCH_STATE/bin"
export NUDGE_LOG="$HORCH_STATE/prompts" NUDGE_STATUS=idle
export LEAD_STATUS=working
export PROMPT_SCREEN="$HORCH_STATE/screen"
printf '\033[48;5;8m \033[0m\n\033[48;5;8m› \033[2mAsk Codex to do anything\033[0m\n\033[48;5;8m \033[0m\n' > "$PROMPT_SCREEN"
cat > "$HORCH_STATE/bin/herdr" <<'SH'
#!/bin/sh
case "$1 $2 $3" in
  "pane read test:worker"|"agent read nudge-x") cat "$PROMPT_SCREEN" ;;
  "agent read test:lead") printf 'Transcript with no composer\n' ;;
  "agent get test:lead") printf '{"result":{"agent":{"agent_status":"%s","agent":"claude"}}}\n' "$LEAD_STATUS" ;;
  "agent prompt test:lead") printf '%s\n' "$4" >> "$NUDGE_LOG" ;;
  "agent get nudge-x") printf '{"result":{"agent":{"agent_status":"%s","agent":"codex"}}}\n' "$NUDGE_STATUS" ;;
  "agent prompt nudge-x") [ "${NUDGE_FAIL:-0}" = 0 ] || exit 1; printf '%s\n' "$4" >> "$NUDGE_LOG" ;;
  *) exit 1 ;;
esac
SH
chmod +x "$HORCH_STATE/bin/herdr"
old_herdr=${HERDR_BIN_PATH-}
export HERDR_BIN_PATH="$HORCH_STATE/bin/herdr"
RN=$(HERDR_PANE_ID=test:lead "$HORCH" init --nudge-worker "nudge guard")
DN=$HORCH_STATE/runs/$RN
cat > "$DN/tasks/nudge.json" <<'JSON'
{
  "id": "nudge",
  "status": "running",
  "deps": [],
  "failures": 0,
  "attempts": [{"n": 1, "agent": "nudge-x", "kind": "codex", "machine": "",
                "pane": "test:worker", "branch": "horch/nudge-x", "started": "-"}],
  "seen_working": false,
  "blocked_notified": false
}
JSON
"$HORCH" _status "" test:worker idle
"$HORCH" _status "" test:worker working
NUDGE_STATUS=working "$HORCH" _status "" test:worker idle
[ ! -e "$NUDGE_LOG" ] && [ -z "$(ls "$DN/mail/new")" ] && ok "nudge: startup and stale idle ignored" || ng "nudge: unsafe input"
"$HORCH" ask --run "$RN" --task nudge "need input" >/dev/null
"$HORCH" _status "" test:worker idle
[ ! -e "$NUDGE_LOG" ] && ok "nudge: waiting worker left alone" || ng "nudge: interrupted waiting worker"
setst "$DN/tasks/nudge.json" running
"$HORCH" _status "" test:worker working
"$HORCH" _status "" test:worker idle
"$HORCH" _status "" test:worker done
if [ -f "$NUDGE_LOG" ] && [ "$(grep -c "Your turn ended" "$NUDGE_LOG")" -eq 1 ] &&
   grep -q "done --run $RN --task nudge" "$NUDGE_LOG" &&
   [ -z "$(find "$DN/mail/new" -name '*escalation*' -print)" ]; then
  ok "nudge: first reportless turn prompts once without escalating"
else
  ng "nudge: first turn"
fi
"$HORCH" _status "" test:worker working
"$HORCH" _status "" test:worker idle
"$HORCH" _status "" test:worker done
if [ -f "$NUDGE_LOG" ] && [ "$(grep -c "Your turn ended" "$NUDGE_LOG")" -eq 1 ] &&
   [ "$(find "$DN/mail/new" -name '*escalation*' -print | wc -l)" -eq 1 ]; then
  ok "nudge: second reportless turn escalates once"
else
  ng "nudge: second turn"
fi
jset "$DN/tasks/nudge.json" nudged false
"$HORCH" _status "" test:worker working
NUDGE_FAIL=1 "$HORCH" _status "" test:worker idle
[ "$(find "$DN/mail/new" -name '*escalation*' -print | wc -l)" -eq 2 ] &&
  ok "nudge: failed prompt escalates" || ng "nudge: failed prompt lost"
jset "$DN/run.json" nudge_worker false
"$HORCH" _status "" test:worker working
"$HORCH" _status "" test:worker idle
[ "$(grep -c "Your turn ended" "$NUDGE_LOG")" -eq 1 ] && [ "$(find "$DN/mail/new" -name '*escalation*' -print | wc -l)" -eq 3 ] &&
  ok "nudge: default still escalates immediately" || ng "nudge: opt-in ignored"
# A draft identical to the placeholder is still a draft when it is not faint.
cp "$PROMPT_SCREEN" "$PROMPT_SCREEN.empty"
sed $'s/\x1b\[2m//' "$PROMPT_SCREEN.empty" > "$PROMPT_SCREEN.draft"
cp "$PROMPT_SCREEN.draft" "$PROMPT_SCREEN"
before=$(wc -l < "$NUDGE_LOG")
"$HORCH" reply --run "$RN" nudge "draft guard" >/dev/null
[ "$(wc -l < "$NUDGE_LOG")" -eq "$before" ] && [ -n "$(ls "$DN/outbox/nudge")" ] &&
  ok "reply: draft holds delivery" || ng "reply: draft was submitted"
cp "$PROMPT_SCREEN.empty" "$PROMPT_SCREEN"
"$HORCH" _status "" test:worker idle
[ "$(grep -c 'draft guard' "$NUDGE_LOG")" -eq 1 ] &&
  [ -z "$(ls "$DN/outbox/nudge")" ] && ok "reply: idle event delivers held reply" || ng "reply: held delivery lost"

# An unrecognized composer falls back to status for replies and lead wake-ups.
printf 'Transcript with no composer\n' > "$PROMPT_SCREEN"
"$HORCH" reply --run "$RN" nudge "unknown composer guard" >/dev/null
[ "$(grep -c 'unknown composer guard' "$NUDGE_LOG")" -eq 1 ] &&
  [ -z "$(ls "$DN/outbox/nudge")" ] && ok "reply: unknown composer delivers when idle" || ng "reply: unknown composer held"

before=$(grep -c 'unread message(s)' "$NUDGE_LOG")
"$HORCH" escalate --run "$RN" --task nudge "unknown composer wake guard" >/dev/null
LEAD_STATUS=blocked "$HORCH" escalate --run "$RN" --task nudge "blocked wake guard" >/dev/null
[ "$(grep -c 'unread message(s)' "$NUDGE_LOG")" -eq "$before" ] &&
  ok "wake: unknown composer holds while working or blocked" || ng "wake: unknown composer interrupted lead"
LEAD_STATUS=done "$HORCH" _status "" test:lead done
[ "$(grep -c 'unread message(s)' "$NUDGE_LOG")" -eq "$((before + 1))" ] &&
  ok "wake: unknown composer delivers when done" || ng "wake: unknown composer held"

# Holding a nudge keeps the reminder eligible without generating a stall report.
cp "$PROMPT_SCREEN.draft" "$PROMPT_SCREEN"
jset "$DN/run.json" nudge_worker true
"$HORCH" _status "" test:worker working
before=$(grep -c 'turn ended without reporting' "$NUDGE_LOG")
mail_before=$(find "$DN/mail/new" -name '*escalation*' -print | wc -l)
"$HORCH" _status "" test:worker idle
[ "$(grep -c 'turn ended without reporting' "$NUDGE_LOG")" -eq "$before" ] &&
  [ "$(find "$DN/mail/new" -name '*escalation*' -print | wc -l)" -eq "$mail_before" ] &&
  ok "nudge: draft holds reminder" || ng "nudge: held reminder sent or escalated"
cp "$PROMPT_SCREEN.empty" "$PROMPT_SCREEN"
"$HORCH" _status "" test:worker done
[ "$(grep -c 'turn ended without reporting' "$NUDGE_LOG")" -eq "$((before + 1))" ] &&
  ok "nudge: idle event delivers held reminder" || ng "nudge: held reminder lost"

# The worker's done command can surface a reply held by the composer gate.
cp "$PROMPT_SCREEN.draft" "$PROMPT_SCREEN"
"$HORCH" reply --run "$RN" nudge "held until done" >/dev/null
if "$HORCH" done --run "$RN" --task nudge --outcome succeeded "premature report" >"$DN/worker-output" 2>"$DN/worker-error"; then
  ng "reply: done accepted while a reply was held by a draft"
elif grep -q 'held until done' "$DN/worker-output" &&
     grep -q 'run done again' "$DN/worker-error" &&
     ! grep -q 'held until done' "$NUDGE_LOG" &&
     [ -z "$(ls "$DN/outbox/nudge")" ] &&
     grep -q 'held until done' "$DN/delivered/nudge/"*.md; then
  ok "reply: done hands off a reply held by a draft"
else
  ng "reply: done failed to hand off the held reply"
fi

# A cancel notice replaces the outbox and is delivered even after the run closes.
"$HORCH" reply --run "$RN" nudge "reply superseded by cancel" >/dev/null
"$HORCH" cancel --run "$RN" --all >/dev/null
[ "$(ls "$DN/outbox/nudge")" = cancel.md ] && ! grep -q 'Your coordinator cancelled' "$NUDGE_LOG" &&
  ok "cancel: draft holds notice" || ng "cancel: notice submitted into draft"
if "$HORCH" done --run "$RN" --task nudge --outcome succeeded "late report" >"$DN/worker-output" 2>"$DN/worker-error"; then
  ng "cancel: done accepted after cancellation"
elif [ ! -s "$DN/worker-output" ] &&
     grep -q 'cancelled by your coordinator' "$DN/worker-error" &&
     [ -f "$DN/outbox/nudge/cancel.md" ] &&
     [ ! -e "$DN/delivered/nudge/cancel.md" ]; then
  ok "cancel: done refused and notice stays queued for pane delivery"
else
  ng "cancel: done mishandled the cancellation notice"
fi
cp "$PROMPT_SCREEN.empty" "$PROMPT_SCREEN"
"$HORCH" _status "" test:worker idle
"$HORCH" _status "" test:worker done
[ "$(grep -c 'Your coordinator cancelled' "$NUDGE_LOG")" -eq 1 ] && [ ! -e "$DN/outbox/nudge/cancel.md" ] &&
  ok "cancel: idle event delivers held notice once" || ng "cancel: held notice lost or duplicated"

export HERDR_BIN_PATH="$old_herdr"

# cancel
R2=$(HERDR_PANE_ID=test:p3 "$HORCH" init "cancel test"); D2=$HORCH_STATE/runs/$R2
"$HORCH" add --run "$R2" c1 "x" >/dev/null; "$HORCH" add --run "$R2" c2 --deps c1 "y" >/dev/null
out=$("$HORCH" cancel --run "$R2" c1 2>&1)
[ "$(status $D2/tasks/c1.json)" = cancelled ] && [[ $out == *"c1: cancelled (was ready; no agent)"* ]] && ok "cancel: ready task cancelled" || ng "cancel ready: $out"
[ "$(status $D2/tasks/c2.json)" = pending ] && ok "cancel: dependents keep waiting" || ng "cancel deps"
[[ $("$HORCH" cancel --run "$R2" c1 2>&1) == *"already cancelled"* ]] && ok "cancel: settled task left alone" || ng "cancel twice"
out=$("$HORCH" start --run "$R2" c1 --repo /nonexistent 2>&1)
[[ $out != *"only ready tasks start"* ]] && [ "$(status $D2/tasks/c1.json)" = ready ] && ok "cancel: task can start again" || ng "restart: $out"
"$HORCH" add --run "$R2" c3 "z" >/dev/null; setst $D2/tasks/c3.json running
mkdir -p "$D2/outbox/c3"
printf 'cancelled reply\n' > "$D2/outbox/c3/1.md"
"$HORCH" cancel --run "$R2" c3 >/dev/null
[ ! -e "$D2/outbox/c3" ] && [ ! -e "$D2/delivered/c3" ] && ok "cancel: queued replies dropped" || ng "cancel outbox"
out=$("$HORCH" done --run "$R2" --task c3 --outcome succeeded "x" 2>&1) && ng "cancel worker" || \
  { [[ $out == *"cancelled by your coordinator"* ]] && ok "cancel: worker report refused" || ng "cancel worker: $out"; }
"$HORCH" add --run "$R2" c4 "m" >/dev/null; setst $D2/tasks/c4.json running
C2=$(HERDR_PANE_ID=test:p4 "$HORCH" init --parent "$R2" --task c4 "sub"); CD2=$HORCH_STATE/runs/$C2
HERDR_PANE_ID=test:p4 "$HORCH" add k1 "y" >/dev/null; setst $CD2/tasks/k1.json running
HERDR_PANE_ID=test:p4 "$HORCH" add k2 --deps k1 "y" >/dev/null
"$HORCH" cancel --run "$R2" c4 >/dev/null
[ "$(status $CD2/tasks/k1.json)" = cancelled ] && [ "$(status $CD2/tasks/k2.json)" = cancelled ] && grep -q '"closed": true' $CD2/run.json && \
  ok "cancel: sub-run cancelled and closed" || ng "cancel cascade"

# A worker blocked at startup can show its screen without recent history.
cat > "$HORCH_STATE/herdr-read" <<'SH'
#!/bin/sh
case "$*" in
  'agent read w1-test --source recent-unwrapped --lines 12') printf 'recent history\n' ;;
  'agent read w1-test --source recent-unwrapped --lines 13') printf '\n  \n' ;;
  'agent read w1-test --source recent-unwrapped --lines 60') echo agent_not_idle >&2; exit 1 ;;
  'pane read test:worker --source visible') printf 'Do you trust this folder?\n' ;;
  *) echo "unexpected herdr call: $*" >&2; exit 2 ;;
esac
SH
chmod +x "$HORCH_STATE/herdr-read"
out=$(HERDR_BIN_PATH="$HORCH_STATE/herdr-read" "$HORCH" read --run "$R" w1 12) &&
  [[ $out == "recent history"$'\n'"next: "* ]] && ok "read: recent history by default" || ng "read history: $out"
out=$(HERDR_BIN_PATH="$HORCH_STATE/herdr-read" "$HORCH" read --run "$R" w1 2>&1) &&
  [[ $out == *"visible screen only"*"Do you trust this folder?"* && $out != *"agent_not_idle"* ]] &&
  ok "read: visible screen when recent history fails" || ng "read fallback: $out"

out=$(HERDR_BIN_PATH="$HORCH_STATE/herdr-read" "$HORCH" read --run "$R" w1 13) &&
  [[ $out == *"visible screen only"*"Do you trust this folder?"* ]] &&
  ok "read: visible screen when recent history is blank" || ng "read blank history: $out"

# clean stops processes left in a removed worktree (external backend stub, so no herdr needed)
W=$(mktemp -d); mkdir -p "$W/wt/sub" "$W/other"
W=$(cd "$W" && pwd -P)
# Started outside this shell's job table, like an agent's background command.
spawn() { (cd "$1" && exec sh -c "$2") >/dev/null 2>&1 & echo $!; }
p_in=$(spawn "$W/wt/sub" 'exec sleep 300')
p_stubborn=$(spawn "$W/wt" 'trap "" TERM; exec sleep 301')
p_out=$(spawn "$W/other" 'exec sleep 302')
sleep 1
"$HORCH" add --run "$R2" s1 "x" >/dev/null
cat > "$D2/tasks/s1.json" <<JSON
{
  "id": "s1",
  "status": "completed",
  "deps": [],
  "failures": 0,
  "attempts": [{"n": 1, "agent": "s1-x", "kind": "codex", "machine": "", "pane": "t:p9", "path": "$W/wt",
                "repo": "/nonexistent", "branch": "horch/s1-x", "started": "-"}],
  "seen_working": false
}
JSON
printf '#!/bin/sh\necho "removed $2"\n' > "$W/wtcmd"; chmod +x "$W/wtcmd"
out=$(HORCH_WORKTREE_CMD="$W/wtcmd" "$HORCH" clean --run "$R2" 2>&1)
alive() { kill -0 "$1" 2>/dev/null; }
if [[ $out == *"stopped 2 leftover"* ]] && ! alive $p_in && ! alive $p_stubborn && alive $p_out; then
  ok "clean: stops processes left in the worktree, and only those"
else
  ng "clean sweep: $out in=$(alive $p_in && echo alive) stubborn=$(alive $p_stubborn && echo alive) out=$(alive $p_out || echo dead)"
fi
kill $p_out $p_in $p_stubborn 2>/dev/null; rm -rf "$W"

# Remote preamble, with SSH, the login shell's PATH, and herdr stubbed.
W=$(mktemp -d)
export PREAMBLE_FIXTURE="$W"
mkdir -p "$W/plugin root/bin" "$W/match" "$W/shadow"
printf '#!/bin/sh\nexit 0\n' > "$W/plugin root/bin/horch"
cp "$W/plugin root/bin/horch" "$W/shadow/horch"
ln -s "$W/plugin root/bin/horch" "$W/match/horch"
cat > "$W/ssh" <<'SH'
#!/bin/sh
case $6 in
  *'bash -s --'*) cat >/dev/null ;;
  *) SHELL="$PREAMBLE_FIXTURE/login" /bin/sh -c "$6" ;;
esac
SH
cat > "$W/login" <<'SH'
#!/bin/sh
[ "$1" = -lc ] || exit 1
PATH="$PREAMBLE_PATH" exec /bin/sh -c "$2"
SH
cat > "$W/herdr" <<'SH'
#!/bin/sh
if [ "$3 $4" = 'plugin list' ]; then
  printf '{"result":{"plugins":[{"plugin_id":"ppw.horch","plugin_root":"%s/plugin root"}]}}\n' "$PREAMBLE_FIXTURE"
fi
SH
printf '#!/bin/sh\necho "pane: test:remote"\n' > "$W/wtcmd"
chmod +x "$W/ssh" "$W/login" "$W/herdr" "$W/wtcmd" "$W/plugin root/bin/horch" "$W/shadow/horch"
R3=$(HERDR_PANE_ID=test:p5 "$HORCH" init "remote preamble test")
remote_preamble() {
  "$HORCH" add --run "$R3" "$1" "x" >/dev/null &&
    PATH="$W:$PATH" PREAMBLE_PATH="$2" HERDR_BIN_PATH="$W/herdr" HORCH_WORKTREE_CMD="$W/wtcmd" \
    "$HORCH" start --run "$R3" "$1" --repo /fixture --machine fixture >/dev/null &&
    grep -Fq "$3 ask --run $R3 --task $1" "$HORCH_STATE/runs/$R3/outbox/$1/0-preamble.md"
}
remote_preamble match "$W/match" '  horch' && ok "remote preamble: PATH symlink matches" || ng "remote preamble match"
remote_preamble shadow "$W/shadow:$W/match" "  '$W/plugin root/bin/horch'" && ok "remote preamble: first PATH entry shadows plugin" || ng "remote preamble shadow"
remote_preamble missing "$W/missing" "  '$W/plugin root/bin/horch'" && ok "remote preamble: missing on PATH falls back" || ng "remote preamble missing"
rm -rf "$W"

# Failed startup after an external backend creates a checkout and workspace.
W=$(mktemp -d)
export ROLLBACK_FIXTURE="$W"
cat > "$W/wtcmd" <<'SH'
#!/bin/sh
case "$1" in
  new)
    mkdir "$ROLLBACK_FIXTURE/checkout" || exit 1
    touch "$ROLLBACK_FIXTURE/workspace"
    printf 'path: %s/checkout\nworkspace: test:ws\npane: test:rollback\n' "$ROLLBACK_FIXTURE"
    echo 'timed out waiting for agent startup' >&2
    exit 1 ;;
  rm)
    [ "$#" -eq 2 ] || exit 2
    test -f "$ROLLBACK_FIXTURE/workspace" || exit 3
    rmdir "$ROLLBACK_FIXTURE/checkout" && rm "$ROLLBACK_FIXTURE/workspace" ;;
esac
SH
cat > "$W/herdr" <<'SH'
#!/bin/sh
[ "$1 $2 $3" = 'pane read test:rollback' ] &&
  test -f "$ROLLBACK_FIXTURE/workspace" &&
  printf 'oh-my-zsh: update? [Y/n]\nzsh: command not found: odex\n'
SH
chmod +x "$W/wtcmd" "$W/herdr"
"$HORCH" add --run "$R3" rollback "x" >/dev/null
for attempt in 1 2; do
  if out=$(HORCH_WORKTREE_CMD="$W/wtcmd" HERDR_BIN_PATH="$W/herdr" "$HORCH" start --run "$R3" rollback --repo "$W" 2>&1); then
    ng "external rollback attempt $attempt should fail"
  elif [[ $out == *"timed out waiting for agent startup"* && $out == *"command not found: odex"* &&
          $out == *"rolled back"* && ! -e "$W/checkout" && ! -e "$W/workspace" &&
          $(status "$HORCH_STATE/runs/$R3/tasks/rollback.json") == ready ]]; then
    ok "external rollback attempt $attempt restores ready state and reports pane output"
  else
    ng "external rollback attempt $attempt: $out"
  fi
done
rm -rf "$W"

# Built-in rollback uses Git's actual refs and worktree registration.
W=$(mktemp -d)
export ROLLBACK_FIXTURE="$W"
git init -q -b main "$W/repo"
git -C "$W/repo" -c user.name=Fixture -c user.email=fixture@example.com commit -qm fixture --allow-empty
git clone -q --bare "$W/repo" "$W/origin"
git -C "$W/repo" remote add origin "$W/origin"
git -C "$W/repo" fetch -q origin
git -C "$W/repo" branch existing
git -C "$W/repo" worktree add -qb occupied "$W/occupied"
cat > "$W/herdr" <<'SH'
#!/bin/sh
repo="$ROLLBACK_FIXTURE/repo"
case "$1 $2" in
  'worktree create')
    git -C "$repo" worktree add -q "$ROLLBACK_FIXTURE/checkout" "$6" || exit 1
    touch "$ROLLBACK_FIXTURE/workspace" "$ROLLBACK_FIXTURE/repo-ws"
    printf '{"result":{"root_pane":{"pane_id":"test:rollback"},"workspace":{"workspace_id":"test:ws"},"worktree":{"path":"%s/checkout"}}}\n' "$ROLLBACK_FIXTURE" ;;
  'agent start')
    if [ "${ADVANCE_BRANCH:-}" = 1 ]; then
      git -C "$ROLLBACK_FIXTURE/checkout" -c user.name=Fixture -c user.email=fixture@example.com commit -qm advanced --allow-empty
    fi
    echo 'timed out waiting for agent startup' >&2
    exit 1 ;;
  'pane read')
    [ "$5" = visible ] && test -f "$ROLLBACK_FIXTURE/workspace" &&
      echo 'zsh: command not found: odex' ;;
  'worktree remove')
    [ "$4" = test:ws ] && git -C "$repo" worktree remove "$ROLLBACK_FIXTURE/checkout" &&
      rm "$ROLLBACK_FIXTURE/workspace" ;;
  # herdr opened a workspace for the repository along with the worktree's, and keeps it open.
  'workspace list')
    printf '{"result":{"workspaces":['
    [ -e "$ROLLBACK_FIXTURE/repo-ws" ] && printf '{"workspace_id":"wRepo","label":"repo","agent_status":"unknown","pane_count":1,"worktree":{"checkout_path":"%s","repo_root":"%s","is_linked_worktree":false}}' "$repo" "$repo"
    [ -e "$ROLLBACK_FIXTURE/workspace" ] && printf ',{"workspace_id":"test:ws","label":"w","agent_status":"unknown","pane_count":1,"worktree":{"checkout_path":"%s/checkout","repo_root":"%s","is_linked_worktree":true}}' "$ROLLBACK_FIXTURE" "$repo"
    printf ']}}\n' ;;
  'workspace close') [ "$3" = wRepo ] && rm "$ROLLBACK_FIXTURE/repo-ws" ;;
esac
SH
chmod +x "$W/herdr"
for branch in fresh existing advanced occupied; do
  "$HORCH" add --run "$R3" "$branch" "x" >/dev/null
  advance=0
  [ "$branch" = advanced ] && advance=1
  if out=$(ADVANCE_BRANCH="$advance" HERDR_BIN_PATH="$W/herdr" \
      "$HORCH" start --run "$R3" "$branch" --branch "$branch" --repo "$W/repo" 2>&1); then
    ng "built-in rollback $branch should fail"
  elif [[ -e "$W/checkout" || -e "$W/workspace" ||
          $(status "$HORCH_STATE/runs/$R3/tasks/$branch.json") != ready ]]; then
    ng "built-in rollback $branch left a placement: $out"
  else
    case "$branch" in
      fresh)
        if [[ $out == *"command not found: odex"* && $out == *"rolled back branch fresh"* ]] &&
           ! git -C "$W/repo" show-ref --verify --quiet refs/heads/fresh; then
          ok "built-in rollback removes its new branch and reports visible pane output"
        else
          ng "built-in rollback fresh: $out"
        fi
        [[ $out == *"closed repository workspace wRepo (repo) that a start opened"* ]] && [ ! -e "$W/repo-ws" ] &&
          ok "built-in rollback closes the repository workspace its start opened" || ng "built-in rollback repo workspace: $out" ;;
      existing)
        if [[ $out == *"rolled back worktree"* ]] &&
           git -C "$W/repo" show-ref --verify --quiet refs/heads/existing; then
          ok "built-in rollback retains an existing branch"
        else
          ng "built-in rollback existing: $out"
        fi ;;
      advanced)
        if [[ $(git -C "$W/repo" log -1 --format=%s advanced) == advanced && $out == *"kept branch advanced"* ]]; then
          ok "built-in rollback retains a branch with new commits"
        else
          ng "built-in rollback advanced: $out"
        fi ;;
      occupied)
        if [[ $out == *"worktree create failed"* && $(git -C "$W/occupied" branch --show-current) == occupied ]]; then
          ok "built-in rollback leaves an existing checkout alone"
        else
          ng "built-in rollback occupied: $out"
        fi ;;
    esac
  fi
done
rm -rf "$W"

# The target login shell decides whether hwt implements the supported contract.
W=$(mktemp -d)
export HWT_FIXTURE="$W"
mkdir -p "$W/bin" "$W/remote"
cat > "$W/login" <<'SH'
#!/bin/sh
[ "$1" = -lc ] || exit 2
PATH="$HWT_FIXTURE/${HWT_LOCATION:-bin}:$PATH" exec /bin/sh -c "$2"
SH
cat > "$W/bin/ssh" <<'SH'
#!/bin/sh
case $6 in
  *'bash -s --'*) cat >/dev/null ;;
  *) HWT_LOCATION=remote SHELL="$HWT_FIXTURE/login" /bin/sh -c "$6" ;;
esac
SH
cat > "$W/bin/hwt" <<'SH'
#!/bin/sh
echo "${HWT_LOCATION:-local}:$*" >> "$HWT_FIXTURE/calls"
case "$1" in
  contract)
    case "${HWT_MODE:-}" in
      old) echo "usage: hwt new|rm"; exit 2 ;;
      wrong) echo "horch-backend 10" ;;
      v2) echo "horch-backend 2" ;;
      v3) echo "horch-backend 3" ;;
      nonzero) echo "horch-backend 1"; exit 1 ;;
      *) echo "horch-backend 1" ;;
    esac ;;
  new)
    if [ "${HWT_MODE:-}" = failure ]; then
      echo 'path: /fixture/worktree'
      echo 'setup command: missing dependency' >&2
      exit 17
    fi
    echo 'pane: test:hwt'
    if [ "${HWT_MODE:-}" = v3 ]; then echo "path: $HWT_FIXTURE/v3checkout"; fi ;;
  rm)
    # v3: the workspace was closed by hand, so only the checkout path finds it; a build output stays.
    case "${HWT_MODE:-}:$2" in
      v3:/*) echo '{"path":"'"$2"'","removed":false,"reasons":[{"code":"ignored","detail":"ignored files could be lost: [\"./bin/horch\"]"}],"stopped_processes":0}'; exit 3 ;;
      v3:*) echo '{"error":"no Herdr worktree matches"}'; echo "hwt: no Herdr worktree matches \"$2\"" >&2; exit 1 ;;
    esac
    case "$*" in
      *--keep-branch*) echo '{"path":"/fixture/worktree","removed":true,"reasons":[],"kept_branch":"horch/v2","stopped_processes":0}' ;;
      *) echo '{"path":"/fixture/worktree","removed":false,"reasons":[{"code":"archive","detail":"archive refused: worktree is dirty"}],"stopped_processes":0}'; exit 3 ;;
    esac ;;
esac
SH
cp "$W/bin/hwt" "$W/remote/hwt"
chmod +x "$W/login" "$W/bin/"* "$W/remote/hwt"
hwt_horch() (
  unset HORCH_WORKTREE_CMD HORCH_TRUST_REPO
  PATH="$W/bin:$PATH" SHELL="$W/login" "$@"
)
hwt_run() {
  HERDR_PANE_ID="test:hwt-$1" "$HORCH" init "hwt $1 guard"
}
H=$(hwt_run supported)
for task in auto trust envtrust failure remote; do
  "$HORCH" add --run "$H" "$task" "x" >/dev/null
done
out=$(hwt_horch "$HORCH" start --run "$H" auto --repo "$W/missing-repo" --base origin/main 2>&1)
if [[ $out == "started auto"* ]] &&
   grep -Eq '^local:new .*[/]missing-repo horch/auto-.* --agent codex --name auto-.* --base origin/main$' "$W/calls"; then
  ok "hwt: auto-detection uses the versioned contract"
else
  ng "hwt auto-detection: $out"
fi
if hwt_horch "$HORCH" start --run "$H" trust --repo "$W/missing-repo" --trust-repo >/dev/null &&
   hwt_horch env HORCH_TRUST_REPO=1 "$HORCH" start --run "$H" envtrust --repo "$W/missing-repo" >/dev/null &&
   grep -Eq '^local:new .* --name trust-.* --trust$' "$W/calls" &&
   grep -Eq '^local:new .* --name envtrust-.* --trust$' "$W/calls"; then
  ok "hwt: flag and environment pass through trust"
else
  ng "hwt trust"
fi
if out=$(hwt_horch env HWT_MODE=failure "$HORCH" start --run "$H" failure --repo "$W/missing-repo" 2>&1); then
  ng "hwt setup failure: start succeeded"
elif [[ $out == *"17"*"setup command: missing dependency"* ]] &&
     [ "$(status "$HORCH_STATE/runs/$H/tasks/failure.json")" = ready ] &&
     ! grep -q ':rm ' "$W/calls"; then
  ok "hwt: setup failure includes exit code and log, and is retryable"
else
  ng "hwt setup failure: $out"
fi
out=$(hwt_horch "$HORCH" start --run "$H" remote --repo "$W/missing-repo" --machine fixture 2>&1)
if [[ $out == "started remote"* ]] &&
   grep -qx 'remote:contract' "$W/calls" && grep -q '^remote:new ' "$W/calls"; then
  ok "hwt: probes and runs on the SSH target"
else
  ng "hwt remote: $out"
fi
for task in auto trust envtrust remote; do
  setst "$HORCH_STATE/runs/$H/tasks/$task.json" completed
done
out=$(hwt_horch "$HORCH" clean --run "$H" 2>&1)
if [[ $out == *"auto: "*"archive refused: worktree is dirty"* ]] &&
   grep -q '^remote:rm remote-' "$W/calls" &&
   ! grep -q '"cleaned"' "$HORCH_STATE/runs/$H/tasks/auto.json" &&
   [ "$(grep -c '^local:contract$' "$W/calls")" = 1 ] &&
   [ "$(grep -c '^remote:contract$' "$W/calls")" = 1 ]; then
  ok "hwt: clean preserves a refusal and reuses the per-machine run cache"
else
  ng "hwt clean and probe cache: $out"
fi

for mode in builtin old wrong nonzero; do
  H=$(hwt_run "$mode")
  "$HORCH" add --run "$H" fallback "x" >/dev/null
  : > "$W/calls"
  if [ "$mode" = builtin ]; then
    out=$(hwt_horch env HORCH_WORKTREE_CMD=builtin "$HORCH" start --run "$H" fallback --repo "$W" 2>&1)
    [ ! -s "$W/calls" ] || ng "hwt builtin override probed hwt"
  else
    out=$(hwt_horch env HWT_MODE="$mode" "$HORCH" start --run "$H" fallback --repo "$W" 2>&1)
    [ "$(cat "$W/calls")" = 'local:contract' ] || ng "hwt $mode was not rejected"
  fi
  [[ $out == *"preparing $W"* ]] && ok "hwt: $mode uses built-in backend" || ng "hwt $mode fallback: $out"
done
H=$(hwt_run v2)
"$HORCH" add --run "$H" v2 "x" >/dev/null
: > "$W/calls"
hwt_horch env HWT_MODE=v2 "$HORCH" start --run "$H" v2 --repo "$W/missing-repo" >/dev/null 2>&1
setst "$HORCH_STATE/runs/$H/tasks/v2.json" completed
out=$(hwt_horch env HWT_MODE=v2 "$HORCH" clean --run "$H" 2>&1)
if grep -Eq '^local:rm v2-[^ ]+ --keep-branch --json$' "$W/calls" && [[ $out == *"kept branch horch/v2"* ]] &&
   grep -q '"branch_kept": true' "$HORCH_STATE/runs/$H/tasks/v2.json"; then
  ok "hwt: contract 2 removes with --keep-branch and records the kept branch"
else
  ng "hwt contract 2: $out / $(cat "$W/calls")"
fi
H=$(hwt_run v3); git init -q "$W/v3repo"; git -C "$W/v3repo" -c user.name=t -c user.email=t@t commit -q --allow-empty -m base
"$HORCH" add --run "$H" v3 "x" >/dev/null
: > "$W/calls"
hwt_horch env HWT_MODE=v3 "$HORCH" start --run "$H" v3 --repo "$W/v3repo" >/dev/null 2>&1
v3branch=$(sed -n 's/^ *"branch": "\(.*\)",$/\1/p' "$HORCH_STATE/runs/$H/tasks/v3.json")
git -C "$W/v3repo" worktree add -q -b "$v3branch" "$W/v3checkout"
setst "$HORCH_STATE/runs/$H/tasks/v3.json" failed
out=$(hwt_horch env HWT_MODE=v3 "$HORCH" close --run "$H" --json 2>&1)
if grep -Eq '^local:rm v3-[^ ]+ --keep-branch --json$' "$W/calls" && grep -qx "local:rm $W/v3checkout --keep-branch --json" "$W/calls" &&
   printf '%s' "$out" | python3 -c 'import json,sys; v=json.load(sys.stdin); sys.exit(0 if [(l["why"],"--force" in l["fix"] and "refs/hwt-backup" in l["fix"]) for l in v["left"] if l["what"]=="checkout"]==[("ignored_files",True)] else 1)'; then
  ok "hwt: contract 3 finds a checkout by path once its workspace is gone; ignored files are named with --force"
else
  ng "hwt contract 3: $out / $(cat "$W/calls")"
fi
# The path now holds a checkout on another branch: hwt is not asked to remove it.
git -C "$W/v3checkout" checkout -q -b users-own; : > "$W/calls"
out=$(hwt_horch env HWT_MODE=v3 "$HORCH" close --run "$H" --json 2>&1)
! grep -q "rm $W/v3checkout" "$W/calls" && [ -d "$W/v3checkout" ] &&
  printf '%s' "$out" | python3 -c 'import json,sys; v=json.load(sys.stdin); sys.exit(0 if [l["why"] for l in v["left"] if l["what"]=="checkout"]==["replaced"] else 1)' &&
  ok "hwt: a checkout on another branch at the recorded path is not removed by path" || ng "hwt replaced: $out / $(cat "$W/calls")"
rm -rf "$W"
unset HWT_FIXTURE

# clean's loss check: a squash-merged branch whose remote branch is gone is not lost work.
LOSS="$(cd "$(dirname "$0")/.." && pwd)/src/loss.sh"
L=$(mktemp -d)
G() { git -c user.name=t -c user.email=t@t -c init.defaultBranch=main "$@"; }
G init -q --bare "$L/origin.git"
G clone -q "$L/origin.git" "$L/repo" 2>/dev/null
echo base >"$L/repo/f"; G -C "$L/repo" add f; G -C "$L/repo" commit -qm base; G -C "$L/repo" push -q origin main
G -C "$L/repo" remote set-head origin --auto >/dev/null
G -C "$L/repo" worktree add -q -b work "$L/wt" origin/main 2>/dev/null
echo one >>"$L/wt/f"; G -C "$L/wt" commit -qam one; echo two >>"$L/wt/f"; G -C "$L/wt" commit -qam two
loss() { cat "$(dirname "$LOSS")/merged.sh" "$(dirname "$LOSS")/checkout.sh" "$LOSS" | bash -s -- "$L/wt" work "$L/repo"; }
[ "$(loss)" = unpushed ] && ok "loss: unmerged commits are kept" || ng "loss unmerged: $(loss)"
echo junk >"$L/wt/g"
[ "$(loss)" = dirty ] && ok "loss: untracked file is dirty" || ng "loss dirty: $(loss)"
rm "$L/wt/g"
# Squash the branch into main on the remote, as a merged PR with its branch deleted would.
G clone -q "$L/origin.git" "$L/other" 2>/dev/null
G -C "$L/other" fetch -q "$L/repo" work && G -C "$L/other" merge -q --squash FETCH_HEAD >/dev/null && G -C "$L/other" commit -qm "squash (#1)"
echo later >"$L/other/h"; G -C "$L/other" add h; G -C "$L/other" commit -qm later; G -C "$L/other" push -q origin main
[ "$(loss)" = ok ] && ok "loss: squash-merged branch is removable" || ng "loss squash: $(loss)"
# A later commit changes the same lines: the squash commit still holds the change.
printf 'base\nchanged later\n' >"$L/other/f"; G -C "$L/other" commit -qam later2; G -C "$L/other" push -q origin main
[ "$(loss)" = ok ] && ok "loss: squash-merged then superseded is removable" || ng "loss superseded: $(loss)"
# Main reverting it keeps the change in history, like a reverted merge.
printf 'base\n' >"$L/other/f"; G -C "$L/other" commit -qam revert; G -C "$L/other" push -q origin main
[ "$(loss)" = ok ] && ok "loss: change reverted in main stays in history" || ng "loss revert: $(loss)"
# Work that never reached main is kept.
echo three >>"$L/wt/f"; G -C "$L/wt" commit -qam three
[ "$(loss)" = unpushed ] && ok "loss: new commits after the merge are kept" || ng "loss new commit: $(loss)"
# A pushed branch whose remote branch is gone, with origin not answering: the stale tracking ref is no proof.
G -C "$L/wt" push -q origin work; G -C "$L/other" push -q origin :work; G -C "$L/repo" remote set-url origin "$L/gone.git"
[ "$(loss)" = unpushed ] && ok "loss: a stale remote-tracking ref after a failed fetch is not proof" || ng "loss stale ref: $(loss)"
G -C "$L/repo" remote set-url origin "$L/origin.git"
# A detached HEAD is the branch's only at a commit the branch made; elsewhere it may be someone's own checkout.
G -C "$L/wt" checkout -q --detach; echo four >>"$L/wt/f"; G -C "$L/wt" commit -qam four
[[ $(loss) == "other a detached checkout at "* ]] && ok "loss: a detached HEAD with commits the branch lacks is left alone" || ng "loss detached: $(loss)"
G -C "$L/wt" checkout -q --detach work
[ "$(loss)" = unpushed ] && ok "loss: a detached HEAD at the branch's tip is the branch's" || ng "loss detached on branch: $(loss)"
G -C "$L/wt" checkout -q --detach origin/main
[[ $(loss) == "other a detached checkout at "* ]] && ok "loss: a detached HEAD at origin's default branch is not the attempt's" || ng "loss detached at main: $(loss)"
# Something else at the path: another branch, a plain folder.
G -C "$L/wt" checkout -q -b users-own
[ "$(loss)" = "other a checkout on branch users-own" ] && ok "loss: a checkout on another branch is not the attempt's" || ng "loss other branch: $(loss)"
G -C "$L/repo" worktree remove --force "$L/wt"; mkdir "$L/wt"
[ "$(loss)" = "other a folder that is not a git checkout" ] && ok "loss: a plain folder is not the attempt's" || ng "loss folder: $(loss)"
rm -rf "$L"

# Survey: tree, doctor and close over a stub herdr that lists the live agents.
S=$(mktemp -d)
cat > "$S/herdr" <<'SH'
#!/bin/sh
# init records the session herdr reports now; t:reused has started another one since.
case "$1 $2 $3" in
  "agent get t:lead") echo '{"result":{"agent":{"agent_session":{"value":"s-lead"}}}}'; exit ;;
  "agent get t:reused") echo '{"result":{"agent":{"agent_session":{"value":"s-old"}}}}'; exit ;;
  "agent get fresh-x") echo '{"result":{"agent":{"agent_session":{"value":"s-fresh"}}}}'; exit ;;
  "agent get live-x") echo '{"result":{"agent":{"agent_session":{"value":"s-live"}}}}'; exit ;;
  "workspace close "*) echo "$3" >> "$(dirname "$0")/closed"; exit ;;
  "workspace list "*) cat <<'J'; exit ;;
{"result":{"workspaces":[
 {"workspace_id":"wIdle","label":"repo1","agent_status":"unknown","pane_count":1,"worktree":{"checkout_path":"/","repo_root":"/r1","is_linked_worktree":false}},
 {"workspace_id":"wBusy","label":"repo2","agent_status":"unknown","pane_count":1,"worktree":{"checkout_path":"/","repo_root":"/r2","is_linked_worktree":false}},
 {"workspace_id":"wWt","label":"repo2:feature","agent_status":"working","pane_count":1,"worktree":{"checkout_path":"/","repo_root":"/r2","is_linked_worktree":true}},
 {"workspace_id":"wDead","label":"gone","agent_status":"unknown","pane_count":1,"worktree":{"checkout_path":"/nonexistent/horch-guard","repo_root":"/nonexistent/horch-guard","is_linked_worktree":false}},
 {"workspace_id":"wDeadAgent","label":"gone2","agent_status":"idle","pane_count":1,"worktree":{"checkout_path":"/nonexistent/horch-guard2","repo_root":"/nonexistent/horch-guard2","is_linked_worktree":false}}]}}
J
esac
[ "$1 $2" = "agent list" ] || exit 1
cat <<'J'
{"result":{"agents":[
 {"pane_id":"t:lead","agent":"claude","agent_status":"idle","agent_session":{"value":"s-lead"},"tokens":{"hacc_account":"work","hacc_usage":"wk 13%"}},
 {"pane_id":"t:reused","agent":"claude","agent_status":"idle","agent_session":{"value":"s-new"}},
 {"pane_id":"t:sub","agent":"claude","agent_status":"working"},
 {"pane_id":"t:live","agent":"codex","agent_status":"working","name":"live-x"},
 {"pane_id":"t:stuck","agent":"claude","agent_status":"blocked","name":"stuck-x"}]}}
J
SH
printf '#!/bin/sh\necho "removed $2"\n' > "$S/wtcmd"
chmod +x "$S/herdr" "$S/wtcmd"
sv() { HORCH_STATE=$S HERDR_BIN_PATH=$S/herdr HORCH_WORKTREE_CMD=$S/wtcmd HERDR_PANE_ID=${PANE:-t:lead} "$HORCH" "$@"; }
att() { printf '[{"n":1,"agent":"%s","kind":"codex","machine":"","pane":"%s","repo":"r","branch":"b","started":"2026-01-01T00:00:00"%s}]' "$1" "$2" "${3:-}"; }
js() { python3 -c "import json,sys; v=json.load(sys.stdin); sys.exit(0 if ($1) else 1)"; }
SR=$(sv init "survey"); SD=$S/runs/$SR
for t in live dead stuck fin; do sv add $t "x" >/dev/null; done
for t in live dead stuck; do setst $SD/tasks/$t.json running; jset $SD/tasks/$t.json attempts "$(att $t-x t:$t)"; done
setst $SD/tasks/fin.json completed; jset $SD/tasks/fin.json attempts "$(att fin-x t:fin)"
OR=$(PANE=t:gone sv init "orphan")
# A run whose lead pane now runs another session has no lead either.
RR=$(PANE=t:reused sv init "reused pane")
grep -q '"lead_session": "s-old"' $S/runs/$RR/run.json && ok "init: records the lead's herdr session" || ng "init session: $(cat $S/runs/$RR/run.json)"

tj=$(sv tree --run "$SR" --json)
t() { printf '%s' "$tj" | js "$1"; }
t 'v["lead_account"]=="work" and v["lead_usage"]=="wk 13%"' && ok "tree json: lead account and usage from herdr" || ng "tree json lead: $tj"
t 'v["lead_kind"]=="claude" and v["lead"]=="idle"' && ok "tree json: lead kept while its session is unchanged" || ng "tree json lead session: $tj"
out=$(sv tree --run "$RR" --json)
printf '%s' "$out" | js 'v["lead"]=="not running"' && ok "tree json: a reused pane's new session is not the lead" || ng "tree json reused: $out"
t '{x["id"]:x["live"] for x in v["tasks"]}=={"dead":"not running","fin":"not running","live":"working","stuck":"blocked"}' &&
  ok "tree json: live status of every worker" || ng "tree json live: $tj"
t 'sorted((n["task"],n["what"].split(";")[0]) for n in v["attention"])==sorted([("dead","agent not running"),("fin","worktree not cleaned"),("stuck","stuck on a dialog")])' &&
  ok "tree json: attention lists what needs the lead" || ng "tree json attention: $tj"
out=$(sv tree --run "$SR")
[[ $out == *"waiting on a person (1)"*"stuck on a dialog"*"needs attention (2)"* && $out == *"└─ "* ]] && ok "tree: human view, what waits on a person first" || ng "tree human: $out"
t '[n["task"] for n in v["attention"] if n.get("human")]==["stuck"]' && ok "tree json: a dialog is marked as waiting on a person" || ng "tree json human: $tj"
out=$(sv tree --all)
[[ $out == *"$SR"* && $out == *"$OR"* && $out == *"coordinator not running"* ]] && ok "tree --all: every open run, orphan flagged" || ng "tree --all: $out"

out=$(sv close --run "$SR" 2>&1) && ng "close: open tasks accepted" ||
  { [[ $out == *"still open: dead, live, stuck"* ]] && ok "close: refused while tasks are open" || ng "close open: $out"; }
C=$(PANE=t:sub sv init --parent "$SR" --task live "sub")
out=$(sv close --run "$C" 2>&1) && ng "close: sub-run closed directly" ||
  { [[ $out == *"reports done"* ]] && ok "close: a sub-run closes through its lead's done" || ng "close sub: $out"; }

out=$(sv doctor 2>&1) && ng "doctor: findings exit 0" || {
  [[ $out == *"$SR/dead: agent not running"* && $out == *"$SR/fin: worktree not cleaned"* && $out == *"$OR: coordinator not running"* ]] &&
  [ "$(status $SD/tasks/dead.json)" = running ] && ok "doctor: reports without changing state" || ng "doctor: $out"; }
[[ $(printf '%s\n' "$out" | tail -n 1) == "next: "*"doctor --fix" ]] && ok "doctor: ends with a next: line while a finding is left" || ng "doctor next: $out"
out=$(sv doctor --fix 2>&1)
if [ "$(status $SD/tasks/dead.json)" = cancelled ] && grep -q '"outcome": "lost"' $SD/tasks/dead.json &&
   grep -q '"cleaned"' $SD/tasks/fin.json && [ "$(status $SD/tasks/live.json)" = managing ] &&
   grep -q '"closed": true' $S/runs/$OR/run.json && grep -q '"closed": true' $S/runs/$RR/run.json &&
   grep -q '"closed": false' $SD/run.json; then
  ok "doctor --fix: lost worker cancelled, worktree cleaned, orphans closed, live run kept"
else
  ng "doctor --fix: $out"
fi

for t in live stuck; do setst $SD/tasks/$t.json completed; done
PANE=t:sub sv done --run "$SR" --task live --outcome succeeded "x" >/dev/null 2>&1
out=$(sv check --run "$SR")
[[ $out == *"live: cleaned: sub-run "*" cleaned; removed live-x"* ]] && grep -q '"cleaned"' $SD/tasks/live.json && ! grep -q '"cleaned"' $SD/tasks/stuck.json &&
  ok "check: reading a completed report cleans up that worker only" || ng "check accept: $out"
echo '{"type":"done","task":"stuck","from":"w","at":"-","body":"b"}' > $SD/mail/new/1-stuck-done.json
out=$(sv close --run "$SR" 2>&1) && ng "close: unread mail accepted" ||
  { [[ $out == *"1 unread"* ]] && ok "close: refused while mail is unread" || ng "close unread: $out"; }
out=$(sv check --run "$SR" --keep-worktrees)
[[ $out == *"stuck: worktree kept (--keep-worktrees)"* ]] && ! grep -q '"cleaned"' $SD/tasks/stuck.json &&
  ok "check --keep-worktrees: leaves the worker for close" || ng "check keep: $out"
out=$(sv close --run "$SR" 2>&1) && grep -q '"closed": true' $SD/run.json && [[ $out == *"removed"* ]] &&
  ok "close: cleans worktrees and closes the run" || ng "close: $out"
out=$(sv tree --all)
[[ $out != *"$SR"* ]] && ok "tree --all: closed runs drop out" || ng "tree --all closed: $out"
out=$(sv tree --all --json)
printf '%s' "$out" | js 'isinstance(v, list)' && ok "tree --all --json: always an array" || ng "tree --all --json: $out"

# The hook learns a worker's session at its first event, but only shortly after start.
WR=$(sv init "sessions"); WD=$S/runs/$WR
sv add fresh "x" >/dev/null; sv add old "x" >/dev/null
setst $WD/tasks/fresh.json running; jset $WD/tasks/fresh.json attempts "[{\"n\":1,\"agent\":\"fresh-x\",\"kind\":\"codex\",\"machine\":\"\",\"pane\":\"t:fresh\",\"repo\":\"r\",\"branch\":\"b\",\"started\":\"$(date +%Y-%m-%dT%H:%M:%S)\"}]"
setst $WD/tasks/old.json running; jset $WD/tasks/old.json attempts "$(att live-x t:old)"
sv _status "" t:fresh working; sv _status "" t:old working
grep -q '"session": "s-fresh"' $WD/tasks/fresh.json && ok "hook: records a fresh worker's session" || ng "hook session: $(cat $WD/tasks/fresh.json)"
! grep -q '"session"' $WD/tasks/old.json && ok "hook: an old attempt's pane is not adopted" || ng "hook old session: $(cat $WD/tasks/old.json)"

# Repository workspaces a start opened are closed once idle; dead workspaces are doctor's.
rm -f $S/closed; mkdir -p $S/repo-workspaces
printf '\nwIdle\n' > $S/repo-workspaces/local@wIdle; printf '\nwBusy\n' > $S/repo-workspaces/local@wBusy
printf '\nwGone\n' > $S/repo-workspaces/local@wGone
PANE=wIdle:p1 sv clean --run "$WR" >/dev/null
[ ! -e $S/closed ] && [ -e $S/repo-workspaces/local@wIdle ] && ok "clean: keeps the workspace of the pane running horch" || ng "clean caller: $(cat $S/closed 2>/dev/null)"
out=$(sv clean --run "$WR")
[ "$(cat $S/closed 2>/dev/null)" = wIdle ] && [[ $out == *"closed repository workspace wIdle (repo1)"* ]] &&
  [ ! -e $S/repo-workspaces/local@wIdle ] && [ -e $S/repo-workspaces/local@wBusy ] && [ ! -e $S/repo-workspaces/local@wGone ] &&
  ok "clean: closes an idle repository workspace a start opened, keeps one with worktrees" || ng "clean workspaces: $out / $(cat $S/closed 2>/dev/null)"
rm -f $S/closed
out=$(sv doctor 2>&1)
[[ $out == *"workspace wDead (gone)"*"its folder is gone"* && $out != *wDeadAgent* ]] && [ ! -e $S/closed ] &&
  ok "doctor: reports a dead workspace without an agent" || ng "doctor dead: $out"
PANE=wDead:p1 sv doctor --fix >/dev/null 2>&1
[ ! -e $S/closed ] && ok "doctor --fix: keeps the dead workspace of the pane running horch" || ng "doctor caller: $(cat $S/closed 2>/dev/null)"
sv doctor --fix >/dev/null 2>&1
[ "$(cat $S/closed 2>/dev/null)" = wDead ] && ok "doctor --fix: closes only the dead workspace" || ng "doctor --fix dead: $(cat $S/closed 2>/dev/null)"

# A checkout that is already gone counts as cleaned, without asking the backend.
sv add vanished "x" >/dev/null; setst $WD/tasks/vanished.json completed
python3 - "$WD/tasks/vanished.json" <<'PY'
import json, sys
p = sys.argv[1]; t = json.load(open(p))
t["attempts"] = [{"n": 1, "agent": "vanished-x", "kind": "codex", "machine": "", "pane": "t:v", "repo": "r",
                  "branch": "b", "started": "2026-01-01T00:00:00", "path": "/nonexistent/horch-guard/vanished"}]
json.dump(t, open(p, "w"), indent=2)
PY
printf '#!/bin/sh\necho "backend called" >&2; exit 1\n' > "$S/wtcmd"
out=$(sv clean --run "$WR" 2>&1)
[[ $out == *"vanished: /nonexistent/horch-guard/vanished is already gone"* ]] && grep -q '"cleaned"' $WD/tasks/vanished.json &&
  ok "clean: a checkout already gone is marked cleaned" || ng "clean gone: $out"
rm -rf "$S"

# Folder trust is checked before start creates anything.
T=$(mktemp -d); mkdir -p "$T/home"
git init -q "$T/repo" && ROOT=$(cd -P "$T/repo" && pwd -P)
TR=$("$HORCH" init "trust preflight")
"$HORCH" add --run "$TR" x "x" >/dev/null
st() { HOME="$T/home" SHELL=/bin/sh HORCH_TRUST_CHECK=1 "$HORCH" start --run "$TR" x --repo "$T/repo" "$@" 2>&1; }
out=$(st --agent codex) && ng "trust: untrusted start accepted" ||
  { [[ $out == *"codex on this machine has not trusted $ROOT yet"*"--trust-repo"* ]] && [ "$(status $HORCH_STATE/runs/$TR/tasks/x.json)" = ready ] &&
    ok "trust: untrusted repository refused before anything is created" || ng "trust refuse: $out"; }
out=$(st --agent codex --trust-repo); [[ $out != *"has not trusted"* ]] && ok "trust: --trust-repo lets it start" || ng "trust flag: $out"
out=$(HORCH_TRUSTED_ROOTS="/elsewhere:$T" st --agent codex)
[[ $out == *"under HORCH_TRUSTED_ROOTS, so horch confirms the dialog"* ]] && ok "trust: HORCH_TRUSTED_ROOTS approves in advance" || ng "trust roots: $out"
mkdir -p "$T/home/.codex"; printf '[projects."%s"]\ntrust_level = "trusted"\n' "$ROOT" > "$T/home/.codex/config.toml"
out=$(st --agent codex); [[ $out != *"trust"* ]] && ok "trust: codex record trusted, no question" || ng "trust codex: $out"
printf '{"projects":{"%s":{"hasTrustDialogAccepted":false}}}' "$ROOT" > "$T/home/.claude.json"
out=$(st --agent claude) && ng "trust: claude untrusted accepted" || { [[ $out == *"claude on this machine has not trusted"* ]] && ok "trust: claude record read" || ng "trust claude: $out"; }
printf '{"projects":{"%s":{"hasTrustDialogAccepted":true}}}' "$ROOT" > "$T/home/.claude.json"
out=$(st --agent claude); [[ $out != *"has not trusted"* ]] && ok "trust: claude record trusted" || ng "trust claude ok: $out"
out=$(HOME="$T/home" SHELL=/bin/sh HORCH_TRUST_CHECK=1 "$HORCH" start --run "$TR" x --repo "$T/missing" --agent codex 2>&1)
[[ $out == *"note: could not check folder trust"* && $out != *"has not trusted"* ]] && ok "trust: unreadable record goes ahead with a note" || ng "trust unknown: $out"
rm -rf "$T"

# Messages are confirmed, re-sent and reminded, without a daemon.
M=$(mktemp -d)
EMPTY=$'\033[48;5;8m \033[0m\n\033[48;5;8m› \033[2mAsk Codex to do anything\033[0m\n\033[48;5;8m \033[0m'
DRAFT=$'\033[48;5;8m \033[0m\n\033[48;5;8m› Ask Codex to do anything\033[0m\n\033[48;5;8m \033[0m'
printf '%s\n' "$EMPTY" > $M/w_screen; echo idle > $M/w_status; echo ok > $M/w_mode; echo idle > $M/lead_status
cat > $M/herdr <<'SH'
#!/bin/bash
M=$(dirname "$0")
case "$1 $2 $3" in
  "agent get m:lead") printf '{"result":{"agent":{"agent_status":"%s","agent":"claude"%s}}}\n' "$(cat $M/lead_status)" \
      "$([ -s $M/lead_session ] && printf ',"agent_session":{"value":"%s"}' "$(cat $M/lead_session)")" ;;
  "agent read m:lead") printf 'Transcript with no composer\n' ;;
  "agent prompt m:lead") printf 'LEAD %s\n' "$4" >> $M/log ;;
  "agent get mw-x") printf '{"result":{"agent":{"agent_status":"%s","agent":"codex"}}}\n' "$(cat $M/w_status)" ;;
  "agent read mw-x") cat $M/w_screen ;;
  "agent prompt mw-x")
    case $(cat $M/w_mode) in
      ok) printf 'WORKER %s\n' "$4" >> $M/log ;;
      stall) printf '%s\n' "$DRAFT_SCREEN" > $M/w_screen; echo '{"error":{"code":"agent_prompt_stalled"}}'; exit 1 ;;
      lost) echo '{"error":{"code":"agent_prompt_stalled"}}'; exit 1 ;;
    esac ;;
  "agent send-keys mw-x") echo ENTER >> $M/log; printf '%s\n' "$EMPTY_SCREEN" > $M/w_screen ;;
  "agent wait mw-x") exit 0 ;;
  *) exit 1 ;;
esac
SH
chmod +x $M/herdr
hm() { HERDR_BIN_PATH=$M/herdr HERDR_PANE_ID=m:lead DRAFT_SCREEN="$DRAFT" EMPTY_SCREEN="$EMPTY" "$HORCH" "$@"; }
lead() { echo "$1" > $M/lead_status; hm _status "" m:lead "$1"; }
MR=$(hm init "messaging"); MD=$HORCH_STATE/runs/$MR
hm add --run $MR mw "x" >/dev/null
setst $MD/tasks/mw.json running
jset $MD/tasks/mw.json attempts '[{"n":1,"agent":"mw-x","kind":"codex","machine":"","pane":"m:worker","repo":"r","branch":"b","started":"-"}]'
: > $M/log
hm reply --run $MR mw "first answer" >/dev/null
grep -q 'first answer' $M/log && [ -z "$(ls $MD/outbox/mw)" ] && ok "deliver: confirmed delivery empties the outbox" || ng "deliver ok: $(cat $M/log)"
echo stall > $M/w_mode; : > $M/log
hm reply --run $MR mw "sat in the box" >/dev/null
grep -q ENTER $M/log && [ -z "$(ls $MD/outbox/mw)" ] && ok "deliver: text left in the input box is submitted once" || ng "deliver stall: $(cat $M/log)"
echo lost > $M/w_mode
hm reply --run $MR mw "vanished" >/dev/null
[ -n "$(ls $MD/outbox/mw)" ] && [ -z "$(ls $MD/mail/new)" ] && ok "deliver: unconfirmed text stays queued" || ng "deliver lost kept"
hm _status "" m:worker idle; hm _status "" m:worker idle
[ "$(ls $MD/mail/new | grep -c escalation)" = 1 ] && grep -q "Could not deliver" $MD/mail/new/*escalation* &&
  ok "deliver: third failed try tells the lead once" || ng "deliver escalate: $(ls $MD/mail/new)"
hm _status "" m:worker idle
[ "$(ls $MD/mail/new | grep -c escalation)" = 1 ] && ok "deliver: no repeat after the escalation" || ng "deliver repeat"
echo ok > $M/w_mode; hm _status "" m:worker idle
[ -z "$(ls $MD/outbox/mw)" ] && [ ! -e $MD/tries/mw ] && ok "deliver: success resets the count" || ng "deliver reset"
hm check --run $MR >/dev/null

# The lead is told once, reminded after a turn that left it unread, at most three times.
: > $M/log
hm ask --run $MR --task mw "which way?" >/dev/null
[ "$(grep -c 'LEAD \[horch\] 1 unread message(s) in run '$MR': question from mw' $M/log)" = 1 ] && ok "lead: told what arrived and from whom" || ng "lead told: $(cat $M/log)"
grep -qx "next: .*check --run $MR" $M/log && ok "next: the wake-up ends with the next step" || ng "next wake-up: $(cat $M/log)"
lead idle
[ "$(grep -c LEAD $M/log)" = 1 ] && ok "lead: an idle event without a turn does not repeat it" || ng "lead repeat: $(cat $M/log)"
for i in 1 2 3 4; do lead working; lead idle; done
[ "$(grep -c 'still unread after your last turn' $M/log)" = 3 ] && ok "lead: reminded after each ignoring turn, three times" || ng "lead remind: $(grep -c 'still unread' $M/log)"
hm check --run $MR >/dev/null; : > $M/log
lead working; lead idle
grep -q "mw asked you a question .* ago and is waiting" $M/log && ! grep -q "still unread" $M/log && ok "lead: reminded of a read question left unanswered" || ng "lead unanswered: $(cat $M/log)"
grep -q "^next: .*reply --run $MR mw " $M/log && ok "next: a reminder ends with the next step" || ng "next reminder: $(cat $M/log)"
echo working > $M/w_status
hm reply --run $MR mw "this way" >/dev/null; : > $M/log
lead working; lead idle
[ ! -s $M/log ] && ok "lead: no reminder once answered" || ng "lead answered: $(cat $M/log)"

# Another session in the lead pane gets nothing.
echo s2 > $M/lead_session
python3 -c "import json,sys;p=sys.argv[1];d=json.load(open(p));d['lead_session']='s1';json.dump(d,open(p,'w'),indent=2)" $MD/run.json
: > $M/log; hm escalate --run $MR --task mw "stuck" >/dev/null
[ ! -s $M/log ] && ok "lead: a foreign session in the lead pane is not prompted" || ng "lead foreign: $(cat $M/log)"
echo s1 > $M/lead_session; lead idle
grep -q 'unread message(s)' $M/log && ok "lead: told once its session is back" || ng "lead back: $(cat $M/log)"

# A delivery whose event was missed goes out on the next hook event, from any pane.
hm check --run $MR >/dev/null; echo idle > $M/w_status; : > $M/log
mkdir -p $MD/outbox/mw; echo "missed" > $MD/outbox/mw/1.md
HERDR_BIN_PATH=$M/herdr HERDR_PLUGIN_EVENT_JSON='{"data":{"pane_id":"z:other","agent_status":"idle"}}' "$HORCH" _hook
[ -n "$(ls $MD/outbox/mw)" ] && ok "sweep: a fresh queue is left to its own event" || ng "sweep fresh"
touch -t 202001010000 $MD/outbox/mw/1.md
HERDR_BIN_PATH=$M/herdr HERDR_PLUGIN_EVENT_JSON='{"data":{"pane_id":"z:other","agent_status":"idle"}}' "$HORCH" _hook
grep -q '^missed' $M/log && [ -z "$(ls $MD/outbox/mw)" ] && ok "sweep: a missed delivery goes out on any event" || ng "sweep missed: $(cat $M/log)"
rm -rf $M

# The heartbeat turns quiet stalls into mail for the lead, once per stretch.
H=$(mktemp -d); echo working > $H/w_status; printf 'Reading src/main.rs\n✻ Cogitating… (5m 3s · esc to interrupt)\n' > $H/screen
cat > $H/herdr <<'SH'
#!/bin/bash
H=$(dirname "$0")
case "$1 $2 $3" in
  "agent get h:lead") printf '{"result":{"agent":{"agent_status":"idle","agent":"claude"}}}\n' ;;
  "agent read h:lead") printf 'Transcript with no composer\n' ;;
  "agent prompt h:lead") printf 'LEAD %s\n' "$4" >> $H/log ;;
  "agent get hb-x") printf '{"result":{"agent":{"agent_status":"%s","agent":"codex"}}}\n' "$(cat $H/w_status)" ;;
  "agent read hb-x"|"agent read h:worker") cat $H/screen ;;
  *) exit 1 ;;
esac
SH
chmod +x $H/herdr
hb() { HERDR_BIN_PATH=$H/herdr HERDR_PANE_ID=h:lead HORCH_STALL_SECS=0 HORCH_BLOCKED_SECS=0 HORCH_QUEUED_SECS=0 "$HORCH" "$@"; }
tick() { hb _heartbeat --run $HR --once; }
esc() { cat $HD/mail/new/*escalation* 2>/dev/null | grep -c "$1"; }
HR=$(hb init "heartbeat"); HD=$HORCH_STATE/runs/$HR
hb add --run $HR hb "x" >/dev/null; setst $HD/tasks/hb.json running
jset $HD/tasks/hb.json attempts '[{"n":1,"agent":"hb-x","kind":"codex","machine":"","pane":"h:worker","repo":"r","branch":"b","started":"-"}]'
tick; printf 'Reading src/main.rs\n✶ Pondering… (6m 9s · esc to interrupt)\n' > $H/screen; tick
[ "$(esc 'screen has not changed')" = 1 ] && grep -q 'Reading src/main.rs' $HD/mail/new/*escalation* &&
  ok "heartbeat: a working worker whose screen only ticks its timer is reported, with its output" || ng "heartbeat stall: $(esc 'screen has not changed')"
grep -q "nnext: .*read --run $HR hb, and stop it with " $HD/mail/new/*escalation* && ok "next: heartbeat mail ends with the next step" || ng "next heartbeat: $(cat $HD/mail/new/*escalation*)"
tick
[ "$(esc 'screen has not changed')" = 1 ] && ok "heartbeat: once per stretch" || ng "heartbeat stall repeat"
printf 'Reading src/main.rs\nEditing src/lead.rs\n' > $H/screen; tick; tick
[ "$(esc 'screen has not changed')" = 2 ] && ok "heartbeat: new output starts a new stretch" || ng "heartbeat new stretch: $(esc 'screen has not changed')"
pad=$(printf '%*s' 260 ''); rule=$(printf '─%.0s' $(seq 1 300))
printf 'Reading src/main.rs   \n\n%s\n%s\n  ← for agents%s⚠ 2 warnings\n' "$pad" "$rule" "$pad" > $H/screen; tick; tick
last=$(ls -t $HD/mail/new/*escalation* | head -1)
[ "$(esc 'screen has not changed')" = 3 ] && python3 - "$last" <<'PY' && ok "heartbeat: last output has no blank, rule or padded lines" || ng "heartbeat last output: $(cat "$last")"
import json, sys
body = next(v for v in json.load(open(sys.argv[1])).values() if isinstance(v, str) and "Last output" in v)
lines = body.split("Last output:\n", 1)[1].split("\nnext:")[0].split("\n")
sys.exit(lines != ["Reading src/main.rs", "  ← for agents" + " " * 186 + "…"])
PY
hb check --run $HR >/dev/null
for i in 1 2 3; do printf 'step %s\n' "$(printf 'x%.0s' $(seq 1 $i))" > $H/screen; tick; done
[ -z "$(ls $HD/mail/new)" ] && ok "heartbeat: a worker making progress is left alone" || ng "heartbeat progress: $(ls $HD/mail/new)"
echo blocked > $H/w_status; tick; tick; tick
[ "$(esc 'waited at a dialog')" = 1 ] && ok "heartbeat: a worker left at a dialog is reported once" || ng "heartbeat blocked: $(esc 'waited at a dialog')"
hb check --run $HR >/dev/null; echo working > $H/w_status
jset $HD/tasks/hb.json blocked_notified true; tick
grep -q '"blocked_notified": false' $HD/tasks/hb.json && ok "heartbeat: clears a dialog flag once herdr reports the worker past it" || ng "heartbeat stale dialog: $(cat $HD/tasks/hb.json)"
mkdir -p $HD/outbox/hb; echo "late" > $HD/outbox/hb/1.md; touch -t 202001010000 $HD/outbox/hb/1.md
tick; tick
[ "$(esc 'has not reached it')" = 1 ] && [ -n "$(ls $HD/outbox/hb)" ] && ok "heartbeat: a message that has not reached its worker is reported once" || ng "heartbeat queued: $(esc 'has not reached it')"
grep -q "LEAD \[horch\] .*unread message(s) in run $HR" $H/log && ok "heartbeat: its mail wakes the lead" || ng "heartbeat wake: $(cat $H/log)"
rm -rf $HD/outbox/hb; hb check --run $HR >/dev/null
setst $HD/tasks/hb.json completed; jset $HD/run.json closed true
echo 999999 > $HD/heartbeat.pid; tick
[ ! -e $HD/heartbeat.pid ] && [ -z "$(ls $HD/mail/new)" ] && ok "heartbeat: a closed run ends it" || ng "heartbeat closed"
# A real heartbeat: started by init, restarted by doctor --fix, gone after close. Own state, so
# doctor --fix starts heartbeats only for these runs.
HS=$(mktemp -d); lhb() { HORCH_STATE=$HS hb "$@"; }
LR=$(HORCH_HEARTBEAT=1 HORCH_HEARTBEAT_SECS=1 lhb init "live heartbeat"); LD=$HS/runs/$LR
pid=$(cat $LD/heartbeat.pid 2>/dev/null)
ps -o command= -p "$pid" 2>/dev/null | grep -q "_heartbeat --run $LR" && ok "heartbeat: init starts it" || ng "heartbeat init: pid=$pid"
HORCH_HEARTBEAT=1 lhb doctor 2>&1 | grep -q "$LR: heartbeat not running" && ng "heartbeat: doctor flags a live one" || ok "heartbeat: doctor accepts a live one"
lhb close --run $LR >/dev/null 2>&1; for i in 1 2 3 4; do kill -0 "$pid" 2>/dev/null || break; sleep 1; done
! kill -0 "$pid" 2>/dev/null && [ ! -e $LD/heartbeat.pid ] && ok "heartbeat: exits after its run closes" || ng "heartbeat lingers: $pid"
OR=$(lhb init "no heartbeat yet")
out=$(HORCH_HEARTBEAT=1 lhb doctor 2>&1); [[ $out == *"$OR: heartbeat not running"* ]] && ok "heartbeat: doctor reports a missing one" || ng "heartbeat doctor: $out"
HORCH_HEARTBEAT=1 HORCH_HEARTBEAT_SECS=1 lhb doctor --fix >/dev/null 2>&1; opid=$(cat $HS/runs/$OR/heartbeat.pid 2>/dev/null)
ps -o command= -p "$opid" 2>/dev/null | grep -q "_heartbeat --run $OR" && ok "heartbeat: doctor --fix starts it" || ng "heartbeat fix: $opid"
lhb close --run $OR >/dev/null 2>&1; kill "$opid" 2>/dev/null
rm -rf $HS
rm -rf $H

# Accepting reports: check cleans completed workers, keeps failed ones for the lead, and keeps
# branches whose commits are found nowhere else. Real git, built-in backend, stub herdr.
A=$(mktemp -d); A=$(cd -P "$A" && pwd -P)
G() { git -c user.name=t -c user.email=t@t -c init.defaultBranch=main "$@"; }
G init -q --bare "$A/origin.git"; G clone -q "$A/origin.git" "$A/repo" 2>/dev/null
echo base >"$A/repo/f"; G -C "$A/repo" add f; G -C "$A/repo" commit -qm base; G -C "$A/repo" push -q origin main
G -C "$A/repo" remote set-head origin --auto >/dev/null
cat > "$A/herdr" <<'SH'
#!/bin/sh
A=$(dirname "$0")
case "$1 $2" in
  "agent get") s=$(cat "$A/status-$3" 2>/dev/null || echo idle)
    printf '{"result":{"agent":{"agent_status":"%s","agent":"codex"}}}\n' "$s" ;;
  "agent wait") echo "$3" >> "$A/waited" ;;
  "agent prompt") printf '%s\n' "$4" >> "$A/log" ;;
  "worktree remove") git -C "$A/repo" worktree remove --force "$A/$4" ;;
  "workspace list") echo '{"result":{"workspaces":[]}}' ;;
  "agent list") echo '{"result":{"agents":[]}}' ;;
  *) exit 1 ;;
esac
SH
chmod +x "$A/herdr"
ac() { HORCH_STATE=$A/state HERDR_BIN_PATH=$A/herdr HERDR_PANE_ID=a:lead "$HORCH" "$@"; }
AR=$(ac init "accept"); AD=$A/state/runs/$AR
# worker <task> <how>: a checkout on horch/<task> with one commit, then pushed, dirty or left as is.
worker() {
  G -C "$A/repo" worktree add -q -b "horch/$1" "$A/wt-$1" origin/main 2>/dev/null
  echo "$1" >"$A/wt-$1/$1"; G -C "$A/wt-$1" add "$1"; G -C "$A/wt-$1" commit -qm "$1"
  case $2 in pushed) G -C "$A/wt-$1" push -q origin "horch/$1" ;; dirty) echo wip >"$A/wt-$1/wip" ;; esac
  ac add --run "$AR" "$1" "x" >/dev/null; setst "$AD/tasks/$1.json" running
  python3 - "$AD/tasks/$1.json" "$1" "$A" <<'PY'
import json, sys
p, t, a = sys.argv[1:]
d = json.load(open(p))
d["attempts"] = [{"n": 1, "agent": f"{t}-x", "kind": "codex", "machine": "", "pane": f"a:{t}", "workspace": f"wt-{t}",
                  "path": f"{a}/wt-{t}", "repo": f"{a}/repo", "branch": f"horch/{t}", "started": "-"}]
json.dump(d, open(p, "w"), indent=2)
PY
}
worker kept committed; worker gone pushed; worker dirty dirty; worker busy committed; worker fail committed
echo working > "$A/status-busy-x"
for t in kept gone dirty busy; do ac done --run "$AR" --task $t --outcome succeeded "did $t" >/dev/null; done
ac done --run "$AR" --task fail --outcome failed "tests would not pass" >/dev/null
out=$(ac check --run "$AR")
[[ $out == *"kept: cleaned: removed $A/wt-kept (horch/kept); kept branch horch/kept"* ]] && [ ! -d "$A/wt-kept" ] &&
  G -C "$A/repo" rev-parse -q --verify horch/kept >/dev/null && grep -q '"branch_kept": true' "$AD/tasks/kept.json" &&
  ok "accept: unmerged commits keep their branch, the checkout goes" || ng "accept kept: $out"
[[ $out == *"gone: cleaned: removed $A/wt-gone (horch/gone)"* ]] && [ ! -d "$A/wt-gone" ] &&
  ! G -C "$A/repo" rev-parse -q --verify refs/heads/horch/gone >/dev/null &&
  ok "accept: a pushed branch is removed with its checkout" || ng "accept pushed: $out"
[[ $out == *"dirty: kept: uncommitted changes"*"clean --run $AR dirty"* ]] && [ -e "$A/wt-dirty/wip" ] &&
  ! grep -q '"cleaned"' "$AD/tasks/dirty.json" && ok "accept: uncommitted work keeps the worktree" || ng "accept dirty: $out"
[[ $out == *"busy: worker still working; cleanup left for later"* ]] && [ -d "$A/wt-busy" ] && grep -qx busy-x "$A/waited" &&
  ok "accept: waits for a working worker, then leaves it" || ng "accept busy: $out"
[[ $out == *"fail: failed; its worktree and pane are kept for you"* ]] && [ -d "$A/wt-fail" ] &&
  ! grep -q '"cleaned"' "$AD/tasks/fail.json" && ok "accept: a failed worker is kept for the lead" || ng "accept failed: $out"
tj=$(ac tree --run "$AR" --json)
printf '%s' "$tj" | python3 -c 'import json,sys; v=json.load(sys.stdin); sys.exit(0 if any(n.get("task")=="fail" and n["what"].startswith("failed;") for n in v["attention"]) else 1)' &&
  ok "tree: a kept failed task tells the lead what to do" || ng "tree failed: $tj"
: > "$A/log"
ac _status "" a:lead working; ac _status "" a:lead idle
grep -q "fail failed and its worktree and pane are kept for you" "$A/log" && ok "lead: reminded of a failed task left kept" || ng "lead failed: $(cat "$A/log")"
out=$(ac clean --run "$AR" fail)
[[ $out == "fail: removed $A/wt-fail (horch/fail); kept branch horch/fail"* ]] && [ -d "$A/wt-dirty" ] && [ -d "$A/wt-busy" ] &&
  ok "clean <task>: cleans only the named task" || ng "clean named: $out"
: > "$A/log"
ac _status "" a:lead working; ac _status "" a:lead idle
! grep -q "fail failed" "$A/log" && ok "lead: no reminder once the failed task is cleaned" || ng "lead failed cleaned: $(cat "$A/log")"
# A retry clears the previous attempt first, and refuses while it holds uncommitted work.
worker retry dirty
ac done --run "$AR" --task retry --outcome failed "x" >/dev/null; ac check --run "$AR" >/dev/null
out=$(ac start --run "$AR" retry --repo "$A/repo" 2>&1) && ng "retry: dirty previous attempt accepted" ||
  { [[ $out == *"previous attempt of 'retry' is kept: uncommitted changes"* ]] && [ "$(status "$AD/tasks/retry.json")" = failed ] && [ -e "$A/wt-retry/wip" ] &&
    ok "retry: refused while the previous attempt has uncommitted work" || ng "retry dirty: $out"; }
rm "$A/wt-retry/wip"
out=$(ac start --run "$AR" retry --repo "$A/repo" 2>&1)
[[ $out == *"retry: previous attempt removed $A/wt-retry (horch/retry); kept branch horch/retry"* ]] && [ ! -d "$A/wt-retry" ] &&
  grep -q '"cleaned"' "$AD/tasks/retry.json" && ok "retry: the previous attempt is cleaned, its branch kept for the new one" || ng "retry clean: $out"
ac cancel --run "$AR" retry >/dev/null 2>&1
G -C "$A/repo" worktree remove --force "$A/wt-dirty"; echo idle > "$A/status-busy-x"
out=$(ac close --run "$AR" 2>&1)
[[ $out == *"branch "*"horch/fail, horch/kept"*" of $A/repo"*"commits are found nowhere else"* && $out != *"  branch horch/gone of"* ]] &&
  ok "close: names the branches cleanup kept" || ng "close branches: $out"
[[ $(grep -c '→' <<<"$out") == 2 && $out == *"left 6:"* && $(tail -n 1 <<<"$out") == "next: "*"branch -D "*"horch/fail horch/kept"* ]] &&
  ok "close: leftovers that share a fix are listed once, with one fix for all, and next: runs it" || ng "close grouped: $out"
rm -rf "$A"

# Finishing leaves nothing behind: close goes down the run tree, removes checkouts by their path,
# settles branches, and lists what stays with why. Real git, built-in backend, stub herdr whose
# workspaces are the ws-<id> files (each holding its checkout path).
F=$(mktemp -d); F=$(cd -P "$F" && pwd -P)
G init -q --bare "$F/origin.git"; G clone -q "$F/origin.git" "$F/repo" 2>/dev/null
echo base >"$F/repo/f"; G -C "$F/repo" add f; G -C "$F/repo" commit -qm base; G -C "$F/repo" push -q origin main
G -C "$F/repo" remote set-head origin --auto >/dev/null; G clone -q "$F/origin.git" "$F/other" 2>/dev/null
cat > "$F/herdr" <<'SH'
#!/bin/sh
F=$(dirname "$0")
case "$1 $2" in
  "agent get") printf '{"result":{"agent":{"agent_status":"%s","agent":"codex"}}}\n' "$(cat "$F/status-$3" 2>/dev/null || echo idle)" ;;
  "agent wait"|"agent prompt"|"agent send-keys") ;;
  "worktree remove") echo "$4" >> "$F/removed-ws"; git -C "$F/repo" worktree remove --force "$(cat "$F/ws-$4")" && rm "$F/ws-$4" ;;
  "workspace list") printf '{"result":{"workspaces":['; sep=
    for w in "$F"/ws-*; do [ -e "$w" ] || continue
      printf '%s{"workspace_id":"%s","label":"x","agent_status":"unknown","pane_count":1,"worktree":{"checkout_path":"%s","repo_root":"%s/repo","is_linked_worktree":true}}' "$sep" "${w##*/ws-}" "$(cat "$w")" "$F"; sep=,
    done; printf ']}}\n' ;;
  "agent list") echo '{"result":{"agents":[]}}' ;;
  *) exit 1 ;;
esac
SH
chmod +x "$F/herdr"
fc() { HORCH_STATE=$F/state HERDR_BIN_PATH=$F/herdr HERDR_PANE_ID=${PANE:-f:lead} "$HORCH" "$@"; }
# fw <run> <task> <none|committed|pushed|dirty> [workspace id, - when closed by hand]
fw() {
  G -C "$F/repo" worktree add -q -b "horch/$2" "$F/wt-$2" origin/main 2>/dev/null
  if [ "$3" != none ]; then echo "$2" >"$F/wt-$2/$2"; G -C "$F/wt-$2" add "$2"; G -C "$F/wt-$2" commit -qm "$2"; fi
  case $3 in pushed) G -C "$F/wt-$2" push -q origin "horch/$2" ;; dirty) echo wip >"$F/wt-$2/wip" ;; esac
  local ws=${4:-w-$2}; [ "$ws" = - ] || printf '%s' "$F/wt-$2" > "$F/ws-$ws"
  fc add --run "$1" "$2" "x" >/dev/null; setst "$F/state/runs/$1/tasks/$2.json" running
  python3 - "$F/state/runs/$1/tasks/$2.json" "$2" "$F" "$ws" <<'PY2'
import json, sys
p, t, f, ws = sys.argv[1:]
d = json.load(open(p))
d["attempts"] = [{"n": 1, "agent": f"{t}-x", "kind": "codex", "machine": "", "pane": f"f:{t}", "workspace": ws if ws != "-" else f"w-gone-{t}",
                  "path": f"{f}/wt-{t}", "repo": f"{f}/repo", "branch": f"horch/{t}", "started": "-"}]
json.dump(d, open(p, "w"), indent=2)
PY2
}
squash() { G -C "$F/other" pull -q --ff-only origin main; G -C "$F/other" fetch -q "$1" "horch/$2" && G -C "$F/other" merge -q --squash FETCH_HEAD >/dev/null &&
  G -C "$F/other" commit -qm "$2 (#1)" && G -C "$F/other" push -q origin main; }
FR=$(fc init "finish"); FD=$F/state/runs/$FR
fw "$FR" kept committed; fw "$FR" pushed pushed; fw "$FR" fail committed; fw "$FR" byhand none -
fw "$FR" reused none wReused; mkdir "$F/elsewhere"; printf '%s' "$F/elsewhere" > "$F/ws-wReused"
fw "$FR" open none; fw "$FR" dirty dirty; fw "$FR" busy none; echo working > "$F/status-busy-x"
for t in kept pushed byhand reused open dirty busy; do fc done --run "$FR" --task $t --outcome succeeded "did $t" >/dev/null; done
fc done --run "$FR" --task fail --outcome failed "no" >/dev/null
out=$(fc check --run "$FR")
grep -qx w-open "$F/removed-ws" && ! grep -q wReused "$F/removed-ws" && [ ! -d "$F/wt-open" ] && [ ! -d "$F/wt-byhand" ] &&
  [ ! -d "$F/wt-reused" ] && [ -d "$F/elsewhere" ] && [ -z "$(G -C "$F/repo" worktree list | grep -e wt-byhand -e wt-reused)" ] &&
  ok "clean: found by checkout path, also when its workspace was closed by hand or its id now names another" ||
  ng "clean by path: $out / $(cat "$F/removed-ws" 2>/dev/null)"
[[ $out == *"busy: worker still working; cleanup left for later"* ]] && grep -q '"clean_due": true' "$FD/tasks/busy.json" && [ -d "$F/wt-busy" ] ||
  ng "deferred: $out"
echo idle > "$F/status-busy-x"; fc _status "" f:other idle
[ ! -d "$F/wt-busy" ] && grep -q '"cleaned"' "$FD/tasks/busy.json" &&
  ok "deferred: a cleanup left for a busy worker runs at the next hook event once it is idle" || ng "deferred retry: $(cat "$FD/tasks/busy.json")"
squash "$F/repo" kept; squash origin pushed
out=$(fc close --run "$FR"); json=$(fc close --run "$FR" --json)
[[ $out == *"kept: deleted merged branch horch/kept"* ]] && ! G -C "$F/repo" rev-parse -q --verify refs/heads/horch/kept >/dev/null &&
  ok "close: deletes a kept branch once its commits are merged" || ng "close merged kept: $out"
[ ! -d "$F/wt-fail" ] && [[ $out == *"branch horch/fail of $F/repo ($FR/fail on "*"commits are found nowhere else"*"branch -D horch/fail"* ]] &&
  ok "close: removes a failed task's checkout and names its unmerged branch" || ng "close failed: $out"
[[ $out == *"remote branch horch/pushed of $F/repo"*"merged; the run's grants do not include \"delete merged branches\""*"git -C $F/repo push origin --delete horch/pushed"* ]] &&
  [ -n "$(G -C "$F/repo" ls-remote origin horch/pushed)" ] && ok "close: names a merged remote branch and the command that deletes it" || ng "close remote: $out"
[[ $out == *"checkout $F/wt-dirty ($FR/dirty on "*"uncommitted changes"*"clean --run $FR dirty --force"* ]] && [ -e "$F/wt-dirty/wip" ] &&
  ok "close: uncommitted work stays, named with the way out" || ng "close dirty: $out"
first=$(printf '%s' "$json" | python3 -c 'import json,sys; print(json.load(sys.stdin)["left"][0]["fix"])')
[[ $out == *"left 3:"* && $(printf '%s\n' "$out" | tail -n 1) == "next: $first" ]] &&
  printf '%s' "$json" | js 'sorted((l["what"],l["why"]) for l in v["left"])==[("branch","unmerged"),("checkout","uncommitted"),("remote_branch","not_granted")]' &&
  ok "close: the audit lists each leftover once, in text and --json, and next: is its first fix" || ng "close audit: $out / $json"
out=$(fc doctor 2>&1) && ng "doctor: leftovers exit 0" ||
  { [[ $out == *"$FR/dirty: checkout $F/wt-dirty"*"→ "*"clean --run $FR dirty --force"* && $(printf '%s\n' "$out" | tail -n 1) == "next: "*" clean --run "* ]] &&
    ok "doctor: reports what a closed run left, and its next: line is the first fix" || ng "doctor leftovers: $out"; }
# With the grant, a merged remote branch goes too; then nothing is left.
GR=$(fc init --grant "delete merged branches" "granted"); fw "$GR" pushed2 pushed
fc done --run "$GR" --task pushed2 --outcome succeeded "x" >/dev/null; fc check --run "$GR" >/dev/null; squash origin pushed2
out=$(fc close --run "$GR")
[[ $out == *"deleted merged remote branch horch/pushed2"* && $out == *"nothing left"* ]] && [ -z "$(G -C "$F/repo" ls-remote origin horch/pushed2)" ] &&
  ok "close: with the grant, deletes a merged remote branch; nothing left" || ng "close granted: $out"
# cancel --all closes the run; next: points at close, which removes everything.
CR=$(fc init "cancelled"); fw "$CR" c1 none; fw "$CR" c2 committed
out=$(fc cancel --run "$CR" --all)
[[ $(printf '%s\n' "$out" | tail -n 1) == *"close --run $CR" ]] && ok "cancel --all: next: is close" || ng "cancel next: $out"
out=$(fc close --run "$CR")
[ ! -d "$F/wt-c1" ] && [ ! -d "$F/wt-c2" ] && [[ $out == *"branch horch/c2 of"* && $out != *"checkout"* ]] &&
  ok "close: after cancel --all, removes the cancelled workers" || ng "close cancelled: $out"
# Sub-runs: reading a manager's report cleans its workers; close goes down to the sub-runs of failed ones.
TR=$(fc init "tree"); fw "$TR" lead1 none; fw "$TR" lead2 none
C1=$(PANE=f:lead1 fc init --parent "$TR" --task lead1 "sub one"); C2=$(PANE=f:lead2 fc init --parent "$TR" --task lead2 "sub two")
fw "$C1" s1 none; fw "$C1" s2 none; fw "$C2" s3 none
fc done --run "$C1" --task s1 --outcome succeeded "x" >/dev/null; fc cancel --run "$C1" s2 >/dev/null
# Sub-leads read their reports and leave the cleanup to their lead.
PANE=f:lead1 fc check --run "$C1" --keep-worktrees >/dev/null
fc done --run "$TR" --task lead1 --outcome succeeded "x" >/dev/null
out=$(fc check --run "$TR")
[[ $out == *"lead1: cleaned: sub-run $C1 cleaned; removed"* ]] && [ ! -d "$F/wt-s1" ] && [ ! -d "$F/wt-s2" ] && [ ! -d "$F/wt-lead1" ] &&
  ok "sub-run: reading the manager's report removes its workers, then the manager" || ng "sub-run accept: $out"
fc done --run "$C2" --task s3 --outcome succeeded "x" >/dev/null; PANE=f:lead2 fc check --run "$C2" --keep-worktrees >/dev/null
fc done --run "$TR" --task lead2 --outcome failed "x" >/dev/null; fc check --run "$TR" >/dev/null
[ -d "$F/wt-s3" ] || ng "sub-run: a failed manager's workers went before close"
out=$(fc close --run "$TR")
[ ! -d "$F/wt-s3" ] && [ ! -d "$F/wt-lead2" ] && grep -q '"closed": true' "$F/state/runs/$C2/run.json" && [[ $out == *"nothing left"* ]] &&
  ok "close: goes down to the sub-runs" || ng "close tree: $out"
# Closed runs whose audit found nothing are pruned after HORCH_PRUNE_DAYS; runs with leftovers stay.
touch -t 202001010000 "$F/state/runs/$GR/leftovers.json" "$FD/leftovers.json"
HORCH_PRUNE_DAYS=0 fc init "keep all" >/dev/null 2>&1
[ -d "$F/state/runs/$GR" ] || ng "prune: HORCH_PRUNE_DAYS=0 pruned"
fc init "prune" >/dev/null 2>&1
[ ! -d "$F/state/runs/$GR" ] && [ -d "$FD" ] && [ -d "$F/state/runs/$TR" ] &&
  ok "prune: an old closed run with nothing left goes; one with leftovers stays" || ng "prune: $(ls "$F/state/runs")"
# Unread mail keeps a closed run, and so does a sub-run whose run is not on this machine.
UR=$(fc init "unread"); fw "$UR" u1 none; fw "$UR" u2 none
fc done --run "$UR" --task u1 --outcome succeeded "x" >/dev/null; fc cancel --run "$UR" --all >/dev/null; fc doctor --fix >/dev/null 2>&1
OR=$(fc init "orphan sub"); fc close --run "$OR" >/dev/null
LM=$(fc init "late mail"); fc close --run "$LM" >/dev/null
echo '{"type":"done","task":"late","from":"w","at":"-","body":"b"}' > "$F/state/runs/$LM/mail/new/1-late-done.json"
python3 - "$F/state/runs/$OR/run.json" <<'PY'
import json, sys
p = sys.argv[1]; d = json.load(open(p)); d["parent"] = {"run": "r-on-another-machine", "task": "t"}; json.dump(d, open(p, "w"), indent=2)
PY
touch -t 202001010000 "$F/state/runs/"{$UR,$OR,$LM}/leftovers.json; fc init "prune again" >/dev/null 2>&1
[ -d "$F/state/runs/$UR" ] && grep -q '"why": "unread"' "$F/state/runs/$UR/leftovers.json" &&
  ok "prune: a closed run with an unread report stays, and its audit says so" || ng "prune unread: $(cat "$F/state/runs/$UR/leftovers.json" 2>&1)"
[ -d "$F/state/runs/$OR" ] && ok "prune: a sub-run goes only with its run" || ng "prune orphan sub-run"
[ -d "$F/state/runs/$LM" ] && ok "prune: mail that came after the audit keeps the run" || ng "prune late mail"
# The user put their own checkout at the worker's path: it stays, and the worker's branch is judged on its own.
XR=$(fc init "replaced"); fw "$XR" swap committed -
G -C "$F/repo" worktree remove --force "$F/wt-swap"; G -C "$F/repo" worktree add -q -b userwork "$F/wt-swap" origin/main 2>/dev/null
fc done --run "$XR" --task swap --outcome succeeded "x" >/dev/null; fc check --run "$XR" >/dev/null
out=$(fc close --run "$XR")
[ -d "$F/wt-swap" ] && G -C "$F/repo" rev-parse -q --verify refs/heads/horch/swap >/dev/null &&
  [[ $out == *"checkout $F/wt-swap"*"now holds a checkout on branch userwork"* && $out == *"branch horch/swap of"*"found nowhere else"* ]] &&
  ok "close: a checkout the user put at the worker's path stays, and so does the worker's unmerged branch" || ng "close replaced: $out"
out=$(fc clean --run "$XR" swap --force)
[ -d "$F/wt-swap" ] && grep -q '"cleaned"' "$F/state/runs/$XR/tasks/swap.json" &&
  ok "clean --force forgets a replaced checkout and removes nothing there" || ng "clean replaced: $out"
# A kept branch someone checked out is listed, never "nothing left".
G -C "$F/repo" worktree add -q "$F/users-wt" horch/swap
out=$(fc close --run "$XR")
[[ $out == *"branch horch/swap of"*"checked out in $F/users-wt"* && $out != *"nothing left"* ]] &&
  ok "close: a kept branch checked out in another worktree is listed" || ng "close checked out: $out"
G -C "$F/repo" worktree remove --force "$F/users-wt"
# Pushed, then deleted on origin, and origin does not answer: the stale tracking ref is no proof.
G -C "$F/repo" push -q origin horch/swap; G -C "$F/other" push -q origin :horch/swap
url=$(G -C "$F/repo" remote get-url origin); G -C "$F/repo" remote set-url origin "$F/gone.git"
out=$(fc close --run "$XR"); G -C "$F/repo" remote set-url origin "$url"
G -C "$F/repo" rev-parse -q --verify refs/heads/horch/swap >/dev/null && [[ $out == *"branch horch/swap of"*"could not read the repository or fetch origin"* ]] &&
  ok "close: a branch whose only other copy is a stale tracking ref stays" || ng "close stale ref: $out"
# A merged remote branch that moved since the check stays (the tracking ref here is not refreshed).
LR=$(fc init --grant "delete merged branches" "lease"); fw "$LR" moved pushed
fc done --run "$LR" --task moved --outcome succeeded "x" >/dev/null; fc check --run "$LR" >/dev/null; squash origin moved
G -C "$F/repo" fetch -q origin; G -C "$F/other" push -q --force origin main:horch/moved
G -C "$F/repo" config remote.origin.fetch +refs/heads/main:refs/remotes/origin/main
out=$(fc close --run "$LR"); G -C "$F/repo" config remote.origin.fetch '+refs/heads/*:refs/remotes/origin/*'
[ -n "$(G -C "$F/repo" ls-remote origin horch/moved)" ] && [[ $out == *"remote branch horch/moved of"*"moved since the check"* ]] &&
  ok "close: deleting a merged remote branch is leased to the commit it judged" || ng "close lease: $out"
out=$(fc close --run "$LR" --keep-worktrees 2>&1) && ng "close: --keep-worktrees accepted" ||
  { [[ $out == *"--keep-worktrees is gone"* ]] && ok "close: the removed --keep-worktrees is refused with what close does now" || ng "close keep: $out"; }
out=$(fc close --run "$LR" --bogus 2>&1) && ng "close: unknown flag accepted" ||
  { [[ $out == *"unknown argument --bogus"* ]] && ok "close: an unknown flag is refused" || ng "close bogus: $out"; }
# A clean detached checkout the user made at the worker's old path stays, with its ignored files.
DR=$(fc init "detached"); fw "$DR" det committed -; fw "$DR" tip committed -
G -C "$F/repo" worktree remove --force "$F/wt-det"; G -C "$F/repo" worktree add -q --detach "$F/wt-det" origin/main 2>/dev/null
echo ignored-by-git >> "$F/repo/.git/info/exclude"; echo keep > "$F/wt-det/ignored-by-git"
G -C "$F/wt-tip" checkout -q --detach
for t in det tip; do fc done --run "$DR" --task $t --outcome succeeded "x" >/dev/null; done; fc check --run "$DR" >/dev/null
out=$(fc close --run "$DR")
[ -e "$F/wt-det/ignored-by-git" ] && [[ $out == *"checkout $F/wt-det"*"now holds a detached checkout at"* ]] &&
  ok "close: a detached checkout at origin's default branch at the worker's path is left alone and listed" || ng "close detached: $out"
[ ! -d "$F/wt-tip" ] && ok "close: a worker's checkout detached at its own branch tip is still removed" || ng "close detached tip: $out"
# A checkout deleted with rm -rf leaves no registration that holds its branch.
GR2=$(fc init "rm -rf"); fw "$GR2" wiped committed -; rm -rf "$F/wt-wiped"
fc done --run "$GR2" --task wiped --outcome succeeded "x" >/dev/null; out=$(fc check --run "$GR2"); out2=$(fc close --run "$GR2")
[ -z "$(G -C "$F/repo" worktree list | grep wt-wiped)" ] && [[ $out == *"already gone; dropped its git worktree registration"* ]] &&
  [[ $out2 != *"checked out in"* && $out2 == *"branch horch/wiped of"*"found nowhere else"* ]] &&
  ok "clean: a checkout deleted by hand loses its stale registration; close judges its branch" || ng "clean wiped: $out / $out2"
# An option a command does not take is refused before it acts: a typo must not clean a checkout.
KR=$(fc init "typo"); fw "$KR" typo committed
fc done --run "$KR" --task typo --outcome succeeded "x" >/dev/null
out=$(fc check --run "$KR" --keep-worktree 2>&1) && ng "options: check --keep-worktree accepted" ||
  { [[ $out == *"check: unknown argument --keep-worktree"* ]] && [ -d "$F/wt-typo" ] && [ -n "$(ls "$F/state/runs/$KR/mail/new")" ] &&
    ok "options: check --keep-worktree (a typo) is refused and keeps the checkout and the mail" || ng "options typo: $out"; }
bad=; for c in ls tree doctor clean cancel start add reply read trust guide preflight done; do
  fc $c --run "$KR" --bogus x >/dev/null 2>&1 && bad="$bad $c"; done
out=$(fc check --run "$KR" --keep-worktrees=yes 2>&1) && ng "options: a value on a flag accepted" ||
  { [[ $out == *"check: --keep-worktrees takes no value"* ]] && [ -d "$F/wt-typo" ] && ok "options: a value given to a flag is refused before acting" || ng "options flag=: $out"; }
out=$(fc ls --run "$KR" --bogus=1 2>&1) && ng "options: unknown --bogus=1 accepted" ||
  { [[ $out == *"unknown argument --bogus=1"* ]] && ok "options: an unknown --name=value is refused" || ng "options bogus=: $out"; }
out=$(fc start --run "$KR" note --modle=x 2>&1) && ng "options: start --modle=x accepted" ||
  { [[ $out == *"start: unknown argument --modle=x"* ]] && ok "options: start, which takes no text, refuses --modle=x" || ng "options modle=: $out"; }
out=$(fc start --run "$KR" note --join --model=m9 2>&1)
[[ $out == *"no task '--model=m9' in this run to join"* ]] &&
  ok "options: a value given in the space form is never split, even one that reads as --model=m9" || ng "options space value: $out"
out=$(fc add --run "$KR" note "text that mentions --keep-worktree in passing" 2>&1)
[ -z "$bad" ] && [[ $out == ready* ]] && ok "options: every command refuses an unknown option, not text" || ng "options: accepted by$bad / $out"
out=$(fc done --run "$KR" --task note --outcome failed "--single" 2>&1) && ng "options: done --single accepted" ||
  [[ $out == *"unknown argument --single"*"after a lone --"* ]] || ng "options: refusal does not name --: $out"
out=$(fc done --run "$KR" --task note --outcome failed -- "--single" 2>&1)
[[ $out == sent* ]] && grep -rqF '"[failed] --single"' "$F/state/runs/$KR/mail/new" &&
  ok "options: text after a lone -- is text, even one word that starts with --" || ng "options --: $out"
out=$(fc ls --run "$KR" --bogus 2>&1); out2=$(fc reply --run "$KR" note --bogus 2>&1)
[[ $out == *"unknown argument --bogus"* && $out != *"lone --"* && $out2 == *"after a lone --"* ]] &&
  ok "options: only commands that take text hint at a lone --" || ng "options hint: $out / $out2"
# A command that takes text splits no --name=value: a word that is not its own option stays text.
out=$(fc add --run "$KR" eqtext "--name=value should be accepted by the parser" 2>&1)
[[ $out == ready* ]] && grep -qxF -- "--name=value should be accepted by the parser" "$F/state/runs/$KR/tasks/eqtext.spec.md" &&
  ok "options: add keeps a spec that starts with --name=value" || ng "options add text: $out"
out=$(fc reply --run "$KR" eqtext "--max=5 is too small" 2>&1); out2=$(fc reply --run "$KR" eqtext Use --name=value now 2>&1)
[[ $out == *"task 'eqtext' was never started"* && $out2 == *"task 'eqtext' was never started"* ]] &&
  ok "options: reply reads --max=5 and --name=value in a message as text" || ng "options reply text: $out / $out2"
out=$(fc done --run "$KR" --task eqtext --outcome succeeded Added support for --model=x 2>&1)
[[ $out == sent* ]] && grep -rqF '"[succeeded] Added support for --model=x"' "$F/state/runs/$KR/mail/new" &&
  ok "options: done keeps --model=x in its text when done takes no --model" || ng "options done text: $out"
GQ=$(fc init --grant "--force=ok to push" "grant words" 2>&1 | head -n1)
grep -qF '"--force=ok to push"' "$F/state/runs/$GQ/run.json" &&
  ok "options: init keeps a grant that starts with --force=, which init does not take" || ng "options space value: $GQ"
out=$(fc init --grant -- --x "goal" 2>&1) && ng "options: --grant took the lone -- as its value" ||
  { [[ $out == *"--grant needs a value"* ]] && ok "options: an option before a lone -- has no value; the text after it is not read" || ng "options grant --: $out"; }
# A word that starts with --name= for the command's own option is refused, since it may be the option or text.
fw "$KR" eqr none; echo working > "$F/status-eqr-x"; msgs() { cat "$F/state/runs/$KR/outbox/eqr/"*.md 2>/dev/null; }
runs=$(ls "$F/state/runs" | wc -l); bad=
for c in "init --model=claude=m goal" "init --grant=push goal" "reply --run $KR eqr --run=abc_is_the_id" "reply --run $KR eqr Use --run=$KR now" \
         "add --run $KR b3 text --deps=eqr" "add --run $KR b4 --spec-file=/nonexistent" "ask --run $KR --task eqr --task=other" \
         "done --run $KR --task eqr --outcome succeeded --force=1"; do
  read -ra w <<<"$c"; out=$(fc "${w[@]}" 2>&1) && bad="$bad [$c accepted]"
  o=${w[*]: -1}; [[ $c == *Use* ]] && o=--run=$KR; [[ $c == *goal ]] && o=${w[1]}; n=${o%%=*}
  [[ $out == *"may be $n or text; for the option, write $n "*". Text that starts with -- goes after a lone --, as in: horch ${w[0]} ... -- $o"* ]] || bad="$bad [$c: $out]"
done
[ -z "$bad" ] && [ "$(ls "$F/state/runs" | wc -l)" = "$runs" ] && [ -z "$(msgs)" ] && [ ! -e "$F/state/runs/$KR/tasks/b3.json" ] && [ ! -e "$F/state/runs/$KR/tasks/b4.json" ] &&
  ok "options: init, reply, add, ask and done refuse --name= for their own option, name both ways out, and act on nothing" || ng "options own=:$bad"
out=$(fc done --run "$KR" --task eqr --outcome succeeded --force=1 2>&1); [[ $out == *"write --force alone."* ]] &&
  ok "options: the refusal of a flag with = says to write the flag alone" || ng "options own flag=: $out"
fc reply --run "$KR" eqr -- "--run=abc is the id" >/dev/null 2>&1
[ "$(msgs)" = "--run=abc is the id" ] && ok "options: reply sends --run=abc is the id as typed after a lone --" || ng "options reply --: $(msgs)"
# A report forwarded to the machine that leads the run keeps text after a lone --, even --force.
X=$(mktemp -d); mkdir -p "$X/bin" "$X/state/remote/runs"; echo "leadhost /opt/horch" > "$X/state/remote/runs/r-far"
printf '#!/bin/sh\nprintf "%%s\\n" "$@" > "%s/ssh-args"\n' "$X" > "$X/bin/ssh"; chmod +x "$X/bin/ssh"
HORCH_STATE=$X/state PATH="$X/bin:$PATH" "$HORCH" done --run r-far --task t --outcome succeeded -- --force >/dev/null 2>&1
tail -n 1 "$X/ssh-args" | grep -q -- "-- --force'*\$" &&
  ok "options: done forwarded to another machine keeps --force after a lone -- as its text" || ng "options forward: $(cat "$X/ssh-args" 2>/dev/null)"
HORCH_STATE=$X/state PATH="$X/bin:$PATH" "$HORCH" ask --run r-far --task t Note "--max=5 is it" --model=x >/dev/null 2>&1
tail -n 1 "$X/ssh-args" | grep -qF -- "--task t Note '\"'\"'--max=5 is it'\"'\"' --model=x'" &&
  ok "options: ask forwarded to another machine carries --max=5 is it and --model=x as typed" || ng "options forward text: $(cat "$X/ssh-args" 2>/dev/null)"
rm -rf "$X"
rm -rf "$F"

# Team layout: each worker's workspace is named for its repository and task and carries the team
# as tokens; a task can join another's checkout as a tab, and cleaning keeps that checkout until
# the tab is closed. Real git, built-in backend, stub herdr that logs every call.
J=$(mktemp -d); J=$(cd -P "$J" && pwd -P)
G init -q --bare "$J/origin.git"; G clone -q "$J/origin.git" "$J/web" 2>/dev/null
echo base >"$J/web/f"; G -C "$J/web" add f; G -C "$J/web" commit -qm base; G -C "$J/web" push -q origin main
G -C "$J/web" remote set-head origin --auto >/dev/null
cat > "$J/herdr" <<'SH'
#!/bin/sh
J=$(dirname "$0"); echo "$*" >> "$J/calls"
[ "$2" = report-metadata ] && [ -e "$J/refuse" ] && exit 1
case "$1 $2" in
  "worktree create") n=$(($(cat "$J/n" 2>/dev/null || echo 0) + 1)); echo $n > "$J/n"
    git -C "$4" worktree add -q "$J/wt-$n" "$6" || exit 1; printf '%s' "$J/wt-$n" > "$J/ws-w$n"
    printf '{"result":{"root_pane":{"pane_id":"w%s:p1","tab_id":"w%s:t1"},"workspace":{"workspace_id":"w%s"},"worktree":{"path":"%s/wt-%s"}}}\n' $n $n $n "$J" $n ;;
  "worktree remove") git -C "$J/web" worktree remove --force "$(cat "$J/ws-$4")" && rm "$J/ws-$4" ;;
  "workspace list") printf '{"result":{"workspaces":['; sep=
    for w in "$J"/ws-*; do [ -e "$w" ] || continue
      printf '%s{"workspace_id":"%s","label":"x","agent_status":"unknown","pane_count":1,"worktree":{"checkout_path":"%s","repo_root":"%s/web","is_linked_worktree":true}}' "$sep" "${w##*/ws-}" "$(cat "$w")" "$J"; sep=,
    done; printf ']}}\n' ;;
  "pane get") printf '{"result":{"pane":{"pane_id":"%s","tab_id":"%s","workspace_id":"%s"}}}\n' "$3" "${3%:p*}:t${3##*:p}" "${3%%:*}" ;;
  "tab create") ws=$4; [ -e "$J/ws-$ws" ] || exit 1; k=$(($(cat "$J/k" 2>/dev/null || echo 1) + 1)); echo $k > "$J/k"
    touch "$J/tab-$ws:t$k"; printf '{"result":{"root_pane":{"pane_id":"%s:p%s"},"tab":{"tab_id":"%s:t%s"}}}\n' "$ws" $k "$ws" $k ;;
  "tab close") rm "$J/tab-$3" 2>/dev/null || { echo '{"error":{"code":"tab_not_found"}}'; exit 1; } ;;
  "agent get") printf '{"result":{"agent":{"agent_status":"idle","agent":"codex"}}}\n' ;;
  "agent list") echo '{"result":{"agents":[]}}' ;;
  "agent start"|"agent wait"|"agent prompt"|"workspace rename"|"tab rename"|"workspace report-metadata"|"pane report-metadata") ;;
  *) exit 1 ;;
esac
SH
chmod +x "$J/herdr"
# Sidebar reports go out without waiting for herdr: wait a moment for the call to be logged.
called() { for _ in 1 2 3 4 5 6 7 8 9 10; do grep -q "$1" "$J/calls" && return 0; sleep 0.2; done; return 1; }
jh() { HORCH_STATE=$J/state HERDR_BIN_PATH=$J/herdr HERDR_PANE_ID=${PANE:-j:lead} "$HORCH" "$@" 2>&1; }
JR=$(HORCH_STATE=$J/state HERDR_BIN_PATH=$J/herdr HERDR_PANE_ID=j:lead "$HORCH" init "team" 2>/dev/null); JD=$J/state/runs/$JR
for t in form review other; do jh add --run "$JR" $t "x" >/dev/null; done
jh start --run "$JR" form --repo "$J/web" >/dev/null
grep -qx "workspace rename w1 web · form" "$J/calls" && grep -qx "tab rename w1:t1 form" "$J/calls" &&
  called "^workspace report-metadata w1 --source horch --token run=$JR --token team[1-6]=worker form --token task=running --seq [0-9]*$" &&
  called "^pane report-metadata w1:p1 --source horch --token team[1-6]=worker form --token task=running --token repo=web --seq " &&
  ok "names: a worker's workspace reads <repo> · <task>, its tab the task, and carries the run, its name in its slot and its status" || ng "names: $(cat "$J/calls")"
called "^pane report-metadata j:lead --source horch --token team[1-6]=director --seq " && called "^workspace report-metadata j --source horch --token team[1-6]=director --seq " &&
  ok "sidebar: the root lead's pane and workspace carry the director in its slot" || ng "sidebar lead: $(cat "$J/calls")"
called "^pane report-metadata w1:p1 .*--token repo=web --seq " && ! grep -q "^pane report-metadata j:lead .*repo=" "$J/calls" &&
  ! grep -q "^workspace report-metadata .*repo=" "$J/calls" &&
  ok "sidebar: a worker's pane names its repository, the director's pane and the workspaces do not" || ng "sidebar repo: $(cat "$J/calls")"
out=$(jh start --run "$JR" review --join form --agent claude)
called "^pane report-metadata w1:p2 --source horch --token team[1-6]=worker review --token task=running --token repo=web --seq " &&
  ! grep -q "^workspace report-metadata w1 .*team[1-6]=worker review" "$J/calls" &&
  ok "sidebar: a joined worker reports on its own pane, naming its owner's repository, and leaves the workspace to its owner" || ng "sidebar joined: $(cat "$J/calls")"
grep -qx "tab create --workspace w1 --cwd $J/wt-1 --label review --no-focus" "$J/calls" && [ -e "$J/tab-w1:t2" ] &&
  [ "$(ls "$J" | grep -c '^ws-')" = 1 ] && grep -q '"joined": "form"' "$JD/tasks/review.json" &&
  ok "join: a task joins another's checkout as a tab labeled with its id, with no worktree of its own" || ng "join: $out / $(cat "$J/calls")"
grep -q "You work in the checkout of task form ($J/wt-1, branch horch/form-" "$J/calls" && grep -q "Do not commit, switch branches" "$J/calls" &&
  ok "join: the preamble says the checkout is someone else's" || ng "join preamble: $(cat "$J/calls")"
bad=
jh start --run "$JR" other --join nope | grep -q "no task 'nope'" || bad="$bad missing"
jh start --run "$JR" other --join review | grep -q "works in form's checkout itself; join form" || bad="$bad joined"
jh start --run "$JR" other --join form --repo "$J/web" | grep -q "takes no --repo" || bad="$bad repo"
[ -z "$bad" ] && [ "$(status "$JD/tasks/other.json")" = ready ] && ok "join: refused for a missing task, a joined one, or with --repo" || ng "join refusals:$bad"
out=$(jh tree --run "$JR")
printf '%s\n' "$out" | grep -A1 ' form ' | tail -n 1 | grep -q '^│  └─ ● review .*in form.s checkout' &&
  ok "tree: a joined task is drawn under the task whose checkout it shares" || ng "tree joined: $out"
jh done --run "$JR" --task form --outcome succeeded "x" >/dev/null
called "^workspace report-metadata w1 --source horch --token run=$JR --token team[1-6]=worker form --token task=completed --seq " &&
  called "^pane report-metadata w1:p1 --source horch --token team[1-6]=worker form --token task=completed --token repo=web --seq " &&
  ok "sidebar: a status change reaches the worker's workspace and pane" || ng "sidebar status: $(cat "$J/calls")"
out=$(jh check --run "$JR")
[[ $out == *"form: kept: review still work(s) in $J/wt-1"* ]] && [ -d "$J/wt-1" ] &&
  ok "join: the owner's checkout stays while a joined task is open" || ng "join owner kept: $out"
out=$(jh clean --run "$JR" form --force)
[[ $out == *"form: review still work(s) in $J/wt-1"* ]] && [ -d "$J/wt-1" ] && [ -e "$J/tab-w1:t2" ] && ! grep -qx "tab close w1:t1" "$J/calls" &&
  ok "join: --force on the owner is refused while a task recorded as joined works in its checkout" || ng "join owner forced: $out"
jh done --run "$JR" --task review --outcome succeeded "x" >/dev/null; out=$(jh check --run "$JR")
[[ $out == *"review: cleaned: closed its tab in form's checkout"* ]] && [ ! -e "$J/tab-w1:t2" ] && [ -d "$J/wt-1" ] &&
  grep -qx "tab close w1:t2" "$J/calls" && ok "join: cleaning a joined task closes only its tab" || ng "join clean: $out"
# A checkout horch no longer counts as the owner's (clean --force forgot it) cannot be joined either.
python3 - "$JD/tasks/form.json" <<'PY'
import json, sys
p = sys.argv[1]; d = json.load(open(p)); d["attempts"][-1]["cleaned"] = "-"; json.dump(d, open(p, "w"), indent=2)
PY
out=$(jh start --run "$JR" other --join form)
[[ $out == *"task 'form' has no live checkout to join"* ]] && [ -d "$J/wt-1" ] && ok "join: refused for a checkout cleaning has let go" || ng "join forgotten: $out"
python3 - "$JD/tasks/form.json" <<'PY'
import json, sys
p = sys.argv[1]; d = json.load(open(p)); del d["attempts"][-1]["cleaned"]; json.dump(d, open(p, "w"), indent=2)
PY
jh clean --run "$JR" form >/dev/null
out=$(jh start --run "$JR" other --join form)
[[ $out == *"task 'form' has no live checkout to join"* ]] && [ ! -d "$J/wt-1" ] && ok "join: refused once the owner's checkout is gone" || ng "join gone: $out"
# Reports of an owner and its joined task read in one check clean both, the joined one first.
for t in p-owner q-guest; do jh add --run "$JR" $t "x" >/dev/null; done
jh start --run "$JR" p-owner --repo "$J/web" >/dev/null; jh start --run "$JR" q-guest --join p-owner >/dev/null
for t in p-owner q-guest; do jh done --run "$JR" --task $t --outcome succeeded "x" >/dev/null; done
out=$(jh check --run "$JR")
[[ $out == *"q-guest: cleaned: closed its tab"*"p-owner: cleaned: removed"* ]] &&
  ok "check: a joined task's report is accepted before its owner's, so both are cleaned" || ng "check joined order: $out"
# close cleans joined tasks before the checkout they work in, whichever order the tasks sort in,
# and the owner's branch is the owner's in the audit.
for t in m-owner a-guest z-guest; do jh add --run "$JR" $t "x" >/dev/null; done
jh start --run "$JR" m-owner --repo "$J/web" >/dev/null; echo w > "$J/wt-3/w"; G -C "$J/wt-3" add w; G -C "$J/wt-3" commit -qm work
for t in a-guest z-guest; do jh start --run "$JR" $t --join m-owner >/dev/null; done
for t in m-owner a-guest z-guest; do jh done --run "$JR" --task $t --outcome succeeded "x" >/dev/null; done
jh check --run "$JR" --keep-worktrees >/dev/null; jh cancel --run "$JR" other >/dev/null
out=$(jh close --run "$JR")
called "^pane report-metadata j:lead --source horch --clear-token team[1-6] --seq " && called "^workspace report-metadata j --source horch --clear-token team[1-6] --seq " &&
  ok "sidebar: closing a root run takes the lead's token off its pane and workspace" || ng "sidebar close: $(cat "$J/calls")"
[[ $out == *"a-guest: closed its tab"*"m-owner: removed $J/wt-3"* && $out == *"z-guest: closed its tab"*"m-owner: removed"* ]] &&
  [[ $out == *"branch horch/m-owner-"*"($JR/m-owner on "* && $out == *"left 1:"* ]] &&
  ok "close: joined tasks' tabs go before the checkout they share; its branch stays the owner's" || ng "close joined: $out"
# A sub-team's workspaces carry the task that leads it.
JR2=$(HORCH_STATE=$J/state HERDR_PANE_ID=j:lead "$HORCH" init "team two" 2>/dev/null)
jh add --run "$JR2" lead1 "x" >/dev/null; setst "$J/state/runs/$JR2/tasks/lead1.json" running
JC=$(HORCH_STATE=$J/state HERDR_PANE_ID=j:lead1 "$HORCH" init --parent "$JR2" --task lead1 "sub" 2>/dev/null)
PANE=j:lead1 jh add --run "$JC" s1 "x" >/dev/null; PANE=j:lead1 jh start --run "$JC" s1 --repo "$J/web" >/dev/null
called "^workspace report-metadata w4 --source horch --token run=$JC --token lead=lead1 --token team[1-6]=worker lead1 > s1 --token task=running --seq " &&
  called "^pane report-metadata w4:p1 --source horch --token team[1-6]=worker lead1 > s1 --token task=running --token repo=web --seq " &&
  ok "names: a sub-team's worker carries its run, the task that leads it, and its name under that task in the root's slot" || ng "names sub-team: $(tail -n 5 "$J/calls")"
grep -q "^pane report-metadata j:lead1 .*team[1-6]=director" "$J/calls" && ng "sidebar: a manager was reported as the director" || ok "sidebar: a manager is not reported as the director"
# A worker that leads a sub-run is a manager from then on: while it waits on its lead, and after it
# reports. The task token says how the work stands, so managing reads running.
jh add --run "$JR2" boss "x" >/dev/null; jh start --run "$JR2" boss --repo "$J/web" >/dev/null
called "^pane report-metadata w5:p1 --source horch --token team[1-6]=worker boss --token task=running --token repo=web --seq " &&
  ok "roles: a worker reports as a worker" || ng "roles worker: $(tail -n 5 "$J/calls")"
JB=$(HORCH_STATE=$J/state HERDR_BIN_PATH=$J/herdr HERDR_PANE_ID=w5:p1 "$HORCH" init --parent "$JR2" --task boss "sub" 2>/dev/null)
[ "$(status "$J/state/runs/$JR2/tasks/boss.json")" = managing ] &&
  called "^workspace report-metadata w5 --source horch --token run=$JR2 --token team[1-6]=manager boss --token task=running --seq " &&
  called "^pane report-metadata w5:p1 --source horch --token team[1-6]=manager boss --token task=running --token repo=web --seq " &&
  ! grep -q "task=managing" "$J/calls" &&
  ok "roles: a worker becomes a manager when it leads a sub-run, and managing is reported as running" || ng "roles manager: $(tail -n 5 "$J/calls")"
# A sub-run refused for depth leaves the task running with no child, and the sidebar's manager
# mark as it was set: the mark is sticky for the attempt.
refused() { # <task file> <what>
  python3 - "$1" <<'PY' && ok "roles: a refused $2 leaves the task running with no child, as origin/main does, and a manager" || ng "roles refused $2: $(cat "$1")"
import json, sys
t = json.load(open(sys.argv[1]))
sys.exit(not (t["status"] == "running" and t.get("child") is None and t["attempts"][-1].get("manages")))
PY
}
kept() { # <task file> <what>: a second sub-run is refused before anything changes
  grep -q '^  "status": "managing",$' "$1" && grep -q '^  "child": ".*:r' "$1" &&
    ok "roles: a refused $2 leaves the task managing its first" || ng "roles refused $2: $(cat "$1")"
}
HORCH_STATE=$J/state HERDR_BIN_PATH=$J/herdr HERDR_PANE_ID=w5:p1 HORCH_MAX_DEPTH=0 "$HORCH" init --parent "$JR2" --task boss "too deep" >/dev/null 2>&1 &&
  ng "roles refused second sub-run: init went through"
kept "$J/state/runs/$JR2/tasks/boss.json" "second sub-run"
: > "$J/calls"; jh _status "" w5:p1 working >/dev/null
called "^pane report-metadata w5:p1 --source horch --token team[1-6]=manager boss --token task=running --token repo=web --seq " &&
  ! grep -q "=worker boss" "$J/calls" &&
  ok "roles: a manager refused a second sub-run is still reported as a manager" || ng "roles refused second sub-run token: $(cat "$J/calls")"
PANE=w5:p1 jh ask --run "$JR2" --task boss "q?" >/dev/null
called "^pane report-metadata w5:p1 --source horch --token team[1-6]=manager boss --token task=waiting --token repo=web --seq " &&
  ok "roles: a manager stays one while it waits on its lead" || ng "roles waiting: $(tail -n 5 "$J/calls")"
PANE=w5:p1 jh add --run "$JB" s2 "x" >/dev/null; PANE=w5:p1 jh start --run "$JB" s2 --repo "$J/web" >/dev/null
called "^pane report-metadata w6:p1 --source horch --token team[1-6]=worker boss > s2 --token task=running --token repo=web --seq " &&
  ok "roles: a manager's worker reports as a worker under it" || ng "roles sub-worker: $(tail -n 5 "$J/calls")"
jh reply --run "$JR2" boss "a" >/dev/null; PANE=w5:p1 jh cancel --run "$JB" s2 >/dev/null
PANE=w5:p1 jh done --run "$JR2" --task boss --outcome succeeded "x" >/dev/null
[ "$(status "$J/state/runs/$JR2/tasks/boss.json")" = completed ] &&
  called "^pane report-metadata w5:p1 --source horch --token team[1-6]=manager boss --token task=completed --token repo=web --seq " &&
  ok "roles: a manager stays one after it reports" || ng "roles done: $(tail -n 8 "$J/calls")"
# A worker whose only try to lead was refused shows as a manager for the rest of that attempt.
jh add --run "$JR2" tried "x" >/dev/null; jh start --run "$JR2" tried --repo "$J/web" >/dev/null; tw=w$(cat "$J/n")
HORCH_STATE=$J/state HERDR_BIN_PATH=$J/herdr HERDR_PANE_ID=$tw:p1 HORCH_MAX_DEPTH=0 "$HORCH" init --parent "$JR2" --task tried "too deep" >/dev/null 2>&1 &&
  ng "roles refused only sub-run: init went through"
refused "$J/state/runs/$JR2/tasks/tried.json" "only sub-run"
: > "$J/calls"; jh _status "" "$tw:p1" working >/dev/null
called "^pane report-metadata $tw:p1 --source horch --token team[1-6]=manager tried --token task=running --token repo=web --seq " &&
  ! grep -q "=worker tried" "$J/calls" &&
  ok "roles: a worker whose only sub-run was refused is reported as a manager" || ng "roles refused only sub-run token: $(cat "$J/calls")"
# A manager from before the upgrade: horch 0.6.0 recorded the sub-run only on the task, and no
# slot. Filled in at the next hook event, it is a manager while it waits on its lead.
JR5=$(HORCH_STATE=$J/state HERDR_BIN_PATH=$J/herdr HERDR_PANE_ID=j:lead "$HORCH" init "older manager" 2>/dev/null)
for t in oldboss stale; do jh add --run "$JR5" $t "x" >/dev/null; done
jh start --run "$JR5" oldboss --repo "$J/web" >/dev/null; ob=w$(cat "$J/n")
HORCH_STATE=$J/state HERDR_BIN_PATH=$J/herdr HERDR_PANE_ID=$ob:p1 "$HORCH" init --parent "$JR5" --task oldboss "sub" >/dev/null 2>&1
PANE=$ob:p1 jh ask --run "$JR5" --task oldboss "q?" >/dev/null
called "^workspace report-metadata $ob .*task=waiting" && called "^pane report-metadata $ob:p1 .*task=waiting"
python3 - "$J/state/runs/$JR5" "$(sed -n 's/^  "child": ".*:\(.*\)",*$/\1/p' "$J/state/runs/$JR5/tasks/oldboss.json")" <<'PY'
import json, sys, os
run, child = sys.argv[1], sys.argv[2]
for p in (run + "/run.json", os.path.dirname(run) + "/" + child + "/run.json"):
    d = json.load(open(p)); [d.pop(k, None) for k in ("slot", "team", "lead_workspace")]; json.dump(d, open(p, "w"), indent=2)
p = run + "/tasks/oldboss.json"; d = json.load(open(p)); d["attempts"][-1].pop("manages", None); json.dump(d, open(p, "w"), indent=2)
PY
: > "$J/calls"; jh _status "" "$ob:p1" working >/dev/null
called "^pane report-metadata $ob:p1 --source horch --token team[1-6]=manager oldboss --token task=waiting --token repo=web --seq " &&
  ! grep -q "=worker oldboss" "$J/calls" &&
  ok "roles: a manager from before the upgrade stays one while it waits" || ng "roles older manager: $(cat "$J/calls")"
# A manager in origin/main's state, with no slot and no manager mark, that this build's first
# command refuses a second sub-run, stays a manager.
JR6=$(HORCH_STATE=$J/state HERDR_BIN_PATH=$J/herdr HERDR_PANE_ID=j:lead "$HORCH" init "origin/main manager" 2>/dev/null)
jh add --run "$JR6" mboss "x" >/dev/null; jh start --run "$JR6" mboss --repo "$J/web" >/dev/null; mb=w$(cat "$J/n")
HORCH_STATE=$J/state HERDR_BIN_PATH=$J/herdr HERDR_PANE_ID=$mb:p1 "$HORCH" init --parent "$JR6" --task mboss "sub" >/dev/null 2>&1
python3 - "$J/state/runs/$JR6" "$(sed -n 's/^  "child": ".*:\(.*\)",*$/\1/p' "$J/state/runs/$JR6/tasks/mboss.json")" <<'PY'
import json, sys, os
run, child = sys.argv[1], sys.argv[2]
for p in (run + "/run.json", os.path.dirname(run) + "/" + child + "/run.json"):
    d = json.load(open(p)); [d.pop(k, None) for k in ("slot", "team", "lead_workspace")]; json.dump(d, open(p, "w"), indent=2)
p = run + "/tasks/mboss.json"; d = json.load(open(p)); d["attempts"][-1].pop("manages", None); json.dump(d, open(p, "w"), indent=2)
PY
HORCH_STATE=$J/state HERDR_BIN_PATH=$J/herdr HERDR_PANE_ID=$mb:p1 HORCH_MAX_DEPTH=0 "$HORCH" init --parent "$JR6" --task mboss "too deep" >/dev/null 2>&1 &&
  ng "roles refused origin/main manager: init went through"
kept "$J/state/runs/$JR6/tasks/mboss.json" "second sub-run of a manager from origin/main"
: > "$J/calls"; jh _status "" "$mb:p1" working >/dev/null
called "^pane report-metadata $mb:p1 --source horch --token team[1-6]=manager mboss --token task=running --token repo=web --seq " &&
  ! grep -q "=worker mboss" "$J/calls" &&
  ok "roles: a manager from origin/main refused a second sub-run is still reported as a manager" || ng "roles refused origin/main manager token: $(cat "$J/calls")"
# A status report herdr refused is put right by the next hook event of the worker's pane.
jh start --run "$JR5" stale --repo "$J/web" >/dev/null; sw=w$(cat "$J/n")
touch "$J/refuse"; PANE=$sw:p1 jh ask --run "$JR5" --task stale "q?" >/dev/null
called "^workspace report-metadata $sw .*task=waiting" && called "^pane report-metadata $sw:p1 .*task=waiting"
rm "$J/refuse"; : > "$J/calls"; jh _status "" "$sw:p1" working >/dev/null
called "^pane report-metadata $sw:p1 --source horch --token team[1-6]=worker stale --token task=waiting --token repo=web --seq " &&
  called "^workspace report-metadata $sw --source horch --token run=$JR5 --token team[1-6]=worker stale --token task=waiting --seq " &&
  ok "sidebar: a refused status report is sent again at the pane's next hook event" || ng "sidebar refused status: $(cat "$J/calls")"
# A sub-run whose root's slot is out of reach has no team token, and its worker still reports the rest.
jh add --run "$JR5" far "x" >/dev/null; jh start --run "$JR5" far --repo "$J/web" >/dev/null; fw=w$(cat "$J/n")
JF=$(HORCH_STATE=$J/state HERDR_BIN_PATH=$J/herdr HERDR_PANE_ID=$fw:p1 "$HORCH" init --parent "$JR5" --task far "sub" 2>/dev/null)
python3 - "$J/state/runs/$JF/run.json" <<'PY'
import json, sys
p = sys.argv[1]; d = json.load(open(p))
d.pop("slot"); d.pop("team"); d["parent"]["run"] = "r-on-another-machine"; json.dump(d, open(p, "w"), indent=2)
PY
PANE=$fw:p1 jh add --run "$JF" leaf "x" >/dev/null; : > "$J/calls"; PANE=$fw:p1 jh start --run "$JF" leaf --repo "$J/web" >/dev/null; lw=w$(cat "$J/n")
called "^workspace report-metadata $lw --source horch --token run=$JF --token lead=far --token task=running --seq " &&
  called "^pane report-metadata $lw:p1 --source horch --token task=running --token repo=web --seq " && ! grep -q "team[1-6]=" "$J/calls" &&
  ok "sidebar: a worker of a sub-run without a slot reports all its tokens but the team" || ng "sidebar slotless: $(cat "$J/calls")"

# The sidebar's lookups and the director's token, against a herdr that is slow, refuses, or has
# lost the director's pane.
K=$(mktemp -d)
cat > "$K/herdr" <<'SH'
#!/bin/sh
K=$(dirname "$0"); echo "$*" >> "$K/calls"
case "$1 $2" in
  "workspace list") [ -e "$K/slow" ] && sleep 5; echo '{"result":{"workspaces":[]}}' ;;
  "pane get") [ -e "$K/slow" ] && sleep 5; [ "$3" = "$(cat "$K/gone" 2>/dev/null)" ] && exit 1
    printf '{"result":{"pane":{"pane_id":"%s","workspace_id":"%s"}}}\n' "$3" "${3%%:*}" ;;
  *" report-metadata") [ -e "$K/refuse" ] && exit 1 ;;
esac
SH
chmod +x "$K/herdr"
kh() { HORCH_STATE=$K/state HERDR_BIN_PATH=$K/herdr HERDR_PANE_ID=${KP:-k:lead} "$HORCH" "$@" 2>/dev/null; }
kcalled() { for _ in 1 2 3 4 5 6 7 8 9 10; do grep -q "$1" "$K/calls" && return 0; sleep 0.2; done; return 1; }
ms() { python3 -c 'import time; print(int(time.time() * 1000))'; }
touch "$K/slow"; t0=$(ms); KR=$(kh init "slow herdr"); t1=$(ms); kh close --run "$KR" >/dev/null; t2=$(ms); rm "$K/slow"
[ $((t1 - t0)) -lt 1000 ] && [ $((t2 - t1)) -lt 1000 ] &&
  ok "sidebar: a herdr that hangs on the lookups holds up init and close half a second at most" || ng "sidebar slow lookups: init $((t1 - t0)) ms, close $((t2 - t1)) ms"
KR=$(kh init "pane goes"); echo k:lead > "$K/gone"; : > "$K/calls"; KP=k:other kh close --run "$KR" >/dev/null; rm "$K/gone"
kcalled "^workspace report-metadata k --source horch --clear-token team[1-6] --seq " &&
  ok "sidebar: close takes the director's token off its workspace after its pane is gone" || ng "sidebar pane gone: $(cat "$K/calls")"
KR=$(kh init "clear refused"); touch "$K/refuse"; kh close --run "$KR" >/dev/null
kcalled "^workspace report-metadata k .*--clear-token" && kcalled "^pane report-metadata k:lead .*--clear-token"
rm "$K/refuse"; : > "$K/calls"; kh close --run "$KR" >/dev/null
kcalled "^pane report-metadata k:lead --source horch --clear-token team[1-6] --seq " &&
  kcalled "^workspace report-metadata k --source horch --clear-token team[1-6] --seq " &&
  ok "sidebar: closing a closed run again clears the director's token herdr refused" || ng "sidebar refused clear: $(cat "$K/calls")"
# A director whose init did not learn its workspace learns it from its pane's next hook event, so
# close can clear it; the event names the workspace, so herdr is not asked.
touch "$K/slow"; KR=$(kh init "slow director"); rm "$K/slow"; : > "$K/calls"
HORCH_STATE=$K/state HERDR_BIN_PATH=$K/herdr HERDR_PLUGIN_EVENT_JSON='{"data":{"pane_id":"k:lead","workspace_id":"k","agent_status":"working"}}' "$HORCH" _hook
kcalled "^workspace report-metadata k --source horch --token team[1-6]=director --seq " && ! grep -q "^pane get" "$K/calls" &&
  grep -q '"lead_workspace": "k"' "$K/state/runs/$KR/run.json" &&
  ok "sidebar: a director's workspace that init missed is learned from its pane's next hook event" || ng "sidebar learn workspace: $(cat "$K/calls")"
: > "$K/calls"; kh close --run "$KR" >/dev/null
kcalled "^workspace report-metadata k --source horch --clear-token team[1-6] --seq " &&
  ok "sidebar: close clears the workspace a hook event taught it" || ng "sidebar learned close: $(cat "$K/calls")"
# Filling in several older runs at one hook event waits for a hanging herdr once, not once per run.
for i in 1 2 3; do KR=$(KP=k:old$i kh init "older $i"); python3 - "$K/state/runs/$KR/run.json" <<'PY'
import json, sys
p = sys.argv[1]; d = json.load(open(p)); d.pop("slot"); d.pop("lead_workspace", None); json.dump(d, open(p, "w"), indent=2)
PY
done
touch "$K/slow"; t0=$(ms); HORCH_STATE=$K/state HERDR_BIN_PATH=$K/herdr "$HORCH" _status "" k:nobody idle; t1=$(ms); rm "$K/slow"
[ $((t1 - t0)) -lt 1000 ] && [ "$(grep -l '"slot"' "$K"/state/runs/*/run.json | wc -l | tr -d ' ')" -ge 3 ] &&
  ok "sidebar: filling in three older runs waits for a hanging herdr half a second in all" || ng "sidebar older runs slow: $((t1 - t0)) ms"
rm -rf "$K"
# A checkout two tasks record is shared whatever their fields say: horch 0.5.0 rewrites a task file
# without the joined and tab fields, and the owner's checkout must survive that. The lead's way out.
drop() { python3 - "$@" <<'PY'
import json, sys
p = sys.argv[1]; d = json.load(open(p))
for a in d["attempts"]:
    for k in sys.argv[2:]: a.pop(k, None)
json.dump(d, open(p, "w"), indent=2)
PY
}
JR3=$(HORCH_STATE=$J/state HERDR_PANE_ID=j:lead "$HORCH" init "older writer" 2>/dev/null); JD3=$J/state/runs/$JR3
for t in own gst own2 tabless fl; do jh add --run "$JR3" $t "x" >/dev/null; done
jh start --run "$JR3" own --repo "$J/web" >/dev/null; ow=$J/wt-$(cat "$J/n")
jh start --run "$JR3" gst --join own >/dev/null; drop "$JD3/tasks/gst.json" joined tab
for t in gst own; do jh done --run "$JR3" --task $t --outcome succeeded "x" >/dev/null; done
out=$(jh check --run "$JR3")
[[ $out == *"gst: kept: own still work(s) in $ow"*"if this task joined it, "*"clean --run $JR3 gst --force closes only its tab"* && $out == *"own: kept: gst still work(s) in $ow"* ]] &&
  [ -d "$ow" ] && [ -n "$(G -C "$J/web" branch --list 'horch/own-*')" ] &&
  ok "join: without the record of a join, neither task removes the checkout they share" || ng "join unrecorded: $out"
[[ $(jh doctor) == *"$JR3/gst: worktree not cleaned"*"if this one did, "*"clean --run $JR3 gst --force"* ]] &&
  ok "doctor: names --force when two tasks hold one checkout" || ng "doctor held: $(jh doctor)"
out=$(jh clean --run "$JR3" gst --force); out2=$(jh clean --run "$JR3" own)
[[ $out == *"closed its tab in the shared checkout"* && $out2 == *"removed"* ]] && [ ! -d "$ow" ] &&
  ok "join: --force on the task that joined closes only its tab, then the owner cleans its checkout" || ng "join unrecorded force: $out / $out2"
# close's audit names the same way out, and the second close finishes the job.
JR4=$(HORCH_STATE=$J/state HERDR_PANE_ID=j:lead "$HORCH" init "older writer, closed" 2>/dev/null); JD4=$J/state/runs/$JR4
for t in own gst; do jh add --run "$JR4" $t "x" >/dev/null; done
jh start --run "$JR4" own --repo "$J/web" >/dev/null; ow=$J/wt-$(cat "$J/n")
jh start --run "$JR4" gst --join own >/dev/null; drop "$JD4/tasks/gst.json" joined tab
for t in gst own; do jh done --run "$JR4" --task $t --outcome succeeded "x" >/dev/null; done
out=$(jh check --run "$JR4")
[[ $out == *"next: "*"clean --run $JR4 "*" --force if that task joined the checkout it shares"* ]] &&
  ok "next: names --force when two tasks hold one checkout" || ng "next held: $out"
out=$(jh close --run "$JR4")
jh clean --run "$JR4" gst --force >/dev/null; out2=$(jh close --run "$JR4")
[[ $out == *"→ on the task that joined the checkout: "*"clean --run $JR4 "*" --force (closes only its tab)"* ]] && [[ $out2 == *"own: removed"* ]] && [ ! -d "$ow" ] &&
  ok "close: the audit names --force on the joined task when two tasks hold one checkout" || ng "close held: $out / $out2"
# A worktree that appeared in the repository during the run, such as a worker's subagent's, is
# listed by close and left alone; one that was there before the run's first start is not listed.
G -C "$J/web" worktree add -q "$J/before-run" -b before-run
JR5=$(HORCH_STATE=$J/state HERDR_PANE_ID=j:lead "$HORCH" init "appeared" 2>/dev/null)
jh add --run "$JR5" t1 "Read $J/nope/worker.md and \`$J/web\`. Then \"$J/web\". (see $J/web). Call GET /api/users, then GET /usr/horch-route/42. \
Read $J/nope/worker.md again, then ~/web and ~/nope/home.md." >/dev/null
out=$(HOME=$J jh start --run "$JR5" t1 --repo "$J/web")
notes=$(grep '^note: the spec names' <<<"$out")
lacks="which this machine does not have; the worker cannot read it"
[[ $notes == "note: the spec names $J/nope/worker.md, $lacks"$'\n'"note: the spec names ~/nope/home.md, $lacks" ]] &&
  ok "start: notes each path the worker's machine lacks once, under / or ~/, not one in quotes or brackets before a period, nor a route after an HTTP method" || ng "start missing path: $out"
G -C "$J/web" worktree add -q "$J/sub-made" -b sub/made
jh done --run "$JR5" --task t1 --outcome succeeded "x" >/dev/null; jh check --run "$JR5" >/dev/null; out=$(jh close --run "$JR5")
[[ $out == *"appeared during the run, not made by horch"*"$J/sub-made (branch sub/made) of $J/web"* && $out != *before-run* ]] && [ -d "$J/sub-made" ] &&
  ok "close: lists worktrees that appeared during the run and leaves them" || ng "close appeared: $out"
G -C "$J/web" worktree remove "$J/sub-made"; G -C "$J/web" worktree remove "$J/before-run"
jh start --run "$JR3" own2 --repo "$J/web" >/dev/null; ow=$J/wt-$(cat "$J/n")
jh start --run "$JR3" tabless --join own2 >/dev/null; drop "$JD3/tasks/tabless.json" tab
jh done --run "$JR3" --task tabless --outcome succeeded "x" >/dev/null; out=$(jh check --run "$JR3")
[[ $out == *"tabless: cleaned: closed its tab in own2's checkout"* ]] && [ -d "$ow" ] &&
  ok "join: a joined task whose tab was not recorded closes the tab of its pane, never the checkout" || ng "join tabless: $out"
jh start --run "$JR3" fl --join own2 >/dev/null; jh done --run "$JR3" --task fl --outcome failed "x" >/dev/null
out=$(jh check --run "$JR3")
[[ $out == *"fl: failed;"*"retry with "*"start --run $JR3 fl --join own2,"* ]] &&
  ok "join: the failed report of a joined task suggests a retry with --join" || ng "join failed hint: $out"
rm -rf "$J"

# close removes the notes that route a run's commands from a worker machine, and says so when it cannot.
N=$(mktemp -d); mkdir -p "$N/rh"
cat > "$N/ssh" <<'SH'
#!/bin/sh
N=$(dirname "$0"); [ -e "$N/down" ] && exit 255
HOME="$N/rh" exec /bin/sh -c "$6"
SH
printf '#!/bin/sh\ncase "$3" in new) echo "pane: n:r" ;; rm) echo removed ;; esac\n' > "$N/wtcmd"
printf '#!/bin/sh\nexit 1\n' > "$N/herdr"; chmod +x "$N/ssh" "$N/wtcmd" "$N/herdr"
nr() { PATH="$N:$PATH" HORCH_STATE=$N/state HERDR_BIN_PATH=$N/herdr HORCH_WORKTREE_CMD=$N/wtcmd HERDR_PANE_ID=n:lead "$HORCH" "$@" 2>&1; }
for k in up down; do
  NR=$(nr init "remote notes $k" | head -n 1); nr add --run "$NR" w "x" >/dev/null
  nr start --run "$NR" w --repo /fixture --machine fx >/dev/null
  [ -e "$N/rh/.local/state/horch/remote/runs/$NR" ] && [ -e "$N/rh/.local/state/horch/remote/panes/n_r" ] || ng "remote notes $k: start wrote none"
  setst "$N/state/runs/$NR/tasks/w.json" completed
  [ $k = down ] && touch "$N/down"
  out=$(nr close --run "$NR" --json)
  if [ $k = up ]; then
    [ ! -e "$N/rh/.local/state/horch/remote/runs/$NR" ] && [ ! -e "$N/rh/.local/state/horch/remote/panes/n_r" ] &&
      ok "close: removes the run's notes on the worker machine" || ng "remote notes: $out / $(find "$N/rh" -type f)"
  else
    printf '%s' "$out" | python3 -c 'import json,sys; v=json.load(sys.stdin); sys.exit(0 if any(l["what"]=="run" and l["why"]=="unreachable" and l["host"]=="fx" for l in v["left"]) and all(l["why"] in ("unreachable","unknown") for l in v["left"]) else 1)' &&
      ok "close: a machine that does not answer is listed as unreachable, never as clean" || ng "remote notes down: $out"
  fi
done
rm -rf "$N"

# next: every command ends with the step the run's state calls for, and tree --json carries the same.
N=$(mktemp -d); printf '#!/bin/sh\necho "pane: n:w"\n' > $N/wtcmd; chmod +x $N/wtcmd
nx() { HORCH_STATE=$N/state HERDR_PANE_ID=${PANE:-n:lead} HORCH_WORKTREE_CMD=$N/wtcmd "$HORCH" "$@" 2>&1; }
last() { printf '%s\n' "$1" | tail -n 1; }
NR=$(HORCH_STATE=$N/state HERDR_PANE_ID=n:lead "$HORCH" init --grant "push branches" --grant "open PRs" "next lines" 2>$N/init.err); ND=$N/state/runs/$NR
[[ $(tail -n 1 $N/init.err) == "next: "*"add --run $NR <id> \"<spec>\"" ]] && grep -q '^tools: hwt .*; hacc ' $N/init.err &&
  ok "next: init names the companion tools and says to add a task" || ng "next init: $(cat $N/init.err)"
out=$(nx add --run $NR a "spec a")
[[ $(last "$out") == "next: "*"start --run $NR a --repo <path>" ]] && ok "next: add says to start the ready task" || ng "next add: $out"
nx add --run $NR b --deps a "spec b" >/dev/null
out=$(nx start --run $NR a --repo /fixture)
[[ $(last "$out") == "next: end your turn; horch wakes you when a worker writes, by typing into this pane, so do not sleep, wait or poll" ]] && ok "next: start with nothing else ready says to end the turn" || ng "next start: $out"
out=$(nx ask --run $NR --task a "which way?")
[[ $out == *$'\n'"next: end your turn; the answer arrives in this pane" ]] && ok "next: ask tells the worker to end its turn" || ng "next ask: $out"
out=$(nx ls --run $NR)
[[ $(last "$out") == "next: "*"check --run $NR" ]] && ok "next: unread mail comes first" || ng "next ls: $out"
printf '%s' "$(nx tree --run $NR --json)" | python3 -c 'import json,sys; v=json.load(sys.stdin); sys.exit(0 if "next: "+v["next"]==sys.argv[1] else 1)' "$(last "$out")" &&
  ok "next: tree --json carries the same next as the commands" || ng "next tree json: $(nx tree --run $NR --json)"
out=$(nx check --run $NR)
[[ $(last "$out") == "next: "*"reply --run $NR a \"<answer>\""*"(a asked "*" ago)" ]] && ok "next: a read question is answered next" || ng "next check: $out"
out=$(nx reply --run $NR a "this way")
[[ $(last "$out") == "next: end your turn; horch wakes you when a worker writes, by typing into this pane, so do not sleep, wait or poll" ]] && ok "next: once answered, wait for the worker" || ng "next reply: $out"
nx done --run $NR --task a --outcome failed "could not" >/dev/null   # refused: the preamble and reply are still queued
out=$(nx done --run $NR --task a --outcome failed "could not")
[[ $(last "$out") == "next: end your turn" ]] && ok "next: done tells the worker to end its turn" || ng "next done: $out"
out=$(nx check --run $NR)
[[ $(last "$out") == "next: "*"read --run $NR a, then retry with "*"start --run $NR a --repo /fixture or discard with "*"clean --run $NR a" ]] &&
  ok "next: a failed worker kept for the lead, with the repository it used" || ng "next failed: $out"
out=$(nx clean --run $NR a)
[[ $(last "$out") == "next: "*"start --run $NR a --repo /fixture to retry what b waits on, or "*"cancel --run $NR b" ]] &&
  ok "next: a task waiting on a failed one says retry or cancel" || ng "next stuck dep: $out"
jset $ND/tasks/a.json failures 3; out=$(nx ls --run $NR)
[[ $(last "$out") == "next: "*"start --run $NR a --repo /fixture --force to retry what b waits on"* ]] &&
  ok "next: retrying a dependency at the breaker says --force" || ng "next stuck dep breaker: $out"
out=$(nx cancel --run $NR b)
[[ $(last "$out") == "next: "*"close --run $NR" ]] && ok "next: a settled, clean run says close" || ng "next close: $out"

# Grants: recorded at init, shown by tree, put in every preamble, inherited by sub-runs.
grep -q "The run's grants, what the human allowed every worker without asking again: push branches; open PRs." $ND/outbox/a/0-preamble.md 2>/dev/null ||
  grep -rq "push branches; open PRs" $ND/delivered/a 2>/dev/null
[ $? = 0 ] && ok "grants: in the worker's preamble" || ng "grants preamble: $(ls -R $ND/outbox $ND/delivered 2>&1)"
pre=$(cat $ND/outbox/a/0-preamble.md $ND/delivered/a/* 2>/dev/null)
[[ $pre == *"ask your human partner means ask your coordinator"* && $pre == *"ways to finish"*"is answered by done"* && $pre == *"Remove any worktree your own subagents made before done"* &&
   $pre == *"only as far as your spec or these grants allow."*"What they do not allow is your coordinator's."* && $pre != *"merging, pushing"* ]] &&
  ok "preamble: says what a skill's human partner and finishing menu mean in a run, and that the grants say what a worker may land" || ng "preamble skills: $pre"
out=$(nx tree --run $NR)
[[ $out == *"grants: push branches; open PRs"* ]] && nx tree --run $NR --json | js 'v["grants"]==["push branches","open PRs"]' &&
  ok "grants: tree shows them" || ng "grants tree: $out"
nx add --run $NR c "spec c" >/dev/null; setst $ND/tasks/c.json running
out=$(PANE=n:sub nx init --parent $NR --task c --grant "deploy" "sub")
[[ $out == *"inherits its grants"* ]] && [ "$(status $ND/tasks/c.json)" = running ] && ok "grants: a sub-run cannot add its own" || ng "grants sub refuse: $out"
NC=$(HORCH_STATE=$N/state HERDR_PANE_ID=n:sub "$HORCH" init --parent $NR --task c "sub" 2>/dev/null)
python3 -c 'import json,sys; sys.exit(0 if json.load(open(sys.argv[1]))["grants"]==["push branches","open PRs"] else 1)' $N/state/runs/$NC/run.json &&
  ok "grants: a sub-run inherits the run's grants" || ng "grants inherit: $(cat $N/state/runs/$NC/run.json)"
PANE=n:sub nx add --run $NC s "x" >/dev/null; setst $N/state/runs/$NC/tasks/s.json completed
out=$(PANE=n:sub nx ls --run $NC)
[[ $(last "$out") == "next: "*"done --run $NR --task c --outcome succeeded \"<summary>\""* ]] && ok "next: a settled sub-run says to report up" || ng "next sub done: $out"
PANE=n:sub nx add --run $NC s2 "x" >/dev/null; setst $N/state/runs/$NC/tasks/s2.json failed
out=$(PANE=n:sub nx ls --run $NC)
[[ $(last "$out") == "next: "*"done --run $NR --task c --outcome failed \"<why>\", or --outcome succeeded"*"(every sub-task settled; s2 failed)" ]] &&
  ok "next: a sub-run with a failed sub-task does not claim success" || ng "next sub done failed: $out"
# A dialog: the advice acts on it, and once herdr reports the worker past it, next moves on.
DR=$(HORCH_STATE=$N/state HERDR_PANE_ID=n:dlg "$HORCH" init "dialog" 2>/dev/null); DD=$N/state/runs/$DR
PANE=n:dlg nx add --run $DR d "x" >/dev/null; setst $DD/tasks/d.json running; jset $DD/tasks/d.json blocked_notified true
jset $DD/tasks/d.json attempts '[{"n":1,"agent":"d-x","kind":"codex","machine":"","pane":"n:d","repo":"r","branch":"b","started":"-"}]'
out=$(PANE=n:dlg nx tree --run $DR)
[[ $(last "$out") == "next: "*"read --run $DR d, then have the human answer its dialog"* ]] && ok "next: a dialog says read it, not tree again" || ng "next dialog: $out"
HORCH_STATE=$N/state "$HORCH" _status "" n:d idle
out=$(PANE=n:dlg nx tree --run $DR)
[[ $(last "$out") == "next: end your turn; horch wakes you when a worker writes, by typing into this pane, so do not sleep, wait or poll" ]] && ok "next: a dialog herdr no longer reports is dropped" || ng "next stale dialog: $out"
rm -rf $N

# preflight: what a run will need from a person, read without changing anything.
P=$(mktemp -d); mkdir -p $P/home/.codex $P/bin
for r in plain fresh approved; do git init -q $P/$r; done
PLAIN=$(cd -P $P/plain && pwd -P); FRESH=$(cd -P $P/fresh && pwd -P); APPROVED=$(cd -P $P/approved && pwd -P)
printf '[projects."%s"]\ntrust_level = "trusted"\n[projects."%s"]\ntrust_level = "trusted"\n' "$PLAIN" "$APPROVED" > $P/home/.codex/config.toml
hash=$(python3 -c 'import hashlib,struct; s=b"make deps"; print(hashlib.sha256(struct.pack(">Q",len(s))+s+struct.pack(">Q",0)).hexdigest())')
cat > $P/bin/hwt <<SH
#!/bin/sh
echo "\$*" >> $P/hwt.log
review() { printf 'Repository: %s\nSetup script:\n%s\nArchive script:\n\nhwt: review the scripts above and rerun with --yes to approve\n' "\$1" "\$2" >&2; exit 1; }
case "\$*" in
  contract) echo "horch-backend 2" ;;
  "trust --list --json") printf '[{"hash":"$hash","identity":"id-approved"},{"hash":"$hash","identity":"id-other"}]\n' ;;
  "trust $P/plain") review id-plain "" ;;
  "trust $P/fresh") review id-fresh "make deps" ;;
  "trust $P/approved") review id-approved "make deps" ;;
  *) exit 2 ;;
esac
SH
chmod +x $P/bin/hwt
pf() { HOME=$P/home SHELL=/bin/sh PATH="$P/bin:/usr/bin:/bin" HORCH_WORKTREE_CMD= "$HORCH" preflight "$@" 2>&1; }
touch $P/before; out=$(pf --repo $P/plain --repo $P/fresh --repo $P/approved)
needs=$(printf '%s\n' "$out" | sed -n '/^needs you/,/^$/p'); ready=$(printf '%s\n' "$out" | sed -n '/^ready/,/^$/p')
[[ $needs == "needs you (4)"*"codex on this machine has not trusted $FRESH"*"hwt runs $P/fresh's setup scripts"*"models  which models may codex workers use"*"init --model codex=<model>"*"grants "* ]] &&
  ok "preflight: untrusted folder, unapproved setup, models and grants need the human" || ng "preflight needs: $out"
[[ $ready == *"codex on this machine trusts $PLAIN"*"$P/plain has no hwt setup scripts"*"codex on this machine trusts $APPROVED"*"approved $P/approved's current hwt setup scripts"*"hwt found (contract 2)"*"hacc not found"* ]] &&
  ok "preflight: what is ready, and the companion tools with what is lost without them" || ng "preflight ready: $out"
[[ $(last "$out") == "next: ask the human the 4 items under \"needs you\" in one message, then "*"init --grant"* ]] && ok "preflight: next says to ask once" || ng "preflight next: $out"
! grep -qv -e '^contract$' -e '^trust --list --json$' -e "^trust $P/[a-z]*$" $P/hwt.log && [ -z "$(find $P/home -newer $P/before)" ] &&
  ok "preflight: reads only" || ng "preflight wrote: $(cat $P/hwt.log; find $P/home -newer $P/before)"
out=$(HOME=$P/home SHELL=/bin/sh PATH="$P/bin:/usr/bin:/bin" "$HORCH" preflight --repo $P/fresh --agent claude 2>&1)
[[ $out == *"claude on this machine has not trusted $FRESH"* && $out == *"hwt not used: HORCH_WORKTREE_CMD=builtin"* && $out != *"setup "* ]] &&
  ok "preflight: another backend has no hwt setup to approve" || ng "preflight builtin: $out"
rm -rf $P

# Accounts: with hacc's horch-accounts 1, start puts each worker on the account with the most weekly
# quota to spend before its reset, among those with room; without it nothing changes. Fixture usage
# through a fake hacc on PATH, real git, built-in backend, stub herdr; never a live account.
K=$(mktemp -d); K=$(cd -P "$K" && pwd -P); export ACCT_FIXTURE=$K
mkdir -p "$K/bin"
G -c init.defaultBranch=main init -q --bare "$K/origin.git"; G clone -q "$K/origin.git" "$K/repo" 2>/dev/null
G -C "$K/repo" commit -q --allow-empty -m base; G -C "$K/repo" push -q origin HEAD:main; G -C "$K/repo" remote set-head origin --auto >/dev/null
# usage <file> <kind name window:percent@hours ... [!read-error]>...
usage() {
  python3 - "$K/$1" "${@:2}" <<'PY'
import json, sys, time
now = time.time()
rows = []
for spec in sys.argv[2:]:
    kind, name, *ws = spec.split()
    win = []
    error = None
    for w in ws:
        if w.startswith("!"): error = w[1:]; continue
        label, rest = w.split(":"); p, h = rest.split("@")
        win.append({"label": label, "percent": float(p), "resets_at": int(now + float(h) * 3600)})
    rows.append({"kind": kind, "name": name, "default": False, "windows": win, "read_at": int(now), "error": error})
json.dump(rows, open(sys.argv[1], "w"))
PY
}
# "full" would burn fastest, but its 5h window is at 96%: start picks "soon". Checks that read
# times rewrite their file first, so a slow run does not shift a minute.
room() { usage room.json "claude slow wk:20@100" "claude soon wk:16@58" "claude full wk:10@10 5h:96@1" "codex cx wk:50@60 5h:0@2"; }
none() { usage none.json "claude slow wk:20@100 5h:91@3" "claude full wk:93@10"; }
room; none
usage near.json "claude slow wk:20@100" "claude soon wk:96@58" "claude full wk:10@10 5h:96@1"
cat > "$K/bin/hacc" <<'SH'
#!/bin/sh
K=$ACCT_FIXTURE
echo "$*" >> "$K/hacc.log"
case " ${HACC_HANG:-} " in *" $1 "*) sleep 30 ;; esac
# A process hacc leaves behind that holds its output open.
[ -n "${HACC_LEAVES:-}" ] && { sleep 30 & echo $! > "$K/left.pid"; }
case "$1" in
  contract) [ "${HACC_MODE:-}" = old ] && { echo "usage: hacc [use|run|...]" >&2; exit 2; }; echo "horch-accounts 1" ;;
  usage) cat "$K/${ACCT_USAGE:-room.json}" ;;
  env) grep -q "\"name\": \"$3\"" "$K/${ACCT_USAGE:-room.json}" || { echo "hacc: no account $3" >&2; exit 1; }
       case " ${HACC_ENV_FAIL:-} " in *" $3 "*) echo "hacc: $3 has no login" >&2; exit 1 ;; esac
       printf "unset CLAUDE_SECURESTORAGE_CONFIG_DIR HACC_CLAUDE_ACTIVE\nexport CLAUDE_SECURESTORAGE_CONFIG_DIR='%s/store-%s'\nexport HACC_CLAUDE='%s'\n" "$K" "$3" "$3" ;;
  *) exit 2 ;;
esac
SH
cat > "$K/login" <<'SH'
#!/bin/sh
[ "$1" = -lc ] || exit 2
PATH="$ACCT_FIXTURE/bin:$PATH" exec /bin/sh -c "$2"
SH
# The pane's shell runs what horch types, so its environment is what the agent would start with.
cat > "$K/herdr" <<'SH'
#!/bin/sh
K=$ACCT_FIXTURE
echo "$*" >> "$K/herdr.log"
case "$1 $2" in
  "worktree create") n=$(basename "$6")
    git -C "$K/repo" worktree add -q "$K/wt-$n" "$6" 2>/dev/null || exit 1
    printf '{"result":{"root_pane":{"pane_id":"k:%s"},"workspace":{"workspace_id":"ws-%s"},"worktree":{"path":"%s/wt-%s"}}}\n' "$n" "$n" "$K" "$n" ;;
  "pane run") printf '%s\n' "$4" >> "$K/typed"; [ -n "${PANE_IGNORES:-}" ] || sh -c "$4; env" > "$K/env-$3" ;;
  "agent start") [ -z "${AGENT_FAILS:-}" ] || { echo '{"error":{"code":"boom"}}'; exit 1; }; echo '{}' ;;
  "worktree remove") ;;
  "tab create") printf '{"result":{"root_pane":{"pane_id":"k:tab-%s"},"tab":{"tab_id":"k:t-%s"}}}\n' "$8" "$8" ;;
  "agent get") printf '{"result":{"agent":{"agent_status":"%s","agent":"claude"}}}\n' "$(cat "$K/status" 2>/dev/null || echo working)" ;;
  "agent read") echo 'Working on it' ;;
  "workspace list") printf '{"result":{"workspaces":[{"workspace_id":"ws-%s","worktree":{"checkout_path":"%s/wt-%s"}}]}}\n' "${HOST_WT:-none}" "$K" "${HOST_WT:-none}" ;;
  "agent list") echo '{"result":{"agents":[]}}' ;;
  *) exit 1 ;;
esac
SH
cat > "$K/bin/hwt" <<'SH'
#!/bin/sh
echo "$*" >> "$ACCT_FIXTURE/hwt.log"
case "$1" in
  contract) echo "horch-backend ${HWT_CONTRACT:-3}" ;;
  new) echo 'pane: k:hwt' ;;
esac
SH
chmod +x "$K/bin/"* "$K/login" "$K/herdr"
acct() (
  unset HORCH_ACCOUNTS
  HORCH_STATE=$K/state HERDR_BIN_PATH=$K/herdr HERDR_PANE_ID=k:lead SHELL=$K/login CLAUDE_CODE_OAUTH_TOKEN=inherited-token HORCH_MAX_ACTIVE=50 "$HORCH" "$@"
)
KR=$(acct init "accounts"); KD=$K/state/runs/$KR
for t in auto named full; do acct add --run "$KR" $t "x" >/dev/null; done
out=$(acct start --run "$KR" auto --repo "$K/repo" --agent claude 2>&1)
env_auto=$(cat "$K"/env-k:auto-* 2>/dev/null)
[[ $out == *"account: claude soon, 84% left"*"started auto"*" claude on account soon "* ]] && grep -q '"account": "soon"' "$KD/tasks/auto.json" &&
  ok "accounts: start picks the most pressure among accounts with room" || ng "accounts pick: $out"
[[ $env_auto == *"CLAUDE_SECURESTORAGE_CONFIG_DIR=$K/store-soon"* && $env_auto == *"HACC_CLAUDE=soon"* &&
   $env_auto != *CLAUDE_CODE_OAUTH_TOKEN* && $env_auto != *HACC_CLAUDE_ACTIVE* ]] &&
  ok "accounts: the pane's shell has the account set and the inherited OAuth token cleared before the agent starts" || ng "accounts env: $env_auto"
[ "$(sed -n '/^pane run/=' "$K/herdr.log" | head -1)" -lt "$(sed -n '/^agent start/=' "$K/herdr.log" | head -1)" ] &&
  ok "accounts: the environment is typed before the agent starts" || ng "accounts order: $(cat "$K/herdr.log")"
! grep -rq -e "store-" -e inherited-token "$K/typed" "$KD" && [ -z "$(find "${TMPDIR:-/tmp}" -maxdepth 1 -name 'horch-env.*' -newer "$KD/run.json" 2>/dev/null)" ] &&
  ok "accounts: no value reaches the scrollback, the run state, or a leftover file" || ng "accounts leak: $(cat "$K/typed")"
out=$(acct start --run "$KR" named --repo "$K/repo" --agent claude --account slow 2>&1)
[[ $out == *"started named"*"on account slow"* ]] && grep -q 'HACC_CLAUDE=slow' "$K"/env-k:named-* &&
  ok "accounts: --account wins over the ranking" || ng "accounts named: $out"
: > "$K/herdr.log"; none
out=$(ACCT_USAGE=none.json acct start --run "$KR" full --repo "$K/repo" --agent claude 2>&1)
[[ $out == *"no claude account on this machine has room now"*"slow: 80% left"*"5h at 91%, usable again in 3h 0m"*"full: 7% left"*"wk at 93%, usable again in 10h 0m"*"hacc add"* ]] &&
  [ "$(status "$KD/tasks/full.json")" = ready ] && ! grep -q 'worktree create' "$K/herdr.log" &&
  ok "accounts: no account with room refuses before creating anything, with when each is usable again" || ng "accounts none: $out"
OR=$(acct init "old hacc"); acct add --run "$OR" old "x" >/dev/null
: > "$K/herdr.log"; : > "$K/hacc.log"
out=$(HACC_MODE=old acct start --run "$OR" old --repo "$K/repo" --agent claude 2>&1)
[[ $out == "started old"* ]] && ! grep -q '^pane run' "$K/herdr.log" && [ "$(cat "$K/hacc.log")" = contract ] &&
  ok "accounts: an older hacc leaves start as it was" || ng "accounts old: $out / $(cat "$K/hacc.log")"
OR=$(acct init "off"); acct add --run "$OR" off "x" >/dev/null
: > "$K/hacc.log"
out=$(HORCH_ACCOUNTS=0 HORCH_STATE=$K/state HERDR_BIN_PATH=$K/herdr HERDR_PANE_ID=k:lead SHELL=$K/login "$HORCH" start --run "$OR" off --repo "$K/repo" --agent claude 2>&1)
[[ $out == "started off"* ]] && [ ! -s "$K/hacc.log" ] && ok "accounts: HORCH_ACCOUNTS=0 never asks hacc" || ng "accounts off: $out"
# hwt: contract 3 carries the account in new --env; older ones cannot set it before the agent starts.
HW=$(acct init "hwt accounts"); for t in v3 v2 v2named; do acct add --run "$HW" $t "x" >/dev/null; done
hw() { HORCH_WORKTREE_CMD= acct "$@"; }
hw start --run "$HW" v3 --repo "$K/repo" --agent claude >/dev/null 2>&1
grep -q -- "--env CLAUDE_CODE_OAUTH_TOKEN= --env HACC_CLAUDE_ACTIVE= --env CLAUDE_SECURESTORAGE_CONFIG_DIR=$K/store-soon --env HACC_CLAUDE=soon" "$K/hwt.log" &&
  ok "accounts: hwt contract 3 gets the account as new --env" || ng "accounts hwt3: $(cat "$K/hwt.log")"
HV=$(acct init "hwt v2"); acct add --run "$HV" v2 "x" >/dev/null; acct add --run "$HV" v2named "x" >/dev/null; : > "$K/hwt.log"
out=$(HWT_CONTRACT=2 hw start --run "$HV" v2 --repo "$K/repo" --agent claude 2>&1)
[[ $out == *"note: the worktree backend cannot set the account"*"started v2"* ]] && ! grep -q -- --env "$K/hwt.log" &&
  ! grep -q '"account"' "$K/state/runs/$HV/tasks/v2.json" && ok "accounts: hwt before contract 3 starts as before, with a note" || ng "accounts hwt2: $out"
out=$(HWT_CONTRACT=2 hw start --run "$HV" v2named --repo "$K/repo" --agent claude --account slow 2>&1) && ng "accounts hwt2 --account accepted" ||
  { [[ $out == *"--account needs the built-in worktree backend or hwt with contract 3"* ]] && ok "accounts: --account that cannot be applied is refused" || ng "accounts hwt2 named: $out"; }
# tree heads the run with the pool, most pressure first; preflight lists it.
room; out=$(acct tree --run "$KR")
[[ $(printf '%s\n' "$out" | head -5 | tr '\n' '|') == "accounts, most weekly quota to spend first"*"|  claude full: 90% left, resets in 10h 0m, 9.00%/h; 5h at 96%, usable again in 1h 0m|  claude soon: 84% left, resets in 2d 10h, 1.45%/h|  claude slow: 80% left, resets in 4d 4h, 0.80%/h|  codex cx: 50% left"* ]] &&
  ok "accounts: tree heads the run with the pool in pressure order" || ng "accounts tree: $out"
out=$(acct preflight --agent claude --agent codex)
[[ $(printf '%s\n' "$out" | sed -n '/^ready/,/^$/p') == *"account claude on this machine: start picks soon (84% left"*"account codex on this machine: start picks cx"* ]] &&
  ok "accounts: preflight lists the pick under ready" || ng "accounts preflight: $out"
out=$(ACCT_USAGE=none.json acct preflight --agent claude)
[[ $(printf '%s\n' "$out" | sed -n '/^needs you/,/^$/p') == *"account no claude account on this machine has room now"*"hacc add"* ]] &&
  ok "accounts: preflight puts no account with room under needs you" || ng "accounts preflight none: $out"
# The heartbeat tells the lead once when a working worker's account nears a limit, naming the switch.
kt() { ACCT_USAGE=near.json acct _heartbeat --run "$KR" --once; }
acct check --run "$KR" >/dev/null; kt; kt
n=$(cat "$KD"/mail/new/*escalation* 2>/dev/null | grep -c 'whose wk limit is at 96%')
grep -q "nnext: hacc switch claude slow --pane k:auto-" "$KD"/mail/new/*escalation* 2>/dev/null && [ "$n" = 1 ] &&
  ok "accounts: the heartbeat tells the lead once, with hacc switch to the best other account" || ng "accounts heartbeat ($n): $(cat "$KD"/mail/new/* 2>/dev/null)"
acct check --run "$KR" >/dev/null; kt
[ -z "$(ls "$KD/mail/new")" ] && ok "accounts: never switches or repeats on its own" || ng "accounts heartbeat repeat"
# A joined task is a new agent in a tab horch opens itself, so its pane takes an account too.
for t in jauto jnamed; do acct add --run "$KR" $t "x" >/dev/null; done
HOST_WT=$(basename "$(ls -d "$K"/wt-auto-* | head -n 1)"); export HOST_WT=${HOST_WT#wt-}
room; out=$(acct start --run "$KR" jauto --join auto --agent claude 2>&1)
out2=$(acct start --run "$KR" jnamed --join auto --agent claude --account slow 2>&1)
[[ $out == *"account: claude soon"*"started jauto"* && $out2 == *"started jnamed"* ]] &&
  grep -q 'HACC_CLAUDE=soon' "$K/env-k:tab-jauto" && grep -q 'HACC_CLAUDE=slow' "$K/env-k:tab-jnamed" &&
  grep -q '"account": "slow"' "$KD/tasks/jnamed.json" &&
  ok "accounts: --join takes an account, chosen or named, through its tab's shell" || ng "accounts join: $out / $out2"
unset HOST_WT
# hacc is optional: one that hangs counts as absent, within the bound, for every command.
HG=$(HACC_HANG=contract HORCH_HACC_TIMEOUT_SECS=1 acct init "hang" 2>/dev/null | head -n 1); acct add --run "$HG" hung "x" >/dev/null
t0=$(date +%s)
out=$(HACC_HANG=contract HORCH_HACC_TIMEOUT_SECS=1 acct start --run "$HG" hung --repo "$K/repo" --agent claude 2>&1)
pf=$(HACC_HANG=contract HORCH_HACC_TIMEOUT_SECS=1 acct preflight --agent claude 2>&1)
tr=$(HACC_HANG=usage HORCH_HACC_TIMEOUT_SECS=1 acct tree --run "$KR" 2>&1)
HACC_HANG=usage HORCH_HACC_TIMEOUT_SECS=1 ACCT_USAGE=near.json acct _heartbeat --run "$KR" --once
el=$(( $(date +%s) - t0 ))
[[ $out == "note: account planning skipped: hacc did not answer within 1s on this machine; the worker runs on its shell's account"*"started hung"* && $pf == *"hacc did not answer within 1s on this machine; horch goes on as if hacc were absent"* &&
   $tr != *"accounts, most"* && $tr == *"auto"* ]] && ! grep -q '"account"' "$K/state/runs/$HG/tasks/hung.json" && [ "$el" -le 12 ] &&
  ok "accounts: a hung hacc is absent within the bound for start, preflight, tree and the heartbeat (${el}s)" || ng "accounts hang (${el}s): $out / $pf / $tr"
# hacc that exits while a process it left holds its output is done when it exits; the process goes.
t0=$(date +%s); out=$(HACC_LEAVES=1 HORCH_HACC_TIMEOUT_SECS=4 acct preflight --agent claude 2>&1); el=$(( $(date +%s) - t0 ))
[ "$el" -lt 4 ] && [[ $out == *"start picks soon"* ]] && ! kill -0 "$(cat "$K/left.pid")" 2>/dev/null &&
  ok "accounts: a hacc that exits is not waited for past its exit, and what it left is stopped (${el}s)" || ng "accounts leaves (${el}s): $out"
# hacc that stops answering after it ranked the pool starts nothing: the shell's account may have no room.
acct add --run "$KR" envhang "x" >/dev/null; : > "$K/herdr.log"; room
out=$(HACC_HANG=env HORCH_HACC_TIMEOUT_SECS=1 acct start --run "$KR" envhang --repo "$K/repo" --agent claude 2>&1)
[[ $out == *"hacc stopped answering on this machine while setting account claude soon"* && $out != *started* ]] &&
  [ "$(status "$KD/tasks/envhang.json")" = ready ] && ! grep -q -e 'agent start' -e 'worktree create' "$K/herdr.log" &&
  ok "accounts: hacc that stops answering after ranking starts no worker on the shell's account" || ng "accounts env hang: $out"
# An account whose usage could not be read is not room: last in rank, used only when named.
usage unread.json "claude bad !refused" "claude good wk:50@100"
usage unread-only.json "claude bad !refused" "claude full wk:93@10"
for t in ur1 ur2 ur3; do acct add --run "$KR" $t "x" >/dev/null; done
out=$(ACCT_USAGE=unread.json acct start --run "$KR" ur1 --repo "$K/repo" --agent claude 2>&1)
out2=$(ACCT_USAGE=unread-only.json acct start --run "$KR" ur2 --repo "$K/repo" --agent claude 2>&1)
out3=$(ACCT_USAGE=unread-only.json acct start --run "$KR" ur3 --repo "$K/repo" --agent claude --account bad 2>&1)
[[ $out == *"account: claude good"* && $out2 == *"no claude account on this machine has room now"*"bad: usage unreadable (refused)"* && $out3 == *"started ur3"*"on account bad"* ]] &&
  ok "accounts: unreadable usage is not room; --account still names it" || ng "accounts unreadable: $out / $out2 / $out3"
# hacc env failing for the top pick moves to the next usable account, saying why; a named one fails.
for t in ef1 ef2; do acct add --run "$KR" $t "x" >/dev/null; done
room; out=$(HACC_ENV_FAIL=soon acct start --run "$KR" ef1 --repo "$K/repo" --agent claude 2>&1)
out2=$(HACC_ENV_FAIL=soon acct start --run "$KR" ef2 --repo "$K/repo" --agent claude --account soon 2>&1)
[[ $out == *"skipped account claude soon: hacc env failed: hacc: soon has no login"*"account: claude slow"*"started ef1"* ]] &&
  [[ $out2 == *"account soon on this machine: hacc env failed"* && $out2 != *"started"* ]] &&
  ok "accounts: hacc env failing moves to the next account with room; a named account fails directly" || ng "accounts env fallback: $out / $out2"
# A pane that never runs the line leaves the private file: the attempt records its path, never its
# contents, and cancelling, or rolling back a failed start, deletes it.
for t in pf1 pf2; do acct add --run "$KR" $t "x" >/dev/null; done
PANE_IGNORES=1 acct start --run "$KR" pf1 --repo "$K/repo" --agent claude >/dev/null 2>&1
f=$(sed -n 's/^ *"env_file": "\(.*\)",*$/\1/p' "$KD/tasks/pf1.json")
[ -n "$f" ] && [ -f "$f" ] && kept=yes || kept=no
acct cancel --run "$KR" pf1 >/dev/null 2>&1
out=$(PANE_IGNORES=1 AGENT_FAILS=1 acct start --run "$KR" pf2 --repo "$K/repo" --agent claude 2>&1)
f2=$(grep -o "horch-env\.[A-Za-z0-9]*" "$K/typed" | tail -n 1)
[ $kept = yes ] && [ ! -e "$f" ] && ! grep -q store- "$KD/tasks/pf1.json" && [[ $out == *"agent start failed"* ]] &&
  [ -n "$f2" ] && [ ! -e "${TMPDIR:-/tmp}/$f2" ] && [ ! -e "/tmp/$f2" ] && [ "$(status "$KD/tasks/pf2.json")" = ready ] &&
  ok "accounts: an unread environment file is recorded by path and deleted on cancel and on rollback" || ng "accounts env file ($kept $f $f2): $out"
# The recorded path is only trusted to name horch's own file in the temporary folder.
for t in pf3 pf4 pf5; do acct add --run "$KR" $t "x" >/dev/null; done
for t in pf3 pf4 pf5; do PANE_IGNORES=1 acct start --run "$KR" $t --repo "$K/repo" --agent claude >/dev/null 2>&1; done
real=$(sed -n 's/^ *"env_file": "\(.*\)",*$/\1/p' "$KD/tasks/pf3.json" "$KD/tasks/pf4.json" "$KD/tasks/pf5.json")
mkdir -p "$K/decoy"; echo keep > "$K/decoy/horch-env.abcdef"; echo keep > "$K/decoy/notes"; tmpdecoy=$(mktemp "${TMPDIR:-/tmp}/guard-decoy.XXXXXX")
sed -i.bak "s|\"env_file\": \".*\"|\"env_file\": \"$K/decoy/horch-env.abcdef\"|" "$KD/tasks/pf3.json"
sed -i.bak "s|\"env_file\": \".*\"|\"env_file\": \"$K/decoy/notes\"|" "$KD/tasks/pf4.json"
sed -i.bak "s|\"env_file\": \".*\"|\"env_file\": \"$tmpdecoy\"|" "$KD/tasks/pf5.json"; rm -f "$KD"/tasks/*.bak
for t in pf3 pf4 pf5; do acct cancel --run "$KR" $t >/dev/null 2>&1; done
[ -f "$K/decoy/horch-env.abcdef" ] && [ -f "$K/decoy/notes" ] && [ -f "$tmpdecoy" ] && rm -f "$tmpdecoy" &&
  ok "accounts: deleting the environment file touches only horch's own name in the temporary folder" || ng "accounts env file decoy: $(ls "$K/decoy")"
for f in $real; do rm -f "$f"; done
# tree --json carries the pool, so an agent need not parse text.
room; out=$(acct tree --run "$KR" --json)
printf '%s' "$out" | python3 -c '
import json, sys
a = json.load(sys.stdin)["accounts"]
assert [(x["kind"], x["name"]) for x in a][:3] == [("claude", "full"), ("claude", "soon"), ("claude", "slow")], a
assert a[0]["usable"] is False and a[0]["full_window"] == "5h" and a[1]["usable"] is True and a[1]["weekly_left_percent"] == 84, a
assert "line" not in a[0], a
' && ok "accounts: tree --json carries the pool" || ng "accounts tree json: $out"
# Out-of-range input reads as unknown: no negative share left, no pressure from a past reset.
usage odd.json "claude odd wk:120@-5" "claude neg wk:-20@2000"
out=$(ACCT_USAGE=odd.json acct tree --run "$KR")
[[ $out == *"claude neg: 100% left, resets at an unknown time, 0.60%/h"* && $out == *"claude odd: 0% left, resets at an unknown time, 0.00%/h; wk at 100%, usable again at an unknown time"* && $out != *"-"[0-9]*"% left"* ]] &&
  ok "accounts: percent and reset times out of range read as unknown" || ng "accounts odd: $out"

# Models: the human's model per agent kind, a task's own, in the agent's own flags, and accounts
# weighed for that model. Same fixture: fake hacc and hwt on PATH, stub herdr that logs each call.
usage models.json "claude burn wk:16@58 fable:92@50" "claude calm wk:20@100 fable:10@50" "codex cx wk:50@60"
usage modelfull.json "claude burn wk:16@58 fable:92@50" "claude calm wk:20@100 fable:95@50"
usage nearmodel.json "claude burn wk:16@58 fable:97@50" "claude calm wk:20@100 fable:96@50"
ma() { ACCT_USAGE=models.json acct "$@"; }
started() { grep "^agent start $1-[a-z0-9]* --kind" "$K/herdr.log" | tail -n 1; }
out=$(ma init --model gemini=m "x" 2>&1) && ng "models: init accepted a kind without flags" ||
  { [[ $out == *"horch does not know how gemini takes a model"* ]] && ok "models: init refuses a kind horch has no flags for" || ng "models init gemini: $out"; }
MR=$(ma init --model claude=m-big@high --model codex=m-cx "models" 2>/dev/null); MD=$K/state/runs/$MR
for t in dflt own eff cx gem fullm; do ma add --run "$MR" $t "x" >/dev/null; done
: > "$K/herdr.log"
out=$(ma start --run "$MR" dflt --repo "$K/repo" --agent claude 2>&1)
[[ $(started dflt) == *" --pane k:dflt-"*" -- --model m-big --effort high" && $out == *"started dflt"*": claude (model m-big, effort high) on account burn "* ]] &&
  grep -q '"model": "m-big"' "$MD/tasks/dflt.json" && grep -q '"effort": "high"' "$MD/tasks/dflt.json" &&
  ok "models: a task without --model starts on the run's model for its kind, recorded on the attempt" || ng "models default: $out / $(started dflt)"
out=$(ma start --run "$MR" own --repo "$K/repo" --agent claude --model claude-fable-5 2>&1)
[[ $(started own) == *" -- --model claude-fable-5" && $out == *"account: claude calm"*"started own"*"(model claude-fable-5) on account calm"* ]] &&
  ok "models: --model replaces the run's model and its effort, and the account is weighed for that model" || ng "models own: $out / $(started own)"
ma start --run "$MR" eff --repo "$K/repo" --agent claude --effort low >/dev/null 2>&1
ma start --run "$MR" cx --repo "$K/repo" --agent codex --effort medium >/dev/null 2>&1
[[ $(started eff) == *" -- --model m-big --effort low" && $(started cx) == *" --kind codex "*" -- -m m-cx -c model_reasoning_effort=medium" ]] &&
  ok "models: --effort alone keeps the run's model; codex gets -m and model_reasoning_effort" || ng "models effort: $(started eff) / $(started cx)"
ma add --run "$MR" eq "x" >/dev/null; ma start --run="$MR" eq --repo="$K/repo" --agent=claude --model=m9 --effort=low >/dev/null 2>&1
[[ $(started eq) == *" --kind claude "*" -- --model m9 --effort low" ]] &&
  ok "options: --name=value is read as --name value, so --model=m9 reaches the agent" || ng "options =value: $(started eq)"
: > "$K/herdr.log"
out=$(ma start --run "$MR" gem --repo "$K/repo" --agent gemini --model m 2>&1) && ng "models: gemini --model accepted" ||
  { [[ $out == *"horch does not know how gemini takes a model"* ]] && [ "$(status "$MD/tasks/gem.json")" = ready ] && [ ! -s "$K/herdr.log" ] &&
    ok "models: --model for a kind horch has no flags for is refused before anything is created" || ng "models gemini: $out"; }
out=$(ACCT_USAGE=modelfull.json acct start --run "$MR" fullm --repo "$K/repo" --agent claude --model fable 2>&1)
[[ $out == *"no claude account on this machine has room for model fable now"*"burn: "*"fable at 92%"*"calm: "*"fable at 95%"*"burn, calm have room for a model without such a limit. Start with another --model"* ]] &&
  [ "$(status "$MD/tasks/fullm.json")" = ready ] && ok "models: when only the chosen model is out of room, the refusal says another model has room" || ng "models full: $out"
out=$(ma tree --run "$MR")
[[ $out == *"claude burn: 84% left"*"; model limits fable 92%"* && $out == *"models: claude=m-big@high; codex=m-cx"* && $out == *"dflt "*"model m-big, effort high"* && $out == *"own "*"model claude-fable-5"* ]] &&
  ok "models: tree shows the run's models, each task's, and each account's model limits" || ng "models tree: $out"
ma tree --run "$MR" --json | python3 -c '
import json, sys
v = json.load(sys.stdin)
assert v["models"] == {"claude": {"model": "m-big", "effort": "high"}, "codex": {"model": "m-cx"}}, v["models"]
t = {x["id"]: x for x in v["tasks"]}
assert t["dflt"]["model"] == "m-big" and t["dflt"]["effort"] == "high" and t["own"]["model"] == "claude-fable-5" and "effort" not in t["own"], t
assert "model" not in t["gem"], t["gem"]
burn = [a for a in v["accounts"] if a["name"] == "burn"][0]
assert burn["usable"] and [(w["label"], w["used_percent"]) for w in burn["model_windows"]] == [("fable", 92)], burn
' && ok "models: tree --json carries the run's models, each task's, and model windows" || ng "models tree json: $(ma tree --run "$MR" --json)"
pre=$(cat "$MD"/outbox/dflt/0-preamble.md "$MD"/delivered/dflt/* 2>/dev/null)
[[ $pre == *"The run's models, the human's choice per agent kind"*"inherits them: claude=m-big@high; codex=m-cx."* ]] && ! cat "$KD"/outbox/*/0-preamble.md "$KD"/delivered/*/* 2>/dev/null | grep -q "run's models" &&
  ok "models: the preamble names the run's models, and only when there are some" || ng "models preamble: $pre"
# The heartbeat counts a model's limit only for a worker on that model: own (fable on calm) is told.
ACCT_USAGE=nearmodel.json acct _heartbeat --run "$MR" --once
told=$(cat "$MD"/mail/new/*escalation* 2>/dev/null | grep 'limit is at')
[[ $told == *"own "*"runs on claude account calm, whose fable limit is at 96%"* && $(grep -c 'limit is at' <<<"$told") == 1 ]] &&
  ok "models: the heartbeat warns about a model's limit only for a worker on that model" || ng "models heartbeat: $told"
# --join passes the model in the tab horch opens; a sub-run inherits the models and cannot add its own.
HOST_WT=$(basename "$(ls -d "$K"/wt-dflt-* | head -n 1)"); export HOST_WT=${HOST_WT#wt-}
ma add --run "$MR" jn "x" >/dev/null; : > "$K/herdr.log"
ma start --run "$MR" jn --join dflt --agent claude --model fable >/dev/null 2>&1
[[ $(started jn) == *" --pane k:tab-jn -- --model fable" ]] && ok "models: --join passes the model to the agent in its tab" || ng "models join: $(cat "$K/herdr.log")"
unset HOST_WT
sub() { HORCH_STATE=$K/state HERDR_BIN_PATH=$K/herdr HERDR_PANE_ID=k:sub HORCH_ACCOUNTS=0 "$HORCH" "$@" 2>&1; }
out=$(sub init --parent "$MR" --task dflt --model claude=x "sub") && ng "models: a sub-run added its own" ||
  { [[ $out == *"inherits its models"* ]] && ok "models: a sub-run cannot set its own" || ng "models sub refuse: $out"; }
MC=$(sub init --parent "$MR" --task dflt "sub" | head -n 1)
python3 -c 'import json,sys; sys.exit(0 if json.load(open(sys.argv[1]))["models"]=={"claude":{"model":"m-big","effort":"high"},"codex":{"model":"m-cx"}} else 1)' "$K/state/runs/$MC/run.json" &&
  ok "models: a sub-run inherits the run's models" || ng "models inherit: $(cat "$K/state/runs/$MC/run.json")"
# With no models set, start is as it was: no agent arguments.
acct add --run "$KR" plain "x" >/dev/null; : > "$K/herdr.log"
acct start --run "$KR" plain --repo "$K/repo" --agent claude >/dev/null 2>&1
[[ $(started plain) == *" --pane k:plain-"* && $(started plain) != *" -- "* ]] && ! grep -q '"model"' "$KD/tasks/plain.json" &&
  ok "models: with none set, the agent starts with no arguments" || ng "models none: $(started plain)"
# hwt 3 gets them after a lone --; older hwt refuses --model and leaves a run default out, saying so.
MH=$(ma init --model claude=m-big@high "hwt models" 2>/dev/null); ma add --run "$MH" h3 "x" >/dev/null; : > "$K/hwt.log"
ACCT_USAGE=models.json hw start --run "$MH" h3 --repo "$K/repo" --agent claude >/dev/null 2>&1
grep -q -- "^new .* --agent claude .*--env HACC_CLAUDE=burn -- --model m-big --effort high$" "$K/hwt.log" &&
  ok "models: hwt contract 3 gets the agent's flags after a lone --" || ng "models hwt3: $(cat "$K/hwt.log")"
MV=$(ma init --model claude=m-big@high "hwt v2 models" 2>/dev/null); for t in v2n v2d; do ma add --run "$MV" $t "x" >/dev/null; done; : > "$K/hwt.log"
out=$(ACCT_USAGE=models.json HWT_CONTRACT=2 hw start --run "$MV" v2n --repo "$K/repo" --agent claude --model m-x 2>&1) && ng "models: hwt 2 accepted --model" ||
  { [[ $out == *"cannot pass --model or --effort to the agent: it needs the built-in backend or hwt with contract 3"* ]] && [ "$(status "$K/state/runs/$MV/tasks/v2n.json")" = ready ] &&
    ! grep -q '^new' "$K/hwt.log" && ok "models: --model that hwt cannot pass is refused" || ng "models hwt2 named: $out"; }
out=$(ACCT_USAGE=models.json HWT_CONTRACT=2 hw start --run "$MV" v2d --repo "$K/repo" --agent claude 2>&1)
[[ $out == *"note: the worktree backend cannot pass the run's claude=m-big@high to the agent"*"started v2d"* ]] && ! grep -q -- ' -- ' "$K/hwt.log" &&
  ! grep -q '"model"' "$K/state/runs/$MV/tasks/v2d.json" && ok "models: a run default hwt cannot pass is left out with a note" || ng "models hwt2 default: $out / $(cat "$K/hwt.log")"
ma add --run "$MV" cust "x" >/dev/null; : > "$K/hwt.log"
out=$(HORCH_WORKTREE_CMD="$K/bin/hwt" ma start --run "$MV" cust --repo "$K/repo" --agent claude --model m-x 2>&1) && ng "models: a custom backend accepted --model" ||
  { [[ $out == *"a custom backend (HORCH_WORKTREE_CMD) gets no agent arguments from horch"* && $out != *"contract 3 (new --"* ]] && ! grep -q '^new' "$K/hwt.log" &&
    ok "models: a custom backend's refusal says what is true for it" || ng "models custom: $out"; }
# preflight lists the run's models, the pick for each, and which model each account has room on.
out=$(ma preflight --agent claude --agent codex --model claude=fable)
ready=$(printf '%s\n' "$out" | sed -n '/^ready/,/^$/p'); needs=$(printf '%s\n' "$out" | sed -n '/^needs you/,/^$/p')
[[ $ready == *"account claude on model fable on this machine: start picks calm"*"account claude on this machine has a fable limit, which counts only for workers on that model: burn 92%, calm 10%"* &&
   $ready == *"models  workers start on claude=fable"* && $needs == *"which models may codex workers use"* && $needs != *"claude workers"* &&
   $(last "$out") == "next: "*"init --model claude=fable --grant"* ]] &&
  ok "preflight: lists the run's models, the account for each, model limits, and asks only about kinds without one" || ng "preflight models: $out"
out=$(ma preflight --agent gemini)
[[ $out != *"which models may"* && $out != *"--model gemini"* ]] &&
  ok "preflight: no question about models for a kind horch cannot pass one to" || ng "preflight gemini: $out"
out=$(ACCT_USAGE=modelfull.json acct preflight --agent claude --model claude=fable)
[[ $(printf '%s\n' "$out" | sed -n '/^needs you/,/^$/p') == *"has room for model fable now"* ]] &&
  ok "preflight: no account with room for the chosen model needs the human" || ng "preflight model full: $out"
rm -rf "$K"

# Guide: the committed skill is what the binary installs, and the guide names only real commands and flags.
ROOT=$(cd "$(dirname "$0")/.." && pwd)
"$HORCH" guide --stub | cmp -s - "$ROOT/skills/herdr-orchestration/SKILL.md" &&
  ok "guide: committed SKILL.md matches horch guide --stub" || ng "guide: skills/herdr-orchestration/SKILL.md differs from horch guide --stub"
[ "$("$HORCH" guide --references | sort)" = "$(ls "$ROOT/guide/references" | sed 's/\.md$//' | sort)" ] &&
  ok "guide: every reference file is compiled in" || ng "guide: guide/references and horch guide --references differ"
out=$("$HORCH" guide --reference nope 2>&1) && ng "guide: unknown reference accepted" ||
  { [[ $out == *"no reference 'nope'"*sub-teams* ]] && ok "guide: unknown reference lists the available ones" || ng "guide unknown: $out"; }
# Commands are the match arms in main(), flags the string literals in src; both must also be in `horch help`.
cli=$(sed -n '/^fn main()/,/^}/p' "$ROOT/src/main.rs" | grep '=>' | grep -o '"[a-z][a-z-]*"' | tr -d '"' | sed 's/^/cmd /'
      cat "$ROOT"/src/*.rs | grep -o '"--[a-z][a-z-]*"' | tr -d '"' | sed 's/^/flag /')
named=$("$HORCH" guide --full | python3 -c '
import re, sys
text = sys.stdin.read()
code = re.findall(r"```.*?```|`[^`\n]+`", text, re.S)
for span in code:
    for c in re.findall(r"\bhorch ([a-z][a-z-]*)", span): print("cmd", c)
    for f in re.findall(r"(?<![\w-])(--[a-z][a-z-]*)", span): print("flag", f)
    for r in re.findall(r"--reference ([a-z][a-z-]*)", span): print("ref", r)
' | sort -u)
help=$("$HORCH" help)
[[ $help != *"weekly quota"* && $help == *"--account NAME"* ]] && grep -q "and on every limit of the worker's own model" "$ROOT/guide/references/accounts.md" &&
  ok "help: names --account and leaves how an account is picked to the accounts reference" || ng "help accounts rule: $help"
[[ $help == *"init, add, reply: text that starts with -- goes after a lone --"*"worker  ask"*"text that starts with -- goes after a lone --"* ]] &&
  ok "help: lead and worker commands both say text that starts with -- goes after a lone --" || ng "help lone --: $help"
[[ $help == *"--name=value works as --name value in commands that take no text; in init, add, reply, ask, escalate and done, write --name value"* ]] &&
  ok "help: says where --name=value works" || ng "help =value: $help"
missing=$(printf '%s\n' "$named" | while read -r kind name; do
  case $kind in
    ("") ;;
    (ref) "$HORCH" guide --reference "$name" >/dev/null 2>&1 || echo "reference $name" ;;
    (*) printf '%s\n' "$cli" | grep -qxF "$kind $name" && [[ $name == help || $help == *"$name"* ]] || echo "$kind $name" ;;
  esac
done)
[ "$(printf '%s\n' "$named" | grep -c '^cmd ')" -ge 5 ] && [ "$(printf '%s\n' "$named" | grep -c '^flag ')" -ge 5 ] && [ -z "$missing" ] &&
  ok "guide: every horch command, flag and reference it names exists" || ng "guide names what the CLI lacks: $(echo ${missing:-too few found: $named})"

# install.sh writes the skill into HOME, keeps an edited copy, and never fails the install over it.
I=$(mktemp -d)
inst() { env HOME="$I/home" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" \
  HORCH_BUILD_FROM_SOURCE=1 "$@" sh "$ROOT/scripts/install.sh" >"$I/out" 2>&1; }
SK=$I/home/.agents/skills/herdr-orchestration/SKILL.md
mkdir -p "$I/home/.claude"
inst && cmp -s "$SK" "$ROOT/skills/herdr-orchestration/SKILL.md" &&
  [ "$(readlink "$I/home/.claude/skills/herdr-orchestration")" = "$I/home/.agents/skills/herdr-orchestration" ] &&
  ok "install skill: fresh install writes SKILL.md and links it for Claude" || ng "install fresh: $(cat "$I/out")"
echo stale >>"$SK"
inst && cmp -s "$SK" "$ROOT/skills/herdr-orchestration/SKILL.md" &&
  ok "install skill: a copy with its marker line is replaced" || ng "install over marker: $(cat "$I/out")"
grep -v '^<!-- Installed by horch' "$SK" >"$I/edited"; cp "$I/edited" "$SK"
inst && cmp -s "$SK" "$I/edited" && grep -q 'kept your edited' "$I/out" &&
  ok "install skill: an edited copy without the marker is kept" || ng "install edited: $(cat "$I/out")"
rm -rf "$I/home"; mkdir -p "$I/home/.claude"
inst HORCH_INSTALL_SKILL=0 && [ ! -e "$I/home/.agents" ] && [ ! -e "$I/home/.claude/skills" ] &&
  ok "install skill: HORCH_INSTALL_SKILL=0 writes nothing" || ng "install opt-out: $(cat "$I/out")"
rm -rf "$I/home"; mkdir -p "$I/home"; : >"$I/home/.agents"
inst && grep -q 'could not install the herdr-orchestration skill' "$I/out" &&
  ok "install skill: a failure is reported and the install still succeeds" || ng "install failure: $(cat "$I/out")"
rm -rf "$I"

# retro: off until asked for; then time from the run's state and tokens from the agents' session files.
Q=$(mktemp -d); QS=$Q/state
q() { HORCH_STATE=$QS HERDR_PANE_ID=q:lead CLAUDE_CONFIG_DIR=$Q/claude CODEX_HOME=$Q/codex "$HORCH" "$@" 2>/dev/null; }
QR=$(q init "retro guard" 2>/dev/null | head -1); QR=${QR%%$'\n'*}; q add a "x" >/dev/null; q add b "x" >/dev/null
out=$(q retro)
[[ $out == "retro is off."* ]] && [ ! -e "$QS/retro" ] && ok "retro: off by default, and says how to turn it on" || ng "retro off: $out"
python3 - "$QS/runs/$QR" "$Q" <<'PY'
import json, os, sys, time
run, q = sys.argv[1], sys.argv[2]
def attempt(tid, kind, session):
    p = f"{run}/tasks/{tid}.json"; t = json.load(open(p))
    t["status"] = "completed"
    t["attempts"] = [{"n": 1, "agent": tid, "kind": kind, "machine": "", "pane": "q:" + tid, "branch": "b",
                      "started": "2026-01-02T10:00:00", "ended": "2026-01-02T10:05:00", "session": session}]
    json.dump(t, open(p, "w"), indent=2)
attempt("a", "claude", "11111111-aaaa"); attempt("b", "codex", "22222222-bbbb")
m = json.load(open(f"{run}/run.json")); m["created"] = "2026-01-02T09:59:00"; m["closed"] = True
m["lead_session"] = "33333333-cccc"
json.dump(m, open(f"{run}/run.json", "w"), indent=2)
os.makedirs(f"{q}/claude/projects/p"); os.makedirs(f"{q}/codex/sessions/2026/01/02")
with open(f"{q}/claude/projects/p/33333333-cccc.jsonl", "w") as f:  # calls before and after the run do not count
    for i, (at, ctx) in enumerate([("09:00", 9), ("10:00", 162000), ("10:01", 272000), ("10:01", 272000), ("10:02", 354000), ("11:00", 9)]):
        mid = "c2" if ctx == 272000 else f"c{i}"
        use_ = {"input_tokens": 1000, "cache_creation_input_tokens": 0, "cache_read_input_tokens": ctx - 1000, "output_tokens": 50}
        utc = time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime(time.mktime(time.strptime(f"2026-01-02T{at}", "%Y-%m-%dT%H:%M"))))
        f.write(json.dumps({"timestamp": utc, "message": {"id": mid, "usage": use_}}) + "\n")
use = {"input_tokens": 1000, "cache_creation_input_tokens": 2000, "cache_read_input_tokens": 50000, "output_tokens": 400}
with open(f"{q}/claude/projects/p/11111111-aaaa.jsonl", "w") as f:
    for _ in range(2):  # one reply written as two lines counts once
        f.write(json.dumps({"message": {"id": "m1", "usage": use, "content": "SECRET TEXT"}}) + "\n")
with open(f"{q}/codex/sessions/2026/01/02/rollout-x-22222222-bbbb.jsonl", "w") as f:
    for total in (10000, 30000):
        f.write(json.dumps({"payload": {"type": "token_count", "info": {"total_token_usage":
            {"input_tokens": total, "cached_input_tokens": total - 1000, "output_tokens": 700}}}}) + "\n")
PY
[[ $(q retro on) == "retro is on"* ]] && [ -e "$QS/retro" ] && ok "retro: on leaves a switch file in horch's state" || ng "retro on"
out=$(q retro --run "$QR")
[[ $out == *"a "*"claude"*"5m"*"3k"*"50k"*"400"* && $out == *"b "*"codex"*"5m"*"1k"*"29k"*"700"* ]] &&
  ok "retro: time from the run, tokens from each agent's session file, a reply counted once" || ng "retro table: $out"
[[ $out != *SECRET* && $(q retro --run "$QR" --json) != *SECRET* ]] && ok "retro: prints no conversation text" || ng "retro leak: $out"
[ "$(q retro --run "$QR" --json | python3 -c 'import json,sys; d=json.load(sys.stdin); print(d["workers"]["cached"], len(d["tasks"]))')" = "79000 2" ] &&
  ok "retro: --json carries the same numbers" || ng "retro json"
[[ $out == *"the coordinator made 3 call(s): the first read 162k tokens, the last 354k (median 272k)"* ]] &&
  [ "$(q retro --run "$QR" --json | python3 -c 'import json,sys; c=json.load(sys.stdin)["coordinator_calls"]; print(c["count"], c["first"], c["median"], c["last"])')" = "3 162000 272000 354000" ] &&
  ok "retro: counts the coordinator's calls in the run and the context each read" || ng "retro calls: $out"
jq_() { python3 - "$1" "$2" <<'PY'
import json, sys
t = json.load(open(sys.argv[1])); t["attempts"][0]["session"] = sys.argv[2]; json.dump(t, open(sys.argv[1], "w"), indent=2)
PY
}
: > "$Q/outside.jsonl"; jq_ "$QS/runs/$QR/tasks/a.json" "../../../outside"
[[ $(q retro --run "$QR") == *"a "*"?"* ]] && ok "retro: a session id that is not an id reaches no path" || ng "retro path"
[ "$(ls -A "$QS" | grep -v -e '^\.' -e '^current$' -e '^runs$' | tr '\n' ' ')" = "retro " ] && ok "retro: reading a run writes nothing but the switch" || ng "retro writes: $(ls -A "$QS")"
# While on, horch records what its state does not keep, and reads hwt's and hacc's own records.
mkdir "$Q/bin"
printf '#!/bin/sh\nPATH=%s/bin:/usr/bin:/bin exec /bin/sh -c "$2"\n' "$Q" > "$Q/login"
printf '#!/bin/sh\necho %s\n' "'"'{"on":true,"events":[{"cmd":"new","ms":2000,"exit":0,"setup_ms":1500},{"cmd":"rm","ms":900,"exit":3,"kept":{"dirty":1}},{"cmd":"new","ms":1,"exit":0,"worktree":"horch-x-otherrun"}]}'"'" > "$Q/bin/hwt"
printf '#!/bin/sh\necho %s\n' "'"'{"on":true,"events":[{"cmd":"env","kind":"claude","account":"work","result":"ok","window":"wk","pct":12},{"cmd":"read","kind":"claude","account":"work","result":"failed","window":"wk","pct":31},{"cmd":"env","kind":"codex","account":"elsewhere","result":"ok"}]}'"'" > "$Q/bin/hacc"
chmod +x "$Q/login" "$Q/bin/hwt" "$Q/bin/hacc"
q2() { SHELL=$Q/login q "$@"; }
QR2=$(q2 init "retro events" | head -1); q2 add a "x" >/dev/null
python3 - "$QS/runs/$QR2/tasks/a.json" <<'PY'
import json, sys, time
t = json.load(open(sys.argv[1]))
t["attempts"] = [{"n": 1, "agent": "a", "kind": "claude", "machine": "", "pane": "q:a", "branch": "b", "account": "work",
                  "started": time.strftime("%Y-%m-%dT%H:%M:%S")}]
json.dump(t, open(sys.argv[1], "w"), indent=2)
PY
q2 guide >/dev/null; q2 reply --run "$QR2" no-such-task "x" >/dev/null
ev=$QS/events.jsonl
grep -q '"ev":"guide"' "$ev" && grep -q '"cmd":"reply".*"ev":"refused"' "$ev" && [ "$(ls -l "$ev" | cut -c1-10)" = "-rw-------" ] &&
  ok "retro: on records a guide read and a refused command in a private file" || ng "retro events: $(cat "$ev" 2>&1)"
out=$(q2 retro --run "$QR2")
[[ $out == *"1 refused command(s)"* && $out == *"guide read 1 time(s)"* ]] && ok "retro: shows what horch recorded while the run was open" || ng "retro horch line: $out"
[[ $out != *"call(s)"* ]] && ok "retro: no call line without a coordinator transcript" || ng "retro calls without transcript"
[[ $out == *"hwt    new ×1 (median 2.0s, max 2.0s) · rm ×1 "*"setup wait median 1.5s"*"1 non-zero exit(s) · kept: dirty ×1"* ]] &&
  ok "retro: hwt's line comes from hwt retro --json, without another run's worktrees" || ng "retro hwt line: $out"
[[ $out == *"hacc   claude work ×1 (wk 12% -> 31%) · 1 failed usage read(s)"* && $out != *elsewhere* ]] &&
  ok "retro: hacc's line covers the accounts the run used" || ng "retro hacc line: $out"
setst "$QS/runs/$QR2/tasks/a.json" running
QC=$(SHELL=$Q/login HORCH_STATE=$QS HERDR_PANE_ID=q:a CLAUDE_CONFIG_DIR=$Q/claude "$HORCH" init --parent "$QR2" --task a "sub" 2>/dev/null | head -1)
printf '#!/bin/sh\necho %s\n' "'{\"events\":[{\"cmd\":\"new\",\"ms\":1,\"exit\":0,\"worktree\":\"clamp-${QC##*-}\"}]}'" > "$Q/bin/hwt"
[[ -n $QC && $(q2 retro --run "$QR2") == *"hwt    new ×1 "* ]] && ok "retro: a run's hwt line counts its sub-runs' worktrees" || ng "retro sub-run hwt: $QC $(q2 retro --run "$QR2")"
rm "$Q/bin/hwt" "$Q/bin/hacc"
[[ $(q2 retro --run "$QR2") != *"  hwt "* ]] && ok "retro: no hwt or hacc line when the tool is missing" || ng "retro without tools"
q retro off >/dev/null; [[ $(q retro --run "$QR") == "retro is off."* ]] && ok "retro: off again" || ng "retro off again"
n=$(wc -l < "$ev"); q2 guide >/dev/null; [ "$(wc -l < "$ev")" = "$n" ] && ok "retro: off records nothing" || ng "retro off still records"
rm -rf "$Q"

rm -rf "$HORCH_STATE"
exit $fail
