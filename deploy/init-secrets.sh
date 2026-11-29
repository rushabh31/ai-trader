#!/bin/sh
# Runs once in the `init` service, before Postgres or any harness service starts. Generates the
# harness's own internal secrets if they are missing and gives each service a directory holding only
# what it needs (mounted read-only at /run/secrets). Directories, not single-file mounts, because
# Docker creates every container before `init` runs and a missing file cannot be bind-mounted.
# It never creates, reads or prints broker or model API keys: the owner fills those in themselves
# (alpaca-keys.txt next to docker-compose.yml, and ./secrets/research/anthropic_api_key).
set -eu
umask 077
D=/secrets
gen() { [ -s "$D/$1" ] || head -c 48 /dev/urandom | base64 | tr -d '\n/+=' | head -c 48 > "$D/$1"; }
gen pg_superuser_password
gen pg_owner_password
gen pg_app_password
gen harness_signing_key
gen harness_api_token
DB="${POSTGRES_DB:-harness}"
printf 'postgres:5432:%s:harness_owner:%s\n' "$DB" "$(cat $D/pg_owner_password)" > "$D/pgpass_owner"
printf 'postgres:5432:%s:harness_app:%s\n'   "$DB" "$(cat $D/pg_app_password)"   > "$D/pgpass_app"
cat "$D/pgpass_owner" "$D/pgpass_app" > "$D/pgpass_migrate"     # migrate also registers strategies as the app role

mkdir -p "$D/postgres" "$D/migrate" "$D/app" "$D/research"
cp "$D/pg_superuser_password" "$D/pg_owner_password" "$D/pg_app_password" "$D/postgres/"
cp "$D/pgpass_migrate" "$D/harness_signing_key" "$D/harness_api_token" "$D/migrate/"
cp "$D/pgpass_app" "$D/harness_signing_key" "$D/app/"
cp "$D/pgpass_app" "$D/harness_signing_key" "$D/research/"
[ -e "$D/research/anthropic_api_key" ] || : > "$D/research/anthropic_api_key"   # the owner fills this in

chmod 700 "$D" "$D"/postgres "$D"/migrate "$D"/app "$D"/research
chmod 600 "$D"/*/* "$D"/pg_* "$D"/pgpass_* "$D"/harness_*
chown -R 999:999 "$D/postgres"                       # the postgres image reads these as uid 999
chown -R 10001:10001 "$D/migrate" "$D/app" "$D/research"
echo "secrets ready (values not shown)"
