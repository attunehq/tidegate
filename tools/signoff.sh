#!/usr/bin/env bash
# Checks the commit checked out here with every gate a change must pass, then signs off on it with
# gh-signoff (https://github.com/basecamp/gh-signoff): a `signoff` status on the commit, which main
# requires to merge. The checks run here, not in CI, so this is the only way to sign off: a bare
# `gh signoff` vouches for checks that never ran. On a failure it marks the commit failed instead,
# naming the step.
#
# The commit is what is checked, so the worktree must have nothing uncommitted, and the commit must
# be pushed, as the status is set on GitHub's copy. Needs what development needs (README.md):
# Node, pnpm, Rust, cargo-nextest, Docker, eph, and gh with the gh-signoff extension
# (`gh extension install basecamp/gh-signoff`).
set -euo pipefail
cd "$(dirname "$0")/.."

step=""

# Stops with `message`. Once the checks have started, it marks the commit failed too, naming the
# step, so the pull request shows which one broke.
fail() {
  echo "signoff: $*" >&2
  [ -z "$step" ] || gh signoff fail --commit "$head" --description "$step failed" >/dev/null 2>&1 || true
  exit 1
}

if ! gh signoff version >/dev/null 2>&1; then
  fail "needs gh and gh-signoff: gh extension install basecamp/gh-signoff"
fi

# `pnpm signoff --pr <number>`: a pull request from a fork. Its code never runs here; CI's `check`
# and `image` jobs run every gate on it instead. After a maintainer has read the change, this signs
# off on the pull request's head once both jobs passed on it. A fork's pull request runs the
# workflow as the fork wrote it, so one that changes `.github/` could pass by checking nothing, and
# is refused: a maintainer takes that change over on a branch here.
if [ "${1:-}" = "--pr" ]; then
  pr=${2:?usage: pnpm signoff --pr <number>}
  head=$(gh pr view "$pr" --json headRefOid --jq .headRefOid)
  [ "$(gh pr view "$pr" --json isCrossRepository --jq .isCrossRepository)" = true ] ||
    fail "#$pr isn't from a fork: check out its branch and run pnpm signoff"
  # Read whole, then searched: were it piped to `grep -q`, a match could end the pipe early, fail
  # `gh`, and so pass a change this must refuse.
  files=$(gh pr diff "$pr" --name-only) || fail "couldn't read which files #$pr changes"
  if grep -q '^\.github/' <<<"$files"; then
    fail "#$pr changes .github/, so its own CI can't vouch for it"
  fi
  for job in check image; do
    conclusion=$(gh api "repos/{owner}/{repo}/commits/$head/check-runs?check_name=$job" \
      --jq '[.check_runs[] | select(.app.slug == "github-actions")] | max_by(.started_at) | .conclusion // ""')
    [ "$conclusion" = success ] || fail "CI's $job job hasn't passed on #$pr's head $head: ${conclusion:-no run}"
  done
  gh signoff --commit "$head"
  echo "signoff: signed off on $head, #$pr's head, from CI's checks" >&2
  exit 0
fi

[ -z "$(git status --porcelain)" ] || fail "commit your changes first: the commit is what is checked"
head=$(git rev-parse HEAD)
[ -n "$(git branch --remotes --contains "$head")" ] ||
  fail "push your commit first: the status is set on GitHub's copy of it"

trap 'fail "$step failed"' ERR

run() {
  step=$1
  shift
  echo "signoff: $step" >&2
  "$@"
}

# The tests' Postgres: this worktree's, which eph starts if it isn't running, with Mailpit, which
# eph's environment names too.
run "postgres" eph up --role dep
eval "$(eph env)"
export DATABASE_URL
# Every build reads the committed query data (`.sqlx`), so one missing a query fails, as the image's
# build would.
export SQLX_OFFLINE=true

run "pnpm install" pnpm install --frozen-lockfile
run "cargo fmt" cargo fmt --all --check
run "clippy" cargo clippy --workspace --all-targets --locked -- -D warnings
run "cargo build" cargo build --workspace --all-targets --locked
run "Rust tests" cargo nextest run --workspace --locked
# The contract suite runs the binary the build above made.
run "pnpm check" env TIDEGATE_BIN=target/debug/tidegate pnpm check
run "image" tools/smoke-image.sh

# A step that changed a file checked something other than the commit.
step="clean worktree"
[ -z "$(git status --porcelain)" ] || fail "a check changed the worktree: $(git status --porcelain)"

step=""
gh signoff --commit "$head"
echo "signoff: signed off on $head" >&2
