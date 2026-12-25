#!/usr/bin/env bash
# Tries install.sh with stand-ins for GitHub and the Mac, in Git Bash too. Nothing outside a temporary folder changes.
# On a Mac, after bundle.sh, the last test takes the real Swath and the real programs of macOS.
#   bash tools/mac/install.test.sh [shell, else sh]
set -euo pipefail
cd "$(dirname "$0")/../.."
root=$PWD shell=${1:-sh}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/web" "$work/any" "$work/mac" "$work/home"
tool() { printf '#!/bin/sh\n%s\n' "$2" > "$work/$1"; chmod +x "$work/$1"; }
fail() { echo "FAILED: $1"; cat "$work/said" 2>/dev/null || true; exit 1; }

tool any/curl 'for a; do case $a in https:*) url=$a ;; esac; [ "${last-}" != -o ] || out=$a; last=$a; done
case $url in
  */releases/latest) echo "https://github.com/faisalsk0852/swath/$(cat "$WORK/web/latest")" ;;
  *) [ -f "$WORK/web/${url##*/}" ] || exit 22; cat "$WORK/web/${url##*/}" > "${out:-/dev/stdout}" ;;
esac'
tool any/open 'echo "$1" >> "$WORK/opened"'
# Swath runs until it has been asked as often as this file says.
tool any/pgrep 'n=$(cat "$WORK/runs"); [ "$n" -gt 0 ] || exit 1; [ ! -e "$WORK/asked" ] || echo $((n - 1)) > "$WORK/runs"'
tool any/osascript 'echo "$2" > "$WORK/asked"'
tool any/sleep ''
tool mac/uname 'echo Darwin'
tool mac/sw_vers 'echo 15.6'
tool mac/codesign '[ -e "$4/Contents/MacOS/swath" ]'
tool mac/ditto 'mkdir "$4" && tar -xf "$3" -C "$4"'

export WORK=$work SWATH_RELEASE_KEY=$work/key.pem
half=$(node tools/release.mjs key | tail -1)
sed -e "s|^key='.*'|key=$half|" -e "s|=/Applications|=$work/Applications|" tools/mac/install.sh > "$work/install.sh"
grep -q "^key=$half$" "$work/install.sh" && grep -q "folder=$work/Applications" "$work/install.sh" || fail 'the script has changed, so this test has to'
sign() {
  node -e 'const { sign } = require("crypto"), fs = require("fs"); const f = process.argv[1];
    fs.writeFileSync(f + ".sig", sign("sha256", fs.readFileSync(f), { key: fs.readFileSync(process.env.SWATH_RELEASE_KEY), dsaEncoding: "ieee-p1363" }).toString("hex") + "\n")' "$1"
}
# publish <version> <what the program says>
publish() {
  local app=$work/made/Swath.app/Contents/MacOS
  rm -rf "$work/made" && mkdir -p "$app"
  printf '#!/bin/sh\necho %s\n' "$2" > "$app/swath" && chmod +x "$app/swath"
  tar -cf "$work/web/Swath-$1-mac.zip" -C "$work/made" Swath.app
  sign "$work/web/Swath-$1-mac.zip"
  echo "releases/tag/v$1" > "$work/web/latest"
}
run() { rm -f "$work/asked" "$work/opened"; HOME=$work/home PATH=$work/any:${tools-$work/mac:}$PATH "$shell" < "${script:-$work/install.sh}" > "$work/said" 2>&1; }
has() { [ "$("$work/$1/Swath.app/Contents/MacOS/swath" --version 2>/dev/null)" = "$2" ] || fail "$3: not version $2"; }
clean() { [ -z "$(ls -A "$work/Applications" | grep -v '^Swath.app$')" ] || fail "$1: something is left"; }
refused() { if run; then fail "$1: went on"; fi; grep -q "$2" "$work/said" || fail "$1: another reason"; clean "$1"; [ ! -e "$work/opened" ] || fail "$1: opened"; }
mkdir "$work/Applications"
echo 0 > "$work/runs"

