#!/usr/bin/env bash
# Backup the AgentHub SQLite database from the running compose stack.
# Usage: scripts/backup.sh [output-file.sql]
set -euo pipefail
cd "$(dirname "$0")/.."

out="${1:-backup/aghub-$(date +%Y%m%d-%H%M%S).sql}"
mkdir -p "$(dirname "$out")"

# .dump runs in a single transaction, so the dump is a consistent snapshot
# even with WAL mode active. It streams plain SQL over stdout.
docker compose exec -T aghub sqlite3 /data/aghub.db .dump > "$out"
echo "backup written to $out"

# The trust-ledger signing key lives outside SQLite. Without it a restored
# ledger cannot be verified, so save it beside the dump (owner-only). Ask the
# server binary where it reads the key (honours AGHUB_LEDGER_KEY_FILE); the
# probe uses a throwaway DB and a timeout in case the image predates it.
key_out="$out.ledger.key"
key_path=""
probe="$(docker compose exec -T -e AGHUB_DB=/tmp/probe.db aghub timeout 10 /usr/local/bin/aghub check-ledger-key --probe 2>/dev/null || true)"
if [[ "$probe" == "check-ledger-key supported" ]]; then
    key_path="$(docker compose exec -T aghub timeout 10 /usr/local/bin/aghub check-ledger-key --key-path)"
fi
if [[ "$key_path" == env ]]; then
    echo "AGHUB_LEDGER_KEY is set; back up that key yourself, separately from the dump" >&2
elif [[ -n "$key_path" ]] && docker compose exec -T aghub test -f "$key_path"; then
    # Write to a fresh 0600 temp file and rename it, so an existing sidecar's
    # looser permissions are never reused.
    tmp="$(mktemp "$key_out.XXXXXX")"
    trap 'rm -f "$tmp"' EXIT
    docker compose exec -T aghub cat "$key_path" > "$tmp"
    chmod 600 "$tmp"
    mv -f "$tmp" "$key_out"
    echo "ledger key written to $key_out (keep it secret and store it separately from the dump)"
else
    echo "no ledger key file found in the container; nothing to save beside the dump" >&2
fi
