#!/usr/bin/env bash
# Backup the AgentHub SQLite database from the running compose stack.
# Usage: scripts/backup.sh [output-file.sql]
# Also saves the trust-ledger signing key as <output-file.sql>.ledger.key.
set -euo pipefail
cd "$(dirname "$0")/.."

out="${1:-backup/aghub-$(date +%Y%m%d-%H%M%S).sql}"
mkdir -p "$(dirname "$out")"
key_out="$out.ledger.key"
dexec() { docker compose exec -T "$@"; }

# The signing key lives outside SQLite; a signed ledger cannot be restored
# without it. Resolve where the server reads it before writing anything, and
# fail rather than publish a dump that can't be restored. The probe uses a
# throwaway DB and a timeout in case the image predates the command.
has_ledger="$(dexec aghub sqlite3 /data/aghub.db \
    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name IN ('audit_ledger','ledger_heads'))")"
probe="$(dexec -e AGHUB_DB=/tmp/probe.db aghub timeout 10 /usr/local/bin/aghub check-ledger-key --probe 2>/dev/null || true)"
key_path=""
key_location=""
if [[ "$probe" == "check-ledger-key supported" ]]; then
    key_location="$(dexec aghub timeout 10 /usr/local/bin/aghub check-ledger-key --key-path)"
    case "$key_location" in
        env) key_path=env ;;
        file:*) key_path="${key_location#file:}" ;;
        *) key_path="$key_location" ;;
    esac
elif [[ "$has_ledger" == 1 ]]; then
    echo "backup aborted: the database has a trust ledger but this image cannot report its signing key; rebuild it (docker compose up -d --build) and retry" >&2
    exit 1
fi
if [[ -n "$key_path" && "$key_path" != env ]] && ! dexec aghub test -f "$key_path"; then
    if [[ "$has_ledger" == 1 ]]; then
        echo "backup aborted: ledger signing key not found at $key_path" >&2
        exit 1
    fi
    key_path=""
fi

# .dump runs in a single transaction, so the dump is a consistent snapshot
# even with WAL mode active. Temp files + rename: nothing partial is left
# under the final names, and the key is always written fresh at 0600.
tmp_sql="$(mktemp "$out.XXXXXX")"
tmp_key=""
trap 'rm -f "$tmp_sql" ${tmp_key:+"$tmp_key"}' EXIT
dexec aghub sqlite3 /data/aghub.db .dump > "$tmp_sql"
if [[ -n "$key_path" && "$key_path" != env ]]; then
    tmp_key="$(mktemp "$key_out.XXXXXX")"
    dexec aghub cat "$key_path" > "$tmp_key"
    chmod 600 "$tmp_key"
    mv -f "$tmp_key" "$key_out"
    echo "ledger key written to $key_out (keep it secret and store it separately from the dump)"
elif [[ "$key_path" == env ]]; then
    echo "AGHUB_LEDGER_KEY is set; back up that key yourself, separately from the dump" >&2
fi
mv -f "$tmp_sql" "$out"
echo "backup written to $out"
