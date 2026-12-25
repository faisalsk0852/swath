#!/usr/bin/env bash
# The pop-up has to come to the desktop that the person looks at, and nothing in it may flicker while a file loads.
#   tools/mac/desktops.sh <Swath.app> <folder for pictures>
# Needs a Mac that lets a script press keys and film the screen, as GitHub's do.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd) exe=$(cd "$1" && pwd)/Contents/MacOS to=$2 pid= other= failed=0
work=$(mktemp -d /tmp/swath.XXXXXX)
mkdir -p "$to"
trap 'kill $pid $other $server 2>/dev/null; rm -rf "$work"' EXIT
note() { echo "$1"; [ -z "${GITHUB_ACTIONS:-}" ] || echo "::notice title=Desktops::${1//$'\n'/%0A}"; }
swiftc -O -o "$work/look" "$here/look.swift" || exit 1
node "$here/slow.mjs" "$work/port" &
server=$!
sleep 2
link="http://127.0.0.1:$(cat "$work/port")"

press() { osascript -e "tell application \"System Events\" to key code $1 $2"; }

# start <how it was before> <settings> [arguments]
start() {
  export SWATH_BEFORE=$1 SWATH_DATA_DIR=$work/data-$RANDOM
  mkdir -p "$SWATH_DATA_DIR/files"
  echo "$2" | sed "s|FILES|$SWATH_DATA_DIR/files|" > "$SWATH_DATA_DIR/settings.json"
  "$exe/swath" "${@:3}" &
  pid=$!
  sleep 7
}

# offer <name>: as a browser does it
offer() {
  node -e '
    const b = Buffer.from(JSON.stringify({ Offer: { url: process.argv[1], browser: "chrome" } })), l = Buffer.alloc(4);
    l.writeUInt32LE(b.length);
    process.stdout.write(Buffer.concat([l, b]));' "$link/$1" | perl -e 'alarm 10; exec @ARGV' "$exe/swath-host" | tail -c +5
  echo
}

# comes <name> <what is in front> <how it was before> [arguments]
comes() {
  start "$3" '{"base_dir":"FILES","notify_finished":false}' "${@:4}"
  case $2 in
    desktop) press 124 "using control down"; sleep 2 ;;
    full) "$work/look" cover & other=$!; sleep 6 ;;
  esac
  local before after
  before=$("$work/look" windows "$pid" | tr '\n' ';')
  offer "$RANDOM.zip"
  sleep 4
  after=$("$work/look" windows "$pid" | tr '\n' ';')
  screencapture -x "$to/$1.png"
  if echo "$after" | tr ';' '\n' | awk '$3 == 420 && $5 > 0 { found = 1 } END { exit !found }'; then
    note "$1: the pop-up is there. Before: $before After: $after"
  else
    note "$1: NO pop-up. Before: $before After: $after"
    [ -n "$3" ] || failed=1
  fi
  kill "$pid" $other 2>/dev/null
  other=
  sleep 2
  [ "$2" != desktop ] || { press 123 "using control down"; sleep 2; }
}

# flickers <name> <how it was before>
flickers() {
  start "$2" '{"base_dir":"FILES","ask_where":false,"notify_finished":false}' --background
  offer "$RANDOM.zip"
  sleep 3
  local x y w h found
  read -r x y w h _ < <("$work/look" windows "$pid" | awk '$3 == 420 && $5 > 0') || { note "$1: no window to film"; failed=1; kill "$pid"; return; }
  screencapture -v -V 8 -x -R "$x,$y,$w,$h" "$to/$1.mov"
  found=$("$work/look" film "$to/$1.mov" "$to/$1.png" 2>&1 | tail -n 12)
  note "$1: $found"
  echo "$found" | grep -q ", 0 with" || [ -n "$2" ] || failed=1
  kill "$pid"
  sleep 1
}

flickers buttons-before move
flickers buttons ""

comes beside-full-before full move
comes beside-full full ""
comes beside-full-agent full agent
comes beside-full-menu-bar full "" --background

# A second desktop, through Mission Control as a person makes it.
made=$(osascript 2>&1 <<'X'
tell application "System Events"
  key code 126 using control down
  delay 3
  tell process "Dock"
    repeat with e in (entire contents of group "Mission Control")
      try
        if description of e contains "add desktop" then
          click e
          exit repeat
        end if
      end try
    end repeat
  end tell
  delay 2
  key code 53
end tell
X
)
sleep 2
note "Second desktop: ${made:-made}"
comes other-desktop-before desktop move
comes other-desktop desktop ""
exit $failed
