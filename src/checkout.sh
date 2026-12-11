# occupant PATH REPO BRANCH: what sits at PATH when it is not REPO's checkout of BRANCH; prints
# nothing when it is, and "unconfirmed" when REPO cannot be read. A detached HEAD counts as the
# branch's only at a commit the branch made: its tip, or one it holds that origin's default branch
# does not. Detached anywhere else, such as at origin's default branch, it may be someone's own
# checkout at the old path.
occupant() {
  local p=${1/#\~/$HOME} r=${2/#\~/$HOME} mine theirs top head at
  common() { (cd "$1" 2>/dev/null && cd "$(git rev-parse --git-common-dir 2>/dev/null)" 2>/dev/null && pwd -P); }
  mine=$(common "$r") || { echo unconfirmed; return; }
  theirs=$(common "$p") && top=$(git -C "$p" rev-parse --show-toplevel 2>/dev/null) &&
    [ "$(cd "$top" && pwd -P)" = "$(cd "$p" && pwd -P)" ] || { echo "a folder that is not a git checkout"; return; }
  [ "$mine" = "$theirs" ] || { echo "a checkout of another repository"; return; }
  if ! head=$(git -C "$p" symbolic-ref -q HEAD); then
    at=$(git -C "$p" rev-parse -q --verify HEAD) || at=
    [ -n "$at" ] && [ "$at" = "$(git -C "$r" rev-parse -q --verify "refs/heads/$3")" ] && return 0
    [ -n "$at" ] && git -C "$r" merge-base --is-ancestor "$at" "refs/heads/$3" 2>/dev/null &&
      ! git -C "$r" merge-base --is-ancestor "$at" refs/remotes/origin/HEAD 2>/dev/null && return 0
    echo "a detached checkout at ${at:0:12}"
    return 0
  fi
  [ "$head" = "refs/heads/$3" ] || echo "a checkout on branch ${head#refs/heads/}"
}
