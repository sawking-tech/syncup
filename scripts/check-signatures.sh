#!/usr/bin/env bash
# Fails when a commit that reached a protected branch lost its signature.
#   scripts/check-signatures.sh <branch> <base commit or sha>
set -euo pipefail

branch="$1"
base="$2"

commits=$(git rev-list "$base..origin/$branch" 2>/dev/null || git rev-list "$base..$branch")
[ -n "$commits" ] || { echo "nothing on $branch after $base to check"; exit 0; }

unsigned=""
while read -r sha; do
    [ -n "$sha" ] || continue
    if ! git cat-file commit "$sha" | grep -qi '^gpgsig'; then
        unsigned+="    ${sha:0:7} $(git log -1 --format='%s' "$sha")"$'\n'
    fi
done <<< "$commits"

if [ -n "$unsigned" ]; then
    echo "::error::$branch carries commits without a signature:"
    printf '%s' "$unsigned"
    echo "Merge pull requests by fast-forward through promote.yml so signatures and CI SHAs stay intact."
    exit 1
fi

echo "$branch: every commit after $base keeps its signature"
