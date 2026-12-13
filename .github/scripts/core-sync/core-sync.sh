#!/usr/bin/env bash
# Replays the shared core (dsx/) and AGENTS.md commits of one repository onto another.
#
# DSA (desktop-subsystem-for-android) and DSX (desktop-subsystem-for-everything) both
# carry dsx/ and AGENTS.md and keep them identical. Run inside a clone of the repository the
# changes come from: it takes the commits in BEFORE..AFTER that touched those paths and
# replays them, limited to those paths, on a new branch of DEST_DIR. Commits that came from
# DEST in the first place carry a Core-Sync-From trailer and are skipped, so a change never
# echoes back, and a commit whose change DEST already has is dropped as empty.
#
# Usage: core-sync.sh BEFORE AFTER DEST_DIR FROM_NAME
#   DEST_DIR   the repository the commits go to, with its base branch checked out
#   FROM_NAME  dsa or dsx, the repository the commits come from, written into the trailer
# It prints the branch it made, or nothing when there is nothing to carry. A commit that
# does not apply stops the replay; the commits that did apply stay on the branch and the
# rest are listed on stderr, with exit status 2.
set -euo pipefail

before="$1" after="$2" peer="$3" self="$4"  # peer: DEST_DIR, self: FROM_NAME
paths=(dsx AGENTS.md)

if [[ -z "$before" || "$before" =~ ^0+$ ]] || ! git cat-file -e "$before^{commit}" 2>/dev/null; then
  before="$(git rev-parse "$after^")"
fi

commits=()
while read -r c; do
  [[ -z "$c" ]] && continue
  if git log -1 --format=%B "$c" | grep -q '^Core-Sync-From: '; then continue; fi
  commits+=("$c")
done < <(git log --reverse --no-merges --format=%H "$before..$after" -- "${paths[@]}")

(( ${#commits[@]} )) || exit 0

branch="core-sync/from-$self"
git -C "$peer" switch -q -C "$branch"
start="$(git -C "$peer" rev-parse HEAD)"
failed=()
for c in "${commits[@]}"; do
  if (( ${#failed[@]} )); then failed+=("$c"); continue; fi
  head="$(git -C "$peer" rev-parse HEAD)"
  if git format-patch -1 --stdout "$c" -- "${paths[@]}" | git -C "$peer" am -3 --empty=drop -q >&2; then
    if [[ "$(git -C "$peer" rev-parse HEAD)" != "$head" ]]; then
      git -C "$peer" commit -q --amend --no-edit --trailer "Core-Sync-From: $self@$c"
    fi
  else
    git -C "$peer" am --abort
    failed+=("$c")
  fi
done

if [[ "$(git -C "$peer" rev-parse HEAD)" != "$start" ]]; then
  echo "$branch"
fi
if (( ${#failed[@]} )); then
  printf 'did not apply on the peer, resolve by hand: %s\n' "${failed[@]}" >&2
  exit 2
fi
