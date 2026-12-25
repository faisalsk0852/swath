#!/usr/bin/env bash
# On a Mac: builds dist/Swath.app for Apple silicon and Intel, and dist/Swath-<version>-mac.zip for updates.
# bundle.sh this-mac: only for the chip of this Mac, which takes half the time. For trying it, not for a release.
# Needs Rust (https://rustup.rs) with Apple's command line tools, and Node.js for the extension.
set -euo pipefail
cd "$(dirname "$0")/../.."
stop() { echo "$1" >&2; exit 1; }
[ "$(uname -s)" = Darwin ] || stop "This runs only on a Mac."
command -v node >/dev/null || stop "Node.js is missing: https://nodejs.org"
app=dist/Swath.app
version=$(sed -n '/^version = "/{s/^version = "\([^"]*\)".*/\1/p;q;}' Cargo.toml)

# The programs would tell the folders of this Mac otherwise, with the name of its user. The last one that fits counts.
between=$'\x1f'
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=home$between--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=cargo$between--remap-path-prefix=$PWD=swath"
export MACOSX_DEPLOYMENT_TARGET=13.0
targets=(aarch64-apple-darwin x86_64-apple-darwin)
if [ "${1:-}" = this-mac ]; then targets=("$(rustc -vV | sed -n 's/^host: //p')"); fi
rustup target add "${targets[@]}"
cargo build --release --locked -p swath -p swath-link "${targets[@]/#/--target=}"
node extension/build.mjs

rm -rf "$app" "dist/Swath-$version-mac.zip"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources/extension"
for p in swath swath-host; do
  built=()
  for t in "${targets[@]}"; do built+=("target/$t/release/$p"); done
  lipo -create -output "$app/Contents/MacOS/$p" "${built[@]}"
  if LC_ALL=C grep -qF "$HOME/" "$app/Contents/MacOS/$p"; then stop "$p holds the name of this Mac's user."; fi
done
cp -R extension/chromium extension/firefox "$app/Contents/Resources/extension/"
# The add-on that Mozilla has signed, see extension/SIGNING.md. Later nothing can go in: that breaks the signature of the app.
if [ -e extension/swath.xpi ]; then cp extension/swath.xpi "$app/Contents/Resources/extension/"; fi
node tools/licences.mjs "$app/Contents/Resources/LICENSES.txt" aarch64-apple-darwin
sed "s/@VERSION@/$version/" tools/mac/Info.plist > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/Swath.iconset"
rustc -O --edition 2024 tools/mac/icon.rs -o "$work/icon"
"$work/icon" "$work/Swath.iconset"
iconutil -c icns "$work/Swath.iconset" -o "$app/Contents/Resources/Swath.icns"

# "-" is a signature without a name. Apple silicon runs nothing that has none. What is inside comes first.
xattr -cr "$app"
codesign --force --sign - --identifier app.swath.host "$app/Contents/MacOS/swath-host"
codesign --force --sign - "$app"
codesign --verify --deep --strict --verbose=2 "$app"
says=$("$app/Contents/MacOS/swath" --version)
[ "$says" = "$version" ] || stop "The app says it is version $says, not $version."

# Without the notes that macOS keeps beside files: in a zip they become files of their own, which break the signature.
ditto -c -k --norsrc --keepParent "$app" "dist/Swath-$version-mac.zip"
du -sh "$app" "dist/Swath-$version-mac.zip"
