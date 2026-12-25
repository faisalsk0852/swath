#!/usr/bin/env bash
# Runs a command on GitHub's Macs. When it fails, what matters of its output becomes a note on the page of the build:
# those can be read without an account, the logs cannot.
set -uo pipefail
log=$(mktemp)
"$@" 2>&1 | tee "$log"
code=${PIPESTATUS[0]}
[ "$code" = 0 ] && exit 0
{
  grep -nE -A 14 '^error|panicked at|^thread .* panicked|::error' "$log" | head -c 14000
  printf '\n--- the end ---\n'
  tail -n 45 "$log"
} | sed $'s/\x1b\\[[0-9;]*m//g' | cut -c1-400 > "$log.short"
# GitHub cuts a note after 4096 letters and shows ten for each step.
split -b 3300 -a 1 "$log.short" "$log.part."
for part in "$log".part.*; do
  text=$(cat "$part")
  text=${text//'%'/'%25'}
  text=${text//$'\r'/'%0D'}
  echo "::error title=$(printf '%s ' "$@" | tr ':,' '  ' | cut -c1-90)::${text//$'\n'/'%0A'}"
done
exit "$code"
