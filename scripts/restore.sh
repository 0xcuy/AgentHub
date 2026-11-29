#!/usr/bin/env bash
# Restore the AgentHub SQLite database from a backup made by scripts/backup.sh.
# Usage: scripts/restore.sh <backup-file.sql>
# If the key the server already uses matches the backup's signed ledger, it is
# kept. Otherwise the key saved beside the dump (<backup-file.sql>.ledger.key,
# or LEDGER_KEY=<path>) is installed where the server reads it, which must be
# a regular file on the /data volume. Nothing live changes until the key the
# server will actually load has been verified against the staged database.
set -euo pipefail
cd "$(dirname "$0")/.."

file="${1:?usage: scripts/restore.sh <backup-file.sql>}"
[[ -f "$file" ]] || { echo "no such file: $file" >&2; exit 1; }
key="${LEDGER_KEY:-$file.ledger.key}"

staged=/data/aghub.db.restore
staged_key=/data/aghub.db.restore.ledger.key
rollback_db=/data/aghub.db.rollback
crun() { docker compose run --rm -T --entrypoint "" "$@"; }
# `timeout` bounds every binary call: an image that predates
# check-ledger-key would otherwise start a long-lived server.
check_key() {
    local opts=()
    while [[ $# -gt 0 && $1 == -e ]]; do opts+=("$1" "$2"); shift 2; done
    crun "${opts[@]}" aghub timeout 60 /usr/local/bin/aghub check-ledger-key "$@"
}
ledger_env_fingerprint() {
    # Hash only the secret value; never print key material on the host.
    if [[ "$1" == exec ]]; then
        local cid line key_hash key_file db_path
        cid="$(docker compose ps --all --quiet aghub | head -n 1)"
        [[ -n "$cid" ]] || return 1
        while IFS= read -r line; do
            case "$line" in
                AGHUB_LEDGER_KEY=*) key_hash="$(printf %s "${line#AGHUB_LEDGER_KEY=}" | sha256sum | awk '{print $1}')" ;;
                AGHUB_LEDGER_KEY_FILE=*) key_file="${line#AGHUB_LEDGER_KEY_FILE=}" ;;
                AGHUB_DB=*) db_path="${line#AGHUB_DB=}" ;;
            esac
        done < <(docker inspect -f '{{range .Config.Env}}{{println .}}{{end}}' "$cid")
        printf '%s\n%s\n%s\n' "${key_hash:-e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855}" "${key_file:-}" "${db_path:-}"
    else
        local cmd='printf "%s\n" "$(printf %s "${AGHUB_LEDGER_KEY-}" | sha256sum | awk "{print \$1}")" "${AGHUB_LEDGER_KEY_FILE-}" "${AGHUB_DB-}"'
        crun aghub sh -c "$cmd"
    fi
}

dest=""
key_replaced=0
db_replaced=0
rollback_key() {
    # A replacement key is valid only together with the replacement database.
    # If the database swap does not complete, put the original key back before
    # the exit trap restarts the service.
    if [[ "$key_replaced" == 1 && "$db_replaced" == 0 ]]; then
        crun -e DEST="$dest" aghub sh -c 'if [ -f "$DEST.pre-restore" ]; then mv -f "$DEST.pre-restore" "$DEST"; else rm -f "$DEST"; fi' || true
    fi
}
abort() {
    crun aghub sh -c "rm -f $staged $staged-wal $staged-shm $staged_key" || true
    echo "restore aborted: $*; live database unchanged" >&2
    exit 1
}

# Preflight while the service is still running.
probe="$(crun -e AGHUB_DB=/tmp/probe.db aghub timeout 10 /usr/local/bin/aghub check-ledger-key --probe 2>/dev/null || true)"
if [[ "$probe" != "check-ledger-key supported" ]]; then
    echo "this image predates ledger-key checks; rebuild it first (docker compose build aghub). Nothing was changed." >&2
    exit 1
fi
running_env="$(ledger_env_fingerprint exec)"
compose_env="$(ledger_env_fingerprint run)"
if [[ "$running_env" != "$compose_env" ]]; then
    echo "compose ledger environment differs from the existing container; docker compose start would use the old environment. Run docker compose up -d --force-recreate first or revert the compose edit. Nothing was changed." >&2
    exit 1
fi
key_location="$(check_key --key-path)"
case "$key_location" in
    env) dest=env ;;
    file:*) dest="${key_location#file:}" ;;
    *) dest="$key_location" ;;
esac

# From here on the service is stopped; always bring it back on exit, after
# rolling back a replacement key when the database replacement did not happen.
docker compose stop aghub
trap 'rollback_key; docker compose start aghub >/dev/null 2>&1 || echo "warning: could not restart aghub" >&2' EXIT

# Stage next to the live files; inputs are streamed over stdin so host-side
# owner-only permissions don't matter in the container.
crun aghub sh -c "rm -f $staged $staged-wal $staged-shm $staged_key $rollback_db && sqlite3 $staged" < "$file"

if check_key "$staged"; then
    echo "the server's current ledger key matches the backup; keeping it"
else
    [[ -f "$key" ]] || abort "the server's ledger key does not match $file and no key file was given (LEDGER_KEY=<path>)"
    [[ "$dest" != env ]] || abort "AGHUB_LEDGER_KEY does not match $file; set it to the backup's key"
    crun aghub sh -c "umask 077 && cat > $staged_key" < "$key"
    check_key -e "AGHUB_LEDGER_KEY_FILE=$staged_key" "$staged" || abort "$key is not the key for $file"
    # Only a regular, non-mount-point file on the shared /data volume can be
    # replaced from these one-off containers and still be seen by the service.
    case "$dest" in
        /data/*) ;;
        *) abort "the server reads its key from $dest, outside the /data volume; install $key there yourself and rerun" ;;
    esac
    crun -e DEST="$dest" aghub sh -c \
        'awk -v p="$DEST" '"'"'$5==p{f=1} END{exit f?0:1}'"'"' /proc/self/mountinfo && exit 1
         [ ! -e "$DEST" ] || [ -f "$DEST" ]' \
        || abort "$dest is a mount point or not a regular file; put $key at its source and rerun"
    crun -e DEST="$dest" aghub sh -c \
        'umask 077 && { [ ! -f "$DEST" ] || cp -p "$DEST" "$DEST.pre-restore"; } && cp '"$staged_key"' "$DEST.restore-tmp" && mv -f "$DEST.restore-tmp" "$DEST"' \
        || abort "cannot write ledger key to $dest"
    key_replaced=1
    # Confirm the key startup will load (no overrides) now matches.
    if ! check_key "$staged"; then
        abort "installed key at $dest still does not verify; previous key restored"
    fi
    echo "ledger key installed at $dest (previous key kept as $dest.pre-restore)"
fi

# Replace the database with rollback of both halves in mind. The first compose
# command restores the original database itself if moving the staged file into
# place fails; the shell-level trap restores the original key whenever this
# command fails before the database replacement completed.
if ! crun aghub sh -c "
    if [ -f /data/aghub.db ]; then mv /data/aghub.db $rollback_db || exit 1; fi
    if mv $staged /data/aghub.db; then
        rm -f $rollback_db /data/aghub.db-wal /data/aghub.db-shm $staged_key 2>/dev/null || true
        echo 'restore complete'
    else
        [ ! -f $rollback_db ] || mv -f $rollback_db /data/aghub.db
        exit 1
    fi
"; then
    abort "cannot replace the live database; original database and ledger key restored"
fi
db_replaced=1

docker compose start aghub
trap - EXIT
docker compose ps
