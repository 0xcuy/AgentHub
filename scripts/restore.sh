#!/usr/bin/env bash
# Restore the AgentHub SQLite database from a backup made by scripts/backup.sh.
# Usage: scripts/restore.sh <backup-file.sql>
# The ledger key saved beside the dump (<backup-file.sql>.ledger.key, or
# LEDGER_KEY=<path>) is restored too. Without one, the key already on the
# volume (or AGHUB_LEDGER_KEY) must match the backup's signed ledger.
set -euo pipefail
cd "$(dirname "$0")/.."

file="${1:?usage: scripts/restore.sh <backup-file.sql>}"
[[ -f "$file" ]] || { echo "no such file: $file" >&2; exit 1; }
key="${LEDGER_KEY:-$file.ledger.key}"

staged=/data/aghub.db.restore
staged_key=/data/aghub.db.restore.ledger.key
crun() { docker compose run --rm -T --entrypoint "" "$@"; }
cleanup() { crun aghub sh -c "rm -f $staged $staged-wal $staged-shm $staged_key" || true; }

docker compose stop aghub
# Stage everything next to the live files first; inputs are streamed over
# stdin so host-side owner-only permissions don't matter in the container.
crun aghub sh -c "rm -f $staged $staged-wal $staged-shm $staged_key && sqlite3 $staged" < "$file"
key_env=()
if [[ -f "$key" ]]; then
    crun aghub sh -c "umask 077 && cat > $staged_key" < "$key"
    key_env=(-e "AGHUB_LEDGER_KEY_FILE=$staged_key")
fi
if ! crun "${key_env[@]}" aghub /usr/local/bin/aghub check-ledger-key "$staged"; then
    cleanup
    docker compose start aghub
    echo "restore aborted: no ledger key matching $file (pass LEDGER_KEY=<path>); live database unchanged" >&2
    exit 1
fi
crun aghub sh -c "rm -f /data/aghub.db /data/aghub.db-wal /data/aghub.db-shm \
    && mv $staged /data/aghub.db \
    && { [ ! -f $staged_key ] || mv $staged_key /data/aghub.db.ledger.key; } \
    && echo 'restore complete'"
docker compose start aghub
docker compose ps
