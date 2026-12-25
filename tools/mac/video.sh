#!/usr/bin/env bash
# Offers videos to a built Swath as the button in a browser does, through swath-host, and waits for the files.
#   tools/mac/video.sh <Swath.app> [address of a video or a list on the internet ...]
# What comes from the internet is only shown: a site may say no to this Mac for reasons of its own.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd) exe=$(cd "$1" && pwd)/Contents/MacOS pid= server= failed=0
shift
work=$(mktemp -d /tmp/swath.XXXXXX)
# On Windows, where this can be tried too, programs know no /tmp.
if command -v cygpath >/dev/null; then work=$(cygpath -m "$work"); fi
trap 'kill $pid $server 2>/dev/null; sleep 1; rm -rf "$work"' EXIT
note() { echo "$1"; [ -z "${GITHUB_ACTIONS:-}" ] || echo "::notice title=Video::${1//$'\n'/%0A}"; }

export SWATH_DATA_DIR=$work/data
files=$SWATH_DATA_DIR/files reasons=$SWATH_DATA_DIR/refused-videos.txt
mkdir -p "$work/site" "$files"
(cd "$here/../.." && cargo run --locked -p swath-media --features clips --example clip -- "$work/site") || exit 1
node "$here/files.mjs" "$work/site" "$work/port" &
server=$!
echo '{"base_dir":"'"$files"'","ask_where":false,"notify_finished":false,"offer_copied":false,"check_updates":false}' > "$SWATH_DATA_DIR/settings.json"
"$exe/swath" --background &
pid=$!
sleep 7
link="http://127.0.0.1:$(cat "$work/port")"

# offer <title of the page> <address>: prints the answer
offer() {
  node -e '
    const [file_name, url] = process.argv.slice(1);
    const Offer = { url, file_name, video: true, until: Date.now() + 9000 };
    const b = Buffer.from(JSON.stringify({ Offer })), l = Buffer.alloc(4);
    l.writeUInt32LE(b.length);
    process.stdout.write(Buffer.concat([l, b]));' "$1" "$2" | perl -e 'alarm 12; exec @ARGV' "$exe/swath-host" | tail -c +5
}

# expect <Accepted or Refused> <title of the page> <address>
expect() {
  local answer
  answer=$(offer "$2" "$3")
  note "$2: ${answer:-no answer}"
  [[ $answer == *"$1"* ]] || failed=1
}

expect Accepted "One file" "$link/clip.mp4"
expect Accepted "In pieces" "$link/all.m3u8"
# With qualities to choose from Swath asks first, and until then the joined video waits in the folder of its pieces.
for file in "One file.mp4" "In pieces.mp4.swathpart/joined.mp4"; do
  for _ in $(seq 30); do [ -s "$files/Video/$file" ] && break; sleep 1; done
  if [ -s "$files/Video/$file" ]; then note "$file: it has arrived."; else note "$file: NOT there"; failed=1; fi
done
expect Refused "Not there" "$link/nothing.mp4"
grep -q "127.0.0.1: The file is no longer on the server." "$reasons" || { note "The reason is missing."; failed=1; }
for url; do note "$url: $(offer "From the internet" "$url")"; done
note "Reasons:
$(cat "$reasons" 2>/dev/null)"
exit $failed
