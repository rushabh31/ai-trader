#!/bin/sh
# Backup sidecar for the adt image (compose profile "backup").
#
# Takes `adt db backup --out $ADT_BACKUP_DIR` right away and then every
# ADT_BACKUP_INTERVAL_HOURS (default 6). `adt db backup` uses SQLite's online backup API on
# auth.db and every journal, so it is safe while the desk is running, and it prunes the
# output directory to the newest ADT_BACKUP_KEEP snapshots (default 14).
#
# A failed round is logged and retried at the next interval; the loop only stops on
# SIGTERM/SIGINT (docker stop), which it handles promptly even while sleeping.
set -eu

hours="${ADT_BACKUP_INTERVAL_HOURS:-6}"
case "$hours" in
  '' | *[!0-9]* | 0)
    echo "backup-loop: ADT_BACKUP_INTERVAL_HOURS=$hours is not a whole number of hours (1 or more)" >&2
    exit 2
    ;;
esac
out="${ADT_BACKUP_DIR:-/backups}"
interval=$((hours * 3600))

trap 'echo "backup-loop: stopping"; exit 0' TERM INT

echo "backup-loop: a snapshot every ${hours}h into $out, keeping ${ADT_BACKUP_KEEP:-14}"
while :; do
  if adt db backup --out "$out"; then
    echo "backup-loop: done at $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  else
    echo "backup-loop: backup failed at $(date -u +%Y-%m-%dT%H:%M:%SZ); retrying in ${hours}h" >&2
  fi
  # Sleep in the background so the TERM trap runs immediately.
  sleep "$interval" &
  wait $! || true
done
