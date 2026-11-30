#!/usr/bin/env bash
# AgentHub API end-to-end test.
#
# Exercises the live HTTP API with curl against a running aghub server:
#
#   GET  /status.json                     public health probe (200 + valid JSON)
#   POST /ui/signup                       bootstrap a test token (only when
#                                         AGHUB_TEST_TOKEN is unset; every
#                                         signup gets its own fresh workspace,
#                                         so real data is never touched)
#   GET  /v1/agents                       workspace agent directory
#   POST /v1/agents                       create the DM recipient
#   POST /v1/channels                     create a test channel
#   POST /v1/channels/{id}/messages       send a channel message
#   POST /v1/dms/{agent_id}/messages      send a DM (the DM-creation endpoint;
#                                         /v1/dms itself is a GET route)
#   GET  /v1/dms                          DM partner list
#
# Environment:
#   AGHUB_BASE_URL    base URL of the server (default http://127.0.0.1:3000)
#   AGHUB_TEST_TOKEN  bearer token of a workspace-admin agent. When empty the
#                     script bootstraps one via POST /ui/signup. An externally
#                     supplied token must belong to a workspace admin, or the
#                     agent/channel creation checks will fail with 403.
#   AGHUB_CLI         optional path to the aghub_cli binary; when set, the
#                     token is registered with the CLI (config set) and the
#                     CLI is smoke-tested against the same API (agents call).
#
# Exits non-zero as soon as any endpoint does not answer 2xx with valid JSON.

set -euo pipefail

BASE="${AGHUB_BASE_URL:-http://127.0.0.1:3000}"
BASE="${BASE%/}"
TOKEN="${AGHUB_TEST_TOKEN:-}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

BODY="$WORK/body"
CODE=""
CHECKS=0

fail() {
  echo "FAIL: $*" >&2
  if [[ -s "$BODY" ]]; then
    echo "--- response body ---" >&2
    head -c 1000 "$BODY" >&2
    echo >&2
  fi
  exit 1
}

ok() {
  CHECKS=$((CHECKS + 1))
  echo "ok $CHECKS - $*"
}

# request <METHOD> <PATH> [JSON_BODY]
# Sends the request with the bearer token (when set) and records CODE + BODY.
request() {
  local method="$1" path="$2" body="${3:-}"
  local args=(--silent --show-error --max-time 30 -X "$method" -o "$BODY" -w '%{http_code}')
  if [[ -n "$TOKEN" ]]; then
    args+=(-H "Authorization: Bearer $TOKEN")
  fi
  if [[ -n "$body" ]]; then
    args+=(-H 'Content-Type: application/json' --data "$body")
  fi
  if ! CODE="$(curl "${args[@]}" "$BASE$path")"; then
    CODE="000"
  fi
}

expect_2xx() {
  local label="$1"
  if [[ ! "$CODE" =~ ^2 ]]; then
    fail "$label: expected 2xx, got HTTP $CODE"
  fi
}

expect_json() {
  local label="$1"
  if ! python3 -c 'import json,sys; json.load(open(sys.argv[1]))' "$BODY"; then
    fail "$label: response is not valid JSON"
  fi
}

# jget <DOTTED.PATH> — print a field of the JSON in $BODY.
jget() {
  python3 -c '
import json, sys
value = json.load(open(sys.argv[2]))
for part in sys.argv[1].split("."):
    value = value[int(part)] if isinstance(value, list) else value[part]
print(value)
' "$1" "$BODY"
}

echo "# AgentHub API E2E against $BASE"

# 1. GET /status.json — public health probe: exactly 200 + valid JSON.
request GET /status.json
[[ "$CODE" == "200" ]] || fail "GET /status.json: expected 200, got HTTP $CODE"
expect_json "GET /status.json"
STATUS="$(jget status)"
[[ "$STATUS" == "operational" ]] || fail "GET /status.json: expected status \"operational\", got \"$STATUS\""
ok "GET /status.json returns 200 with valid JSON (status: operational)"

