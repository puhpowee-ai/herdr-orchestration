# Prints what removing worktree $1 (branch $2 of repository $3) would lose: "other <what sits
# there>" or "unconfirmed" when the path may not hold the attempt's checkout, dirty, unpushed (only
# the branch holds HEAD's commits), detached (HEAD's commits are found elsewhere; the branch is
# judged on its own), or ok.
p=$1; br=$2
o=$(occupant "$1" "$3" "$2")
case $o in "") ;; unconfirmed) echo unconfirmed; exit ;; *) echo "other $o"; exit ;; esac
g() { git -C "$p" "$@" 2>/dev/null; }
if [ -n "$(g status --porcelain)" ]; then echo dirty; exit; fi
# Remote-tracking refs and origin's default branch count only after a fetch in this pass answered.
elsewhere() {
  [ -n "$(g for-each-ref --contains HEAD --format='%(refname)' refs/heads/ | grep -vx "refs/heads/$br")" ] && return
  g fetch -q --prune origin || return 1
  [ -n "$(g for-each-ref --contains HEAD refs/remotes/)" ] || merged HEAD
}
on=$(g symbolic-ref -q HEAD)
if elsewhere; then if [ -n "$on" ]; then echo ok; else echo detached; fi
else echo unpushed; fi
