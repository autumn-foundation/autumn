#!/usr/bin/env bash
# Measure account traffic of a generated `autumn generate auth User` app.
#
#   run.sh <app dir> <output prefix> <accounts>...
#
# <app dir> is a built app (`cargo build`) whose database has only the auth
# migration. Needs PGHOST/PGUSER for a superuser on Postgres 16 with
# pg_stat_statements preloaded and autovacuum off, and DATABASE_URL_BASE, for
# example postgres://root:root@127.0.0.1:5432
#
# Every size has its own database and its own app process, so the sizes run at
# the same time. One checkpoint comes after all fixtures and before all traffic.
set -euo pipefail
: "${DATABASE_URL_BASE:?}"
app=$(cd "$1" && pwd) prefix=$(realpath "$2"); shift 2
here=$(cd "$(dirname "$0")" && pwd)
name=$(basename "$app")
export PGOPTIONS='-c client_min_messages=warning'

fixture() {
    local db=auth_links_$1 version
    dropdb --if-exists --force "$db"
    createdb "$db"
    psql -qX "$db" -f "$app"/migrations/*_create_users/up.sql
    # The app must not run its migration again.
    version=$(basename "$app"/migrations/*_create_users | cut -d_ -f1)
    psql -qX "$db" -c 'CREATE TABLE __diesel_schema_migrations (version VARCHAR(50) PRIMARY KEY NOT NULL,
        run_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP)' \
        -c "INSERT INTO __diesel_schema_migrations (version) VALUES ('$version')"
    psql -qX -v users="$1" "$db" -f "$here/fixture.sql"
    psql -qX "$db" -c 'CREATE EXTENSION pg_stat_statements'
}

measure() {
    local accounts=$1 db=auth_links_$1 out=$prefix-$1.txt port=$((20000 + RANDOM % 9000)) dir server
    dir=$(mktemp -d)
    cp "$app/autumn.toml" "$dir/"
    (cd "$dir" && exec env AUTUMN_SERVER__PORT="$port" AUTUMN_DATABASE__URL="$DATABASE_URL_BASE/$db" \
        "$app/target/debug/$name") >"$dir/log" 2>&1 &
    server=$!
    for _ in $(seq 120); do
        curl -fs "http://127.0.0.1:$port/health" >/dev/null && break
        sleep 0.5
    done
    curl -fsS "http://127.0.0.1:$port/health" >/dev/null || { tail -50 "$dir/log"; return 1; }
    psql -qXAt "$db" -c "SELECT pg_stat_statements_reset(0, oid, 0) FROM pg_database WHERE datname = '$db'" \
        -c 'SELECT pg_stat_reset()' >/dev/null
    echo "== $accounts accounts: requests" >"$out"
    python3 -I "$here/drive.py" "http://127.0.0.1:$port" "$dir/target/mail" "$accounts" visitor >>"$out"
    kill "$server"; wait "$server" 2>/dev/null || true
    psql -qX "$db" -f "$here/report.sql" >>"$out"
    psql -qX "$db" -f "$here/explain.sql" >"$prefix-explain-$accounts.txt"
    psql -qX "$db" -f "$here/equivalence.sql" >>"$out"
}

pids=(); for n in "$@"; do fixture "$n" & pids+=($!); done; for p in "${pids[@]}"; do wait "$p"; done
psql -qX postgres -c CHECKPOINT
pids=(); for n in "$@"; do measure "$n" & pids+=($!); done; for p in "${pids[@]}"; do wait "$p"; done
