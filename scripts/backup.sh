#!/usr/bin/env bash
# Backup the AgentHub SQLite database.
# Usage: scripts/backup.sh [output-file.sql]
# Also saves the trust-ledger signing key as <output-file.sql>.ledger.key.
#
# Two deployment modes, picked automatically:
#  - Docker Compose, when the compose stack in this checkout runs the service;
#  - systemd/local, when it does not: the database at AGHUB_DB (default
#    /var/lib/agenthub/aghub.db) is dumped with python3's sqlite3 module and
#    the aghub binary in this checkout (AGHUB_BIN) reports the ledger key.
# AGHUB_BACKUP_MODE=local|docker forces a mode; the default is auto.
set -euo pipefail
cd "$(dirname "$0")/.."

out="${1:-backup/aghub-$(date +%Y%m%d-%H%M%S).sql}"
mkdir -p "$(dirname "$out")"
key_out="$out.ledger.key"

# Mode detection: AGHUB_BACKUP_MODE=local|docker forces a mode; auto (default)
# picks a running compose service when present, and falls back to local files
# otherwise (systemd install, compose stack stopped, no docker daemon).
mode="${AGHUB_BACKUP_MODE:-auto}"
compose_id=""
if [[ "$mode" == auto ]]; then
    compose_id="$(docker compose ps --quiet aghub 2>/dev/null || true)"
elif [[ "$mode" == docker ]]; then
    compose_id="forced"
elif [[ "$mode" != local ]]; then
    echo "backup aborted: AGHUB_BACKUP_MODE must be auto, local or docker" >&2
    exit 1
fi
db="/data/aghub.db"
if [[ -z "$compose_id" ]]; then
    db="${AGHUB_DB:-/var/lib/agenthub/aghub.db}"
    bin="${AGHUB_BIN:-$PWD/target/release/aghub}"
    [[ -f "$db" ]] || { echo "backup aborted: database not found at $db (set AGHUB_DB)" >&2; exit 1; }
    [[ -x "$bin" ]] || { echo "backup aborted: aghub binary not found at $bin (set AGHUB_BIN)" >&2; exit 1; }
    command -v python3 >/dev/null 2>&1 || { echo "backup in local mode requires python3" >&2; exit 1; }
fi

# Mode primitives. `has_ledger` prints 1 when the database holds a signed
# ledger. `dump_sql` streams a consistent SQL dump: .dump runs in a single
# transaction, and the local mode snapshots the live database (WAL included)
# into memory with the sqlite3 backup API first. `cat_file` and `is_file`
# read key files inside the deployment.
if [[ -n "$compose_id" ]]; then
    has_ledger() { docker compose exec -T aghub sqlite3 "$db" "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name IN ('audit_ledger','ledger_heads'))"; }
    dump_sql() { docker compose exec -T aghub sqlite3 "$db" .dump; }
    cat_file() { docker compose exec -T aghub cat "$1"; }
    is_file() { docker compose exec -T aghub test -f "$1" && echo yes; }
else
    has_ledger() { python3 - "$db" <<'PY'
import sqlite3, sys
c = sqlite3.connect(f"file:{sys.argv[1]}?mode=ro", uri=True)
print(c.execute("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name IN ('audit_ledger','ledger_heads'))").fetchone()[0])
PY
    }
    dump_sql() { python3 - "$db" <<'PY'
import sqlite3, sys
s = sqlite3.connect(f"file:{sys.argv[1]}?mode=ro", uri=True)
snap = sqlite3.connect(":memory:")
s.backup(snap)
s.close()
# Write a logical SQL dump rather than relying on sqlite3.iterdump: iterdump
# exposes FTS5 shadow tables as ordinary tables (and its treatment of virtual
# tables differs across sqlite versions). Replaying a shadow CREATE fails once
# the CREATE VIRTUAL TABLE has already made that shadow. Here, FTS rows are
# read through the virtual table itself and shadows are omitted entirely.
def quote_ident(name):
    return '"' + name.replace('"', '""') + '"'

def sql_literal(value):
    if value is None:
        return "NULL"
    if isinstance(value, bytes):
        return "X'" + value.hex() + "'"
    if isinstance(value, str):
        if "\x00" in value:
            # SQLite SQL string literals cannot contain NUL. A blob cast keeps
            # the exact UTF-8 bytes, including the NUL, while restoring TEXT.
            return "CAST(X'" + value.encode("utf-8").hex() + "' AS TEXT)"
        return "'" + value.replace("'", "''") + "'"
    if isinstance(value, float):
        import math
        if math.isnan(value):
            return "NULL"
        if math.isinf(value):
            return "9e999" if value > 0 else "-9e999"
    return str(value)

objects = list(
    snap.execute(
        "SELECT type, name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY rowid"
    )
)
fts_tables = {
    name
    for typ, name, sql in objects
    if typ == "table" and sql and "using fts5" in sql.lower()
}
suffixes = ("_config", "_content", "_data", "_docsize", "_idx", "_stat")
fts_shadows = {
    table + suffix for table in fts_tables for suffix in suffixes
}

tables = [
    (name, sql)
    for typ, name, sql in objects
    if typ == "table" and sql and name not in fts_shadows
]
schema_tail = [
    (typ, sql)
    for typ, name, sql in objects
    if typ in ("index", "trigger", "view") and sql and name not in fts_shadows
]

lines = ["PRAGMA foreign_keys=OFF;", "BEGIN TRANSACTION;"]
for name, create_sql in tables:
    lines.append(create_sql.rstrip().rstrip(";") + ";")
    for row in snap.execute(f"SELECT * FROM {quote_ident(name)}"):
        values = ",".join(sql_literal(value) for value in row)
        lines.append(f"INSERT INTO {quote_ident(name)} VALUES({values});")

if snap.execute(
    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='sqlite_sequence')"
).fetchone()[0]:
    lines.append('DELETE FROM "sqlite_sequence";')
    for row in snap.execute('SELECT * FROM "sqlite_sequence"'):
        values = ",".join(sql_literal(value) for value in row)
        lines.append(f'INSERT INTO "sqlite_sequence" VALUES({values});')

