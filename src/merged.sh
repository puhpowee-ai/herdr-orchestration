# merged REV: REV's changes are in origin's default branch, also after a squash merge or a
# rebase. Merging REV into a commit of the default branch leaves that commit's tree unchanged:
# try the tip first, then first-parent commits since the fork that touch REV's files (later
# commits may have changed the same lines again, or reverted them; the changes stay in
# history). Needs g() to run git in the repository.
contains() { t=$(g merge-tree --write-tree "$1" "$2") && [ "$t" = "$(g rev-parse "$1^{tree}")" ]; }
merged() {
  local def fork c f files=()
  def=$(g rev-parse -q --verify 'refs/remotes/origin/HEAD^{commit}') || return 1
  contains "$def" "$1" && return 0
  fork=$(g merge-base "$def" "$1") || return 1
  while IFS= read -r -d '' f; do files+=(":(literal)$f"); done < <(g diff --name-only -z "$fork" "$1")
  [ "${#files[@]}" -gt 0 ] || return 1
  for c in $(g rev-list --first-parent --max-count=200 "$def" --not "$1" -- "${files[@]}"); do
    contains "$c" "$1" && return 0
  done
  return 1
}
