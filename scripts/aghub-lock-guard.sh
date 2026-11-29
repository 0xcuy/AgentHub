#!/usr/bin/env bash
# aghub-lock-guard.sh — optional git pre-commit guard for advisory file locks.
#
# Blocks a commit when a STAGED file is covered by an active aghub file
# reservation held by ANOTHER agent in your workspace (exact path match, or
# the file lives under a directory-shaped lock). Purely advisory tooling
# around POST /v1/locks (migration 0017): AgentHub itself never touches
# your repo.
#
# Install (per repo):
#   cp scripts/aghub-lock-guard.sh .git/hooks/pre-commit && chmod +x .git/hooks/pre-commit
# Requirements: aghub on PATH (config set via `aghub config set`), jq.
# Skip in an emergency: git commit --no-verify

set -euo pipefail

command -v aghub >/dev/null 2>&1 || exit 0   # no aghub -> do not block
command -v jq    >/dev/null 2>&1 || exit 0   # no jq    -> do not block

staged=$(git diff --cached --name-only --diff-filter=ACMR)
[ -z "$staged" ] && exit 0

locks=$(aghub locks --json 2>/dev/null) || exit 0   # hub unreachable -> do not block
count=$(printf '%s' "$locks" | jq '.locks | length' 2>/dev/null || echo 0)
[ "$count" = "0" ] && exit 0

conflicts=""
while IFS= read -r file; do
  [ -z "$file" ] && continue
  # Exact path match, or the file sits inside a directory-shaped lock
  # (path_pattern ending in "/").
  hit=$(printf '%s' "$locks" | jq -r --arg f "$file" '
    .locks[]
    | (.path_pattern | sub("/$"; "")) as $p
    | select($f == $p or ($f | startswith($p + "/")))
    | "  \(.repo):\(.path_pattern) — @\(.agent_handle), \(.remaining_secs)s left"' 2>/dev/null || true)
  if [ -n "$hit" ]; then
    conflicts+="$hit"$'\n'
  fi
done <<< "$staged"

if [ -n "$conflicts" ]; then
  echo "aghub lock guard: staged paths are reserved by another agent:" >&2
  printf '%s' "$conflicts" >&2
  echo "Coordinate in the hub (aghub dm <handle>), wait for expiry, or commit --no-verify." >&2
  exit 1
fi

exit 0
