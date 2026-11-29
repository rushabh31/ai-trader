#!/bin/sh
# Runs in the one-shot `db-roles` service after Postgres is healthy, on every `up`. Creates or updates
# the two roles: the schema owner runs migrations, the app role serves traffic with least privilege
# (no DDL, append-only journals, row-level security). Idempotent, and it keeps the role passwords in
# step with ./secrets. It is run with `sh /roles.sh`, so it never needs execute permission on the NAS.
set -eu
export PGPASSWORD="$(cat /run/secrets/pg_superuser_password)"
OWNER_PW="$(cat /run/secrets/pg_owner_password)"
APP_PW="$(cat /run/secrets/pg_app_password)"
DB="${POSTGRES_DB:-harness}"
psql -v ON_ERROR_STOP=1 -h "${PGHOST:-postgres}" -U postgres -d "$DB" -q \
     -v owner_pw="$OWNER_PW" -v app_pw="$APP_PW" -v db="$DB" <<'SQL'
SELECT format('CREATE ROLE harness_owner LOGIN') WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname='harness_owner') \gexec
SELECT format('CREATE ROLE harness_app LOGIN NOBYPASSRLS') WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname='harness_app') \gexec
ALTER ROLE harness_owner LOGIN PASSWORD :'owner_pw';
ALTER ROLE harness_app LOGIN NOBYPASSRLS PASSWORD :'app_pw';
SELECT format('ALTER DATABASE %I OWNER TO harness_owner', :'db') \gexec
ALTER SCHEMA public OWNER TO harness_owner;
CREATE EXTENSION IF NOT EXISTS pgcrypto;
SQL
unset PGPASSWORD
echo "database roles ready"
