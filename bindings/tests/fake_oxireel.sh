#!/bin/sh
# Test double for the oxireel CLI: logs argv (one per line) and fails when the input contains "bad".
printf '%s\n' "$@" > "$OXIREEL_ARGS_LOG"
case "$2" in *bad*) echo "boom" >&2; exit 2;; esac
[ "$1" = probe ] && echo '{"format":"wav","duration_ms":1000}'
exit 0
