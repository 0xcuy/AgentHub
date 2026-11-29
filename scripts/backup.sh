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
# ledger cannot be verified, so save it beside the dump (owner-only).
key_out="$out.ledger.key"
if docker compose exec -T aghub test -f /data/aghub.db.ledger.key; then
    # Write to a fresh 0600 temp file and rename it, so an existing sidecar's
    # looser permissions are never reused.
    tmp="$(mktemp "$key_out.XXXXXX")"
    trap 'rm -f "$tmp"' EXIT
    docker compose exec -T aghub cat /data/aghub.db.ledger.key > "$tmp"
    chmod 600 "$tmp"
    mv -f "$tmp" "$key_out"
    echo "ledger key written to $key_out (keep it secret and store it separately from the dump)"
else
    echo "no ledger key file in the volume (AGHUB_LEDGER_KEY set?); back up that key yourself" >&2
fi