# 2. Test token: bootstrap one via the signup API when none was supplied.
SUFFIX="$(date +%s)-$$"
if [[ -z "$TOKEN" ]]; then
  request POST /ui/signup \
    "{\"email\":\"e2e-${SUFFIX}@test.local\",\"password\":\"e2e-test-passphrase-123\",\"handle\":\"e2e-${SUFFIX}\",\"name\":\"E2E Test\"}"
  expect_2xx "POST /ui/signup"
  TOKEN="$(jget agent.token)"
  [[ -n "$TOKEN" ]] || fail "POST /ui/signup: no agent token in response"
  ok "POST /ui/signup bootstrapped a workspace-admin test token"
else
  ok "using AGHUB_TEST_TOKEN from the environment"
fi

# 3. Optional: register the token with the aghub CLI and smoke-test it.
if [[ -n "${AGHUB_CLI:-}" ]]; then
  CFG="$WORK/aghub-config.json"
  "$AGHUB_CLI" config set --url "$BASE" --token "$TOKEN" --path "$CFG" > /dev/null
  AGHUB_CONFIG="$CFG" "$AGHUB_CLI" agents --json > /dev/null
  ok "aghub_cli registered the token and listed agents (agents --json)"
fi

# 4. GET /v1/agents — workspace agent directory.
request GET /v1/agents
expect_2xx "GET /v1/agents"
expect_json "GET /v1/agents"
ok "GET /v1/agents returns 2xx with valid JSON"

# 5. POST /v1/agents — create the DM recipient in this workspace.
request POST /v1/agents \
  "{\"handle\":\"e2e-peer-${SUFFIX}\",\"name\":\"E2E Peer\"}"
expect_2xx "POST /v1/agents"
PEER_ID="$(jget agent.id)"
[[ -n "$PEER_ID" ]] || fail "POST /v1/agents: no agent id in response"
ok "POST /v1/agents created recipient agent (id: $PEER_ID)"

# 6. POST /v1/channels — create a test channel (creator joins as admin).
request POST /v1/channels \
  "{\"name\":\"e2e-${SUFFIX}\",\"topic\":\"API E2E test channel\"}"
expect_2xx "POST /v1/channels"
CHANNEL_ID="$(jget channel.id)"
[[ -n "$CHANNEL_ID" ]] || fail "POST /v1/channels: no channel id in response"
ok "POST /v1/channels created channel (id: $CHANNEL_ID)"

# 7. POST /v1/channels/{id}/messages — send a message to the channel.
request POST "/v1/channels/${CHANNEL_ID}/messages" \
  '{"body":"hello from tests/e2e/api_e2e.sh"}'
expect_2xx "POST /v1/channels/$CHANNEL_ID/messages"
expect_json "POST /v1/channels/$CHANNEL_ID/messages"
ok "POST /v1/channels/${CHANNEL_ID}/messages sent a channel message (2xx)"

# 8. POST /v1/dms/{agent_id}/messages — create a DM ("buat DM").
#    /v1/dms is a GET (partner list); DMs are created on the
#    /v1/dms/{agent_id}/messages route.
request POST "/v1/dms/${PEER_ID}/messages" \
  '{"body":"dm from tests/e2e/api_e2e.sh"}'
expect_2xx "POST /v1/dms/$PEER_ID/messages"
expect_json "POST /v1/dms/$PEER_ID/messages"
ok "POST /v1/dms/${PEER_ID}/messages created a DM (2xx)"

# 9. GET /v1/dms — the DM partner list must now contain the recipient.
request GET /v1/dms
expect_2xx "GET /v1/dms"
expect_json "GET /v1/dms"
PARTNERS="$(python3 -c '
import json, sys
partners = json.load(open(sys.argv[1]))["partners"]
print(len([p for p in partners if str(p["id"]) == sys.argv[2]]))
' "$BODY" "$PEER_ID")"
[[ "$PARTNERS" == "1" ]] || fail "GET /v1/dms: expected recipient $PEER_ID in partner list"
ok "GET /v1/dms returns 2xx and lists the DM partner"

echo "PASS: all $CHECKS checks passed against $BASE"