for _, create_sql in schema_tail:
    lines.append(create_sql.rstrip().rstrip(";") + ";")
lines.append("COMMIT;")
sys.stdout.write("\n".join(lines) + "\n")
PY
    }
    cat_file() { cat "$1"; }
    is_file() { [[ -f "$1" ]] && echo yes; }
fi

# The signing key lives outside SQLite; a signed ledger cannot be restored
# without it. Resolve where the server reads it before writing anything, and
# fail rather than publish a dump that can't be restored. The probe uses a
# throwaway DB and a timeout in case the image (or binary) predates the
# command.
has_ledger="$(has_ledger)"
if [[ -n "$compose_id" ]]; then
    probe="$(docker compose exec -T -e AGHUB_DB=/tmp/probe.db aghub timeout 10 /usr/local/bin/aghub check-ledger-key --probe 2>/dev/null || true)"
else
    probe="$(AGHUB_DB=/tmp/probe.db timeout 10 "$bin" check-ledger-key --probe 2>/dev/null || true)"
fi
key_path=""
key_location=""
if [[ "$probe" == "check-ledger-key supported" ]]; then
    if [[ -n "$compose_id" ]]; then
        key_location="$(docker compose exec -T -e AGHUB_DB="$db" aghub timeout 10 /usr/local/bin/aghub check-ledger-key --key-path)"
    else
        key_location="$(AGHUB_DB="$db" timeout 10 "$bin" check-ledger-key --key-path)"
    fi
    case "$key_location" in
        env) key_path=env ;;
        file:*) key_path="${key_location#file:}" ;;
        *) key_path="$key_location" ;;
    esac
elif [[ "$has_ledger" == 1 ]]; then
    echo "backup aborted: the database has a trust ledger but the deployed aghub cannot report its signing key; rebuild/redeploy it and retry" >&2
    exit 1
fi
if [[ -n "$key_path" && "$key_path" != env ]] && [[ "$(is_file "$key_path")" != yes ]]; then
    if [[ "$has_ledger" == 1 ]]; then
        echo "backup aborted: ledger signing key not found at $key_path" >&2
        exit 1
    fi
    key_path=""
fi

# Temp files + rename: nothing partial is left under the final names, and the
# key is always written fresh at 0600.
tmp_sql="$(mktemp "$out.XXXXXX")"
tmp_key=""
trap 'rm -f "$tmp_sql" ${tmp_key:+"$tmp_key"}' EXIT
dump_sql > "$tmp_sql"
if [[ -n "$key_path" && "$key_path" != env ]]; then
    tmp_key="$(mktemp "$key_out.XXXXXX")"
    cat_file "$key_path" > "$tmp_key"
    chmod 600 "$tmp_key"
    mv -f "$tmp_key" "$key_out"
    echo "ledger key written to $key_out (keep it secret and store it separately from the dump)"
elif [[ "$key_path" == env ]]; then
    echo "AGHUB_LEDGER_KEY is set; back up that key yourself, separately from the dump" >&2
fi
mv -f "$tmp_sql" "$out"
echo "backup written to $out"
