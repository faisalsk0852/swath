#!/usr/bin/env bash
# Builds the folder to hand out: dist/Swath with both programs and the extension.
set -e
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
[ -e .cargo/config.toml ] && [ -e tools/dlltool.exe ] || bash tools/setup.sh
cargo build --release -p swath -p swath-link -p swath-setup
node extension/build.mjs
# Nothing old may stay in there: the browsers load whatever they find.
rm -rf dist/Swath/extension
mkdir -p dist/Swath/extension
for f in swath.exe swath-host.exe; do
  rm -f "dist/Swath/$f.old" 2>/dev/null || true
  # Windows does not let a running program be overwritten, but it can be renamed. The new one counts from its next start.
  cp "target/release/$f" "dist/Swath/$f" 2>/dev/null || { mv "dist/Swath/$f" "dist/Swath/$f.old" && cp "target/release/$f" "dist/Swath/$f"; }
done
cp -r extension/chromium extension/firefox dist/Swath/extension/
# Signed by Mozilla, so that Firefox keeps it. See extension/SIGNING.md.
[ ! -f extension/swath.xpi ] || cp extension/swath.xpi dist/Swath/extension/
cp docs/START.md "dist/Swath/START.md"
node tools/licences.mjs dist/Swath/LICENSES.txt
du -sh dist/Swath
