#!/usr/bin/env bash
# Picture of a demo screen: tools/shot.sh <screen> <light|dark> <out.png>
# Screens: main empty names once parts many limit general speed downloads folders away browsers browsers-many capture video progress finished add setup-chrome setup-edge setup-firefox connected
# setup- goes with every id in core/src/browsers.rs, such as setup-opera-gx.
# A page with a video: add-helper add-getting add-looking add-none add-youtube add-protected add-offline add-signin
# add-damaged add-several empty-helper, page-helper page-getting page-looking (from a browser), browsers-bare (Settings)
# SWATH_SIZE=720x440 sets the size; SWATH_DO="move 500 430; right 500 430; key Down; finish" plays input first.
# The picture is taken when everything is at rest. SWATH_MS=4 takes it 8 frames of 4 ms after the last input, in the middle of a motion.
set -e
cd "$(dirname "$0")/.."
bmp="$(cygpath -m "${TMP:-/tmp}")/swath-shot-$$.bmp"
png="$(cygpath -m "$3")"
SWATH_DEMO="$1" SWATH_THEME="$2" SWATH_SHOT="$bmp" timeout 25 ./target/debug/swath-demo.exe
powershell -NoProfile -Command "Add-Type -AssemblyName System.Drawing; \$i=[Drawing.Image]::FromFile('$bmp'); \$i.Save('$png',[Drawing.Imaging.ImageFormat]::Png); \$i.Dispose()"
rm -f "$bmp"
