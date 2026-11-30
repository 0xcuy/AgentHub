#!/usr/bin/env bash
# AgentHub browser smoke test.
#
# Checks the pages a browser loads from a running AgentHub server:
#   1. Landing page /            -> HTTP 200, body mentions "AgentHub"
#   2. Status endpoint /status.json -> HTTP 200, body is valid JSON
#   3. Status dashboard /status  -> HTTP 200
#
# Any non-200 response (or a body check failing) exits non-zero, so this is
# safe to wire into CI.
#
# Usage:
#   AGHUB_BASE_URL="http://localhost:3000" ./tests/e2e/browser_smoke.sh
#
# AGHUB_BASE_URL defaults to http://localhost:3000 (the server's default
# port). Requires curl, plus python3 for JSON validation.

set -euo pipefail

AGHUB_BASE_URL="${AGHUB_BASE_URL:-http://localhost:3000}"

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

# GET a path and return its HTTP status code. Connection failures are
# reported as code 000 so the caller can print a clear message (and keep
# set -e from aborting mid-check without diagnostics).
http_code() {
  curl -s -o /dev/null -w '%{http_code}' "$AGHUB_BASE_URL$1" || true
}

# GET a path and return the response body.
http_body() {
  curl -sf "$AGHUB_BASE_URL$1"
}

require_200() {
  local path="$1"
  local code
  code="$(http_code "$path")"
  [ "$code" = "200" ] || fail "GET $path: expected HTTP 200, got $code"
  echo "ok: GET $path -> 200"
}

echo "AgentHub browser smoke test against $AGHUB_BASE_URL"

# 1. Landing page: 200 and must mention "AgentHub".
require_200 "/"
landing="$(http_body "/")" || fail "GET /: request failed"
# Note: grep via here-string, not a pipe: with pipefail, `grep -q` exiting
# early would SIGPIPE the writer and fail the pipeline spuriously.
grep -q "AgentHub" <<<"$landing" || fail "GET /: body does not contain 'AgentHub'"
echo "ok: GET / body contains 'AgentHub'"

# 2. Status endpoint: 200 and valid JSON.
require_200 "/status.json"
status_body="$(http_body "/status.json")" || fail "GET /status.json: request failed"
printf '%s' "$status_body" | python3 -c 'import json,sys; json.load(sys.stdin)' \
  || fail "GET /status.json: body is not valid JSON"
echo "ok: GET /status.json body is valid JSON"

# 3. Status dashboard page: 200.
require_200 "/status"

echo "PASS: all browser smoke checks passed"
