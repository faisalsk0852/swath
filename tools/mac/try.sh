#!/usr/bin/env bash
# Starts a built Swath with a data folder of its own and sees that it stays open.
#   tools/mac/try.sh <Swath.app> <picture of the screen.png>
set -euo pipefail
exe=$1/Contents/MacOS/swath
data=$(mktemp -d /tmp/swath.XXXXXX) pid=
trap '[ -z "$pid" ] || kill "$pid" 2>/dev/null || true; rm -rf "$data"' EXIT
export SWATH_DATA_DIR=$data
# The clock is for an error message, which would wait for a click.
within() { perl -e 'alarm shift; exec @ARGV or die' "$@"; }
sw_vers
echo "Version $(within 20 "$exe" --version)"
echo "Opened its window unseen: $(within 60 "$exe" --try)"
"$exe" &
pid=$!
sleep 10
screencapture -x "$2" || echo "macOS allows no picture of the screen here." >&2
kill -0 "$pid"
echo "It stays open."
