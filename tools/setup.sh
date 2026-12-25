#!/usr/bin/env bash
# Once on a new PC, after installing Rust: builds the small helper and writes .cargo/config.toml.
set -e
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
root="$(cygpath -m "$PWD")"
cargo="${CARGO_HOME:-$HOME/.cargo}"
back() { cygpath -w "$1" | sed 's/[\\&|]/\\&/g'; }
sed -e "s|@ROOT@|$root|" -e "s|@ROOTW@|$(back "$PWD")|" -e "s|@CARGOW@|$(back "$cargo")|" .cargo/config.template.toml > .cargo/config.toml
[ -e tools/dlltool.exe ] || (cd /tmp && rustc -O "$root/tools/dlltool.rs" -o "$root/tools/dlltool.exe")
