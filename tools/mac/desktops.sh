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

press() { osascript -e "tell application \"System Events\" to key code $1"; }

# go <number of the desktop> [new]: through Mission Control, as a person does it. "new" makes one first.
go() {
  open -a "Mission Control"
  sleep 2
  osascript 2>&1 <<X
tell application "System Events" to tell process "Dock"
  set bar to group "Spaces Bar" of group 1 of group "Mission Control"
  if "${2:-}" is "new" then
    click (first button of bar)
    delay 1
  end if
  click button $1 of list 1 of bar
end tell
X
  sleep 2
}

# start <settings> [arguments]
start() {
  export SWATH_DATA_DIR=$work/data-$RANDOM
  mkdir -p "$SWATH_DATA_DIR/files"
  echo "$1" | sed "s|FILES|$SWATH_DATA_DIR/files|" > "$SWATH_DATA_DIR/settings.json"
  "$exe/swath" "${@:2}" &
  pid=$!
  sleep 7
}

# offer <name> [page]: as a browser does it. With a page it is a video that is not there, so Swath asks about the page.
offer() {
  node -e '
    const [url, referrer] = process.argv.slice(1), Offer = { url, browser: "chrome", ...(referrer && { referrer, video: true }) };
    const b = Buffer.from(JSON.stringify({ Offer })), l = Buffer.alloc(4);
    l.writeUInt32LE(b.length);
    process.stdout.write(Buffer.concat([l, b]));' "$link/$@" | perl -e 'alarm 10; exec @ARGV' "$exe/swath-host" | tail -c +5
  echo
}

# comes <name> <what is in front> [arguments]. With `page` set it is the window for the page of a video.
comes() {
  start '{"base_dir":"FILES","notify_finished":false}' "${@:3}"
  case $2 in
    desktop) go 2 ;;
    full) "$work/look" cover & other=$!; sleep 6 ;;
  esac
  local before after left
  before=$("$work/look" windows "$pid" | tr '\n' ';')
  if [ -n "${page:-}" ]; then offer nothing.mp4 "$page"; else offer "$RANDOM.zip"; fi
  sleep 4
  after=$("$work/look" windows "$pid" | tr '\n' ';')
  screencapture -x "$to/$1.png"
  if echo "$after" | tr ';' '\n' | awk '$3 == 420 && $5 > 0 { found = 1 } END { exit !found }'; then
    note "$1: the pop-up is there. Before: $before After: $after"
  else
    note "$1: NO pop-up. Before: $before After: $after"
    failed=1
  fi
  # It closes, and the person stays where they are.
  press 53
  sleep 4
  left=$("$work/look" windows "$pid" | tr '\n' ';')
  note "$1, closed: $("$work/look" dock "$pid"). Windows here: ${left:-none}"
  [ "$left" = "$before" ] || failed=1
  [ -n "${3:-}" ] || "$work/look" dock "$pid" | grep -q ^in || failed=1
  kill "$pid" $other 2>/dev/null
  other=
  sleep 2
  [ "$2" != desktop ] || go 1
}

# flickers <name>
flickers() {
  start '{"base_dir":"FILES","ask_where":false,"notify_finished":false}' --background
  offer "$RANDOM.zip"
  sleep 3
  local x y w h found
  read -r x y w h _ < <("$work/look" windows "$pid" | awk '$3 == 420 && $5 > 0') || { note "$1: no window to film"; failed=1; kill "$pid"; return; }
  screencapture -v -V 8 -x -R "$x,$y,$w,$h" "$to/$1.mov"
  found=$("$work/look" film "$to/$1.mov" "$to/$1.png" 2>&1 | tail -n 12)
  note "$1: $found"
  echo "$found" | grep -q ", 0 with" || failed=1
  kill "$pid"
  sleep 1
}

flickers buttons

comes beside-full full
comes beside-full-menu-bar full --background
page=https://example.org/watch/1 comes page-beside-full full

made=$(go 2 new)
note "Second desktop: $made"
screencapture -x "$to/second-desktop.png"
case $made in *rror*) open -a "Mission Control"; sleep 2; note "$(osascript -e 'tell application "System Events" to tell process "Dock" to get entire contents of group "Mission Control"' 2>&1 | cut -c1-3000)"; osascript -e 'tell application "System Events" to key code 53' ;; esac
go 1 >/dev/null
comes other-desktop desktop
exit $failed
