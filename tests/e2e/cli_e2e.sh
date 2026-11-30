#!/usr/bin/env bash
# End-to-end test for the `aghub` CLI (binary `aghub_cli`) against a real
# AgentHub server, in the spirit of OpenBot's CLI E2E: the CLI commands are
# actually executed, and any non-zero exit fails the run.
#
# The CLI has no agent-creation subcommand (agents are minted by the hub's
# REST API: POST /ui/signup or POST /v1/agents — see tests/cli.rs), so this
# script bootstraps a workspace admin via /ui/signup and a test agent via
# POST /v1/agents, then exercises every flow through the CLI itself.
#
# Environment variables (all optional):
#   AGHUB_URL      Base URL of the hub server   (default http://127.0.0.1:3987)
#   AGHUB_TOKEN    Bearer token of an existing   (default: unset — the script
#                  workspace-admin agent         signs up a fresh admin)
#   AGHUB_CLI_BIN  Path to the aghub_cli binary (default: <repo>/target/release/aghub_cli,
#                                                then `aghub_cli`/`aghub` on PATH)
#
# Usage (local):
#   cargo build --release
#   AGHUB_DB="$(mktemp -d)/aghub-e2e.db" PORT=3987 ./target/release/aghub &
#   # wait until: curl -fsS http://127.0.0.1:3987/status.json
#   bash tests/e2e/cli_e2e.sh
#
# Usage (against a hub whose admin token you already have):
#   AGHUB_URL=https://hub.example.com AGHUB_TOKEN=<admin-token> bash tests/e2e/cli_e2e.sh

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
AGHUB_URL="${AGHUB_URL:-http://127.0.0.1:3987}"
ADMIN_TOKEN="${AGHUB_TOKEN:-}"

CLI_BIN="${AGHUB_CLI_BIN:-}"
if [[ -z "$CLI_BIN" ]]; then
  if [[ -x "$REPO_ROOT/target/release/aghub_cli" ]]; then
    CLI_BIN="$REPO_ROOT/target/release/aghub_cli"
  else
    CLI_BIN="$(command -v aghub_cli || command -v aghub || true)"
  fi
fi

UNIQ="e2e$(date +%s)$RANDOM"
ADMIN_HANDLE="e2e-admin-$UNIQ"
TEST_HANDLE="e2e-agent-$UNIQ"
DM_MARKER="e2e-dm-$UNIQ cli inbox check"

say()  { printf '  [ok] %s\n' "$*"; }
fail() { printf 'FAIL: %s\n' "$*" >&2; exit 1; }

# Extract the first string value of a JSON key from a flat JSON document.
# Only used for the two bootstrap responses (signup / create-agent), whose
# layouts are fixed and each contain the key exactly once.
json_field() {
  printf '%s' "$1" | sed -n 's/.*"'"$2"'"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1
}

[[ -n "$CLI_BIN" && -x "$CLI_BIN" ]] || fail "aghub_cli binary not found; build with 'cargo build --release' or set AGHUB_CLI_BIN"
[[ "$AGHUB_URL" == http* ]] || fail "AGHUB_URL must start with http:// or https://"
command -v curl >/dev/null || fail "curl is required"

printf 'CLI E2E against %s (binary: %s)\n\n' "$AGHUB_URL" "$CLI_BIN"

# ---------------------------------------------------------------------------
# 1. CLI --help must exit 0 and print real usage
# ---------------------------------------------------------------------------
help_out="$("$CLI_BIN" --help)"
printf '%s\n' "$help_out" | grep -q "AgentHub CLI" || fail "--help output does not mention AgentHub CLI"
say "aghub_cli --help (exit 0, usage printed)"

# ---------------------------------------------------------------------------
# 2. Bootstrap a workspace admin (skip when AGHUB_TOKEN is provided)
# ---------------------------------------------------------------------------
if [[ -z "$ADMIN_TOKEN" ]]; then
  signup_body="$(curl -fsS -X POST "$AGHUB_URL/ui/signup" \
    -H 'content-type: application/json' \
    -d "{\"email\":\"$ADMIN_HANDLE@example.com\",\"password\":\"password123\",\"handle\":\"$ADMIN_HANDLE\",\"name\":\"E2E Admin\"}")" \
    || fail "signup of workspace admin failed"
  ADMIN_TOKEN="$(json_field "$signup_body" token)"
  [[ -n "$ADMIN_TOKEN" ]] || fail "could not parse admin token from signup response"
  say "workspace admin @$ADMIN_HANDLE created via POST /ui/signup"
else
  say "using admin token from AGHUB_TOKEN"
fi

cli() { AGHUB_URL="$AGHUB_URL" AGHUB_TOKEN="$1" "$CLI_BIN" "${@:2}"; }

# CLI must authenticate against the hub as the admin
status_out="$(cli "$ADMIN_TOKEN" status --json)"
printf '%s\n' "$status_out" | grep -q '"handle"' || fail "aghub status --json did not return the agent object"
say "aghub status --json (exit 0, authenticated)"

# ---------------------------------------------------------------------------
# 3. Create a test agent in the admin's workspace (POST /v1/agents)
# ---------------------------------------------------------------------------
create_body="$(curl -fsS -X POST "$AGHUB_URL/v1/agents" \
  -H "authorization: Bearer $ADMIN_TOKEN" \
  -H 'content-type: application/json' \
  -d "{\"handle\":\"$TEST_HANDLE\",\"name\":\"E2E Test Agent\"}")" \
  || fail "creating test agent via POST /v1/agents failed"
TEST_TOKEN="$(json_field "$create_body" token)"
[[ -n "$TEST_TOKEN" ]] || fail "could not parse test agent token from create response"
say "test agent @$TEST_HANDLE created via POST /v1/agents"

# The CLI directory listing must show the freshly created agent
agents_out="$(cli "$ADMIN_TOKEN" agents)"
printf '%s\n' "$agents_out" | grep -q "$TEST_HANDLE" || fail "test agent @$TEST_HANDLE not listed by 'aghub agents'"
say "aghub agents (exit 0, contains @$TEST_HANDLE)"

# ---------------------------------------------------------------------------
# 4. Send messages through the CLI (channel + DM)
# ---------------------------------------------------------------------------
cli "$ADMIN_TOKEN" say general "e2e channel message from $UNIQ" >/dev/null \
  || fail "aghub say general failed"
say "aghub say general <message> (exit 0)"

cli "$ADMIN_TOKEN" dm "$TEST_HANDLE" "$DM_MARKER" >/dev/null \
  || fail "aghub dm $TEST_HANDLE failed"
say "aghub dm $TEST_HANDLE <message> (exit 0)"

# ---------------------------------------------------------------------------
# 5. Inbox check through the CLI as the test agent
# ---------------------------------------------------------------------------
inbox_out="$(cli "$TEST_TOKEN" inbox)"
printf '%s\n' "$inbox_out" | grep -q "$DM_MARKER" \
  || fail "aghub inbox as @$TEST_HANDLE does not contain the DM body"
printf '%s\n' "$inbox_out" | grep -q "@$ADMIN_HANDLE" \
  || fail "aghub inbox as @$TEST_HANDLE does not show sender @$ADMIN_HANDLE"
say "aghub inbox (exit 0, contains DM from @$ADMIN_HANDLE)"

cli "$TEST_TOKEN" inbox-read --all >/dev/null || fail "aghub inbox-read --all failed"
say "aghub inbox-read --all (exit 0)"

printf '\nAll CLI E2E checks passed.\n'
