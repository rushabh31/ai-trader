#!/usr/bin/env bash
# Runs `adt guard` for Robinhood order/review hooks. Fails closed: if the
# guard cannot run or errors, exit 2 so Claude Code blocks the tool call.
cd "${CLAUDE_PROJECT_DIR:-$(dirname "$0")/../..}" || { echo "Order guard: project dir not found" >&2; exit 2; }
ADT="$PWD/target/release/adt"
[ -x "$ADT" ] || { echo "Order guard: adt not built (cargo build --release); blocking" >&2; exit 2; }
"$ADT" guard
status=$?
if [ "$status" -ne 0 ]; then
  echo "Order guard exited with $status; blocking" >&2
  exit 2
fi