#!/usr/bin/env bash
#
# Fails unless a fast-forward of <source> into <target> may proceed: every commit the move would bring is
# checked, not only the last one.
#
#   scripts/wait-for-checks.sh <repository> <target-branch> <source-branch> [<minutes>]
#
# The checks the target's protection names are the requirement, read from that branch. A commit whose
# required checks all reported success is green. A commit where some reported success and some were skipped
# is skipped: the skip says the commit did not touch what that check covers, so the commit cannot stand on
# its own. Trust passes down the chain: from the head backwards, the first green commit vouches for the
# skipped ones above it, and nothing else does. A red check, or a required check that never reported, stops
# the move at the commit it is on.
#
# Ten commits in a row whose required checks were all skipped indicate the branch was not run through a
# pull request, so the walk stops there.
#
# A push made with GITHUB_TOKEN does not go through the branch protection, so this script is the barrier a
# fast-forward leans on.
set -euo pipefail

repository="$1" target="$2" source="$3" minutes="${4:-40}"

limit=10

fail() { echo "::error::$1"; exit 1; }

# One line per check of a commit: "<name>\t<status>\t<conclusion>"; a check not started has no conclusion.
checks() {
    gh api "repos/$repository/commits/$1/check-runs?per_page=100" --paginate 2>/dev/null \
        | jq -r -s '.[].check_runs[] | "\(.name)\t\(.status)\t\(.conclusion // "-")"' \
        | tr -d '\r'
}

git fetch -q origin "+refs/heads/$target:refs/remotes/origin/$target" "+refs/heads/$source:refs/remotes/origin/$source" \
    || fail "cannot read $target and $source from origin"
git merge-base --is-ancestor "origin/$target" "origin/$source" \
    || fail "$target is not an ancestor of $source: the move cannot be a fast-forward; rebase $source onto $target"

mapfile -t commits < <(git rev-list --reverse "origin/$target..origin/$source")
[ "${#commits[@]}" -gt 0 ] || fail "$source carries nothing that $target does not have"

echo "$source brings ${#commits[@]} commit(s) into $target"

# Check every commit object for a signature header directly rather than %G?, because a CI runner
# without a keyring or allowedSignersFile cannot verify an SSH signature and reports %G? as N.
for sha in "${commits[@]}"; do
    if ! git cat-file commit "$sha" | grep -qi '^gpgsig'; then
        fail "${sha:0:7} carries no signature. Merge by fast-forward through promote.yml and keep every commit signed."
    fi
done
echo "all ${#commits[@]} commit(s) carry a signature"

if ! required=$(gh api "repos/$repository/rules/branches/$target" \
    --jq '.[] | select(.type == "required_status_checks") | .parameters.required_status_checks[].context' 2>/dev/null); then
    fail "cannot read the rules of $target: the branch-rules endpoint did not answer"
fi
[ -n "$required" ] || fail "the protection of $target names no required status checks: a green head cannot be told from a red one"
echo "the protection of $target names $(grep -c . <<< "$required") check(s)"

verdict() {
    local sha="$1" output missing="" red="" notgreen="" running=0
    output=$(checks "$sha")
    while read -r name; do
        [ -n "$name" ] || continue
        line=$(awk -F'\t' -v n="$name" '$1 == n' <<< "$output" | head -1)
        if [ -z "$line" ]; then
            missing+="    $name: not started"$'\n'
            continue
        fi
        status=$(cut -f2 <<< "$line") conclusion=$(cut -f3 <<< "$line")
        if [ "$status" != "completed" ]; then
            running=1
            continue
        fi
        case "$conclusion" in
            success) ;;
            skipped|neutral) notgreen+="    $name: $conclusion"$'\n' ;;
            *) red+="    $name: $conclusion"$'\n' ;;
        esac
    done <<< "$required"

    # A red non-required check also blocks the move, ignoring jobs of promote.yml itself.
    while IFS=$'\t' read -r name status conclusion; do
        [ -n "$name" ] || continue
        grep -qxF "$name" <<< "$required" && continue
        case "$name" in
            "Check and fast-forward") continue ;;
        esac
        if [ "$status" = "completed" ] && [ "$conclusion" != "success" ] && [ "$conclusion" != "skipped" ] && [ "$conclusion" != "neutral" ]; then
            red+="    $name: $conclusion (not required)"$'\n'
        elif [ "$status" != "completed" ]; then
            running=1
        fi
    done <<< "$output"

    [ -n "$red" ] && { printf 'red\n%s' "$red"; return; }
    [ -n "$missing" ] && { printf 'incomplete\n%s' "$missing"; return; }
    [ "$running" -eq 1 ] && { printf 'running\n'; return; }
    [ -n "$notgreen" ] && { printf 'skipped\n%s' "$notgreen"; return; }
    printf 'green\n'
}

# Reject any intermediate commit that already carries a failing check run, even if the head is green.
for (( i=0; i<${#commits[@]}-1; i++ )); do
    sha=${commits[$i]} short=${sha:0:7}
    output=$(checks "$sha")
    bad=""
    while IFS=$'\t' read -r name status conclusion; do
        [ -n "$name" ] || continue
        case "$name" in
            "Check and fast-forward") continue ;;
        esac
        if [ "$status" = "completed" ] && [ "$conclusion" != "success" ] && [ "$conclusion" != "skipped" ] && [ "$conclusion" != "neutral" ]; then
            bad+="    $name: $conclusion"$'\n'
        fi
    done <<< "$output"
    if [ -n "$bad" ]; then
        echo "::error::intermediate commit $short carries a failing check (squash or fix history before promote):"
        printf '%s' "$bad"
        exit 1
    fi
done

span=0
for (( i=${#commits[@]}-1; i>=0; i-- )); do
    sha=${commits[$i]} short=${sha:0:7}

    for minute in $(seq 1 "$minutes"); do
        result=$(verdict "$sha")
        state=${result%%$'\n'*}
        [ "$state" = "running" ] || break
        [ "$minute" -lt "$minutes" ] || fail "checks of $short are still running after $minutes minute(s)"
        sleep 60
    done
    detail=${result#*$'\n'}

    case "$state" in
        green)
            echo "$short: green, the $((${#commits[@]} - 1 - i)) commit(s) above it are vouched for"
            exit 0
            ;;
        skipped)
            span=$((span + 1))
            if [ "$span" -gt "$limit" ]; then
                fail "$short is skipped, and $span commit(s) above it bring no green check: too long a chain to trust. Open a pull request on this branch so the checks run on it, then run this again."
            fi
            echo "$short: skipped, looking below it"
            ;;
        red)
            echo "::error::$short did not pass:"
            printf '%s' "$detail"
            exit 1
            ;;
        incomplete)
            echo "::error::$short has required checks that never reported:"
            printf '%s' "$detail"
            exit 1
            ;;
    esac
done

fail "no commit of $source carries a green check: open a pull request on the branch so the checks run on it, then run this again"
