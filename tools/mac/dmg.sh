#!/usr/bin/env bash
# On a Mac, after bundle.sh: dist/Swath-<version>.dmg, a window with Swath, an arrow and Applications.
# Finder arranges the window. When it does not answer, the dmg holds the same two things without the look.
# dmg.png is the frame "Installing" of the design, 640 × 400 points at double size. The window shows 560 × 320 of it.
set -euo pipefail
cd "$(dirname "$0")/../.."
app=dist/Swath.app
version=$(plutil -extract CFBundleShortVersionString raw -o - "$app/Contents/Info.plist")
dmg="dist/Swath-$version.dmg"
work=$(mktemp -d)
volume=
trap '[ -z "$volume" ] || hdiutil detach -force "$volume" || true; rm -rf "$work"' EXIT

# The virus scanner of macOS may hold an image for a moment: "Resource busy".
again() {
  local i
  for i in 1 2 4 8; do
    if "$@"; then return; fi
    sleep "$i"
  done
  "$@"
}

mkdir -p "$work/all/.background"
ditto "$app" "$work/all/Swath.app"
ln -s /Applications "$work/all/Applications"
cp tools/mac/dmg.png "$work/all/.background/dmg.png"
size=$(($(du -sm "$work/all" | cut -f1) + 20))
# HFS+, because Finder's picture on APFS does not show on other versions of macOS.
again hdiutil create -ov -volname Swath -srcfolder "$work/all" -fs HFS+ -format UDRW -size "${size}m" "$work/draft.dmg"
hdiutil attach -readwrite -noverify -noautoopen "$work/draft.dmg" > "$work/attached"
volume=$(sed -n 's|^.*\(/Volumes/.*\)$|\1|p' "$work/attached")
[ -d "$volume/Swath.app" ]

# The picture comes last: Finder may drop it when something else about the window changes after it.
arrange() {
  osascript - "$(basename "$volume")" <<'SCRIPT' || return 1
on run argv
  set diskName to item 1 of argv
  with timeout of 60 seconds
    tell application "Finder"
      repeat 20 times
        if exists disk diskName then exit repeat
        delay 0.5
      end repeat
      tell disk diskName
        open
        set current view of container window to icon view
        set toolbar visible of container window to false
        set statusbar visible of container window to false
        set bounds of container window to {200, 120, 760, 468}
        set viewOptions to icon view options of container window
        set arrangement of viewOptions to not arranged
        set icon size of viewOptions to 128
        set text size of viewOptions to 13
        set position of item "Swath.app" to {140, 128}
        set position of item "Applications" to {420, 128}
        set background picture of viewOptions to file ".background:dmg.png"
        update without registering applications
        delay 2
        close
      end tell
    end tell
  end timeout
end run
SCRIPT
  # Finder writes it down a little later.
  local i
  for i in 1 2 3 4 5 6 7 8 9 10; do
    if [ -s "$volume/.DS_Store" ]; then return; fi
    sleep 1
  done
  return 1
}
if arrange; then echo "Finder has arranged the window."; else echo "Finder did not arrange the window, so the dmg is a plain one." >&2; fi

codesign --verify --deep --strict "$volume/Swath.app"
sync
again hdiutil detach "$volume"
volume=
pack() { rm -f "$dmg" && hdiutil convert "$work/draft.dmg" -format UDZO -imagekey zlib-level=9 -o "$dmg"; }
again pack
hdiutil verify "$dmg"
du -sh "$dmg"
