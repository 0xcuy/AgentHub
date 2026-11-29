#!/usr/bin/env bash
# Restore the AgentHub SQLite database from a backup made by scripts/backup.sh.
# Usage: scripts/restore.sh <backup-file.sql>
# The ledger key saved beside the dump (<backup-file.sql>.ledger.key, or
# LEDGER_KEY=<path>) is installed where the server reads it. Without one, the
# key the server already uses must match the backup's signed ledger.
set -euo pipefail
cd "$(dirname "$0")/.."

file="${1:?usage: scripts/restore.sh <backup-file.sql>}"
[[ -f "$file" ]] || { echo "no such file: $file" >&2; exit 1; }
key="${LEDGER_KEY:-$file.ledger.key}"

staged=/data/aghub.db.restore
staged_key=/data/aghub.db.restore.ledger.key
crun() { docker compose run --rm -T --entrypoint "" "$@"; }
# `timeout` inside the container bounds every binary call; an image that
# predates check-ledger-key would otherwise start a long-lived server.
check_key() {
    local opts=()
    while [[ $# -gt 0 && $1 == -e ]]; do opts+=("$1" "$2"); shift 2; done
    crun "${opts[@]}" aghub timeout 60 /usr/local/bin/aghub check-ledger-key "$@"
}

# Preflight while the service is still running: the image must understand
# check-ledger-key (probe runs against a throwaway DB path).
probe="$(crun -e AGHUB_DB=/tmp/probe.db aghub timeout 10 /usr/local/bin/aghub check-ledger-key --probe 2>/dev/null || true)"
if [[ "$probe" != "check-ledger-key supported" ]]; then
    echo "this image predates ledger-key checks; rebuild it first (docker compose build aghub). Nothing was changed." >&2
    exit 1
fi
dest="$(check_key --key-path)"
if [[ -f "$key" && "$dest" == env ]]; then
    echo "AGHUB_LEDGER_KEY is set, so $key will not be installed; the configured key must match the backup" >&2
fi

cleanup() { crun aghub sh -c "rm -f $staged $staged-wal $staged-shm $staged_key" || true; }
docker compose stop aghub
# Stage everything next to the live files first; inputs are streamed over
# stdin so host-side owner-only permissions don't matter in the container.
crun aghub sh -c "rm -f $staged $staged-wal $staged-shm $staged_key && sqlite3 $staged" < "$file"
key_env=()
if [[ -f "$key" && "$dest" != env ]]; then
    crun aghub sh -c "umask 077 && cat > $staged_key" < "$key"
    key_env=(-e "AGHUB_LEDGER_KEY_FILE=$staged_key")
fi
if ! check_key "${key_env[@]}" "$staged"; then
    cleanup
    docker compose start aghub
    echo "restore aborted: no ledger key matching $file (pass LEDGER_KEY=<path>); live database unchanged" >&2
    exit 1
fi
# Install the verified key at the exact path startup reads ($dest), keeping
# the previous one; it is copied first so a write failure aborts before the
# live database is touched.
if [[ ${#key_env[@]} -gt 0 ]]; then
    if ! crun -e DEST="$dest" aghub sh -c "umask 077 && cp $staged_key \"\$DEST.restore-tmp\""; then
        cleanup
        docker compose start aghub
        echo "restore aborted: cannot write ledger key to $dest; live database unchanged" >&2
        exit 1
    fi
fi
crun -e DEST="$dest" aghub sh -c "rm -f /data/aghub.db /data/aghub.db-wal /data/aghub.db-shm \
    && mv $staged /data/aghub.db \
    && if [ -f \"\$DEST.restore-tmp\" ]; then
           { [ ! -f \"\$DEST\" ] || mv -f \"\$DEST\" \"\$DEST.pre-restore\"; } && mv \"\$DEST.restore-tmp\" \"\$DEST\";
       fi \
    && rm -f $staged_key && echo 'restore complete'"
docker compose start aghub
docker compose ps