echo releases > "$work/web/latest"
refused 'nothing published' 'no version of Swath'
publish 0.2.0 0.2.0
run || fail 'first time'
has Applications 0.2.0 'first time'; clean 'first time'; [ -s "$work/opened" ] || fail 'first time: not opened'
publish 0.3.0 0.3.0
head -c $(($(wc -c < "$work/install.sh") - 6)) "$work/install.sh" > "$work/half.sh"
script=$work/half.sh run || true
has Applications 0.2.0 'half a script'; clean 'half a script'

cp "$work/web/Swath-0.3.0-mac.zip" "$work/right.zip"
echo x >> "$work/web/Swath-0.3.0-mac.zip"
refused 'changed file' 'not signed by the maker'
cp "$work/right.zip" "$work/web/Swath-0.3.0-mac.zip"; mv "$work/web/Swath-0.3.0-mac.zip.sig" "$work/right.sig"
refused 'no signature' 'signature could not be loaded'
printf '%0128d\n' 0 > "$work/web/Swath-0.3.0-mac.zip.sig"
refused 'only zeros' 'not signed by the maker'
echo '<html>' > "$work/web/Swath-0.3.0-mac.zip.sig"
refused 'a page for a signature' 'not signed by the maker'
cp "$work/right.sig" "$work/web/Swath-0.3.0-mac.zip.sig"
has Applications 0.2.0 'refused files'

echo 99 > "$work/runs"
refused 'does not quit' 'still open'
[ -s "$work/asked" ] || fail 'was not asked to quit'
has Applications 0.2.0 'does not quit'
echo 3 > "$work/runs"
run || fail 'update'
has Applications 0.3.0 'update'; clean 'update'; grep -q 'closes now' "$work/said" || fail 'closed without a word'
publish 0.4.0 0.1.0
refused 'an old version under a new name' 'not Swath 0.4.0'
publish 0.4.0 0.4.0
tool any/mv 'case $1 in */new/Swath.app) exit 1 ;; esac; exec /bin/mv "$@"'
if run; then fail 'no place: went on'; fi
rm "$work/any/mv"
has Applications 0.3.0 'the old one goes back'; clean 'the old one goes back'
mv "$work/Applications" "$work/locked"
run || fail 'own folder'
has home/Applications 0.4.0 'own folder'; [ ! -e "$work/Applications" ] || fail 'own folder: made another'
mv "$work/locked" "$work/Applications"
rm -rf "$work/home/Applications"

# Numbers in a signature that start with 00, or with 80 and above, look different to openssl.
sed '$d' "$work/install.sh" > "$work/parts.sh"
echo swath > "$work/file"
node -e 'const { sign } = require("crypto"), fs = require("fs"), key = fs.readFileSync(process.env.SWATH_RELEASE_KEY), data = fs.readFileSync(process.argv[1]);
  const kinds = [/^[89a-f]/, /^[0-7]/, /^00[0-7]/, /^00[89a-f]/, /^.{64}[89a-f]/, /^.{64}00[0-7]/, /^.{64}00[89a-f]/];
  while (kinds.length) { const s = sign("sha256", data, { key, dsaEncoding: "ieee-p1363" }).toString("hex"), i = kinds.findIndex((k) => k.test(s)); if (i >= 0) { kinds.splice(i, 1); console.log(s); } }' "$work/file" > "$work/signatures"
while read -r s; do
  "$shell" -c '. "$1"; is_signed "$2" "$3"' - "$work/parts.sh" "$work/file" "$s" || fail "a right signature: $s"
done < "$work/signatures"

if [ "$(uname -s)" = Darwin ] && ls dist/Swath-*-mac.zip >/dev/null 2>&1; then
  zip=$(ls dist/Swath-*-mac.zip) version=${zip#dist/Swath-}
  version=${version%-mac.zip}
  cp "$zip" "$work/web/" && sign "$work/web/${zip#dist/}"
  echo "releases/tag/v$version" > "$work/web/latest"
  tools= run || fail 'the real one'
  has Applications "$version" 'the real one'; clean 'the real one'
  codesign --verify --deep --strict "$work/Applications/Swath.app" || fail 'the real one: signature'
  echo "The real Swath $version too, with $(openssl version)."
fi
echo "install.sh is all right with $shell."
