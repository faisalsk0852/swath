#!/bin/sh
# Installs Swath on a Mac, or brings it up to date:
#   curl -fsSL https://raw.githubusercontent.com/faisalsk0852/swath/main/tools/mac/install.sh | sh
# It loads the newest version from GitHub, checks it, puts it into Applications and opens it.
# Downloads and settings stay as they are. It needs no password and no sudo.
set -eu

home=https://github.com/faisalsk0852/swath
# The public half of the key that signs every version, the same as KEY in app/src/update.rs.
key='129b02a397cc0a871124b6d0c86afcb19c607a15c2f3296fe3fc3c37665c8e49a33631bc9b6c09b1575940439d4d322c5ad2ade3f018d5e83628bf47dcd7278c'

stop() { echo "$1" >&2; exit 1; }
load() { curl -fL --proto '=https' --proto-redir '=https' "$@"; }
runs() { pgrep -x -u "$(id -u)" swath >/dev/null; }

# From hexadecimal digits to bytes.
bytes() { for b in $(printf %s "$1" | sed 's/../& /g'); do printf "\\$(printf %03o "0x$b")"; done; }

# One of the two numbers of a signature as openssl reads it: no 00 in front, but one before 80 and above.
number() {
  n=$1
  while case $n in 00??*) ;; *) false ;; esac; do n=${n#00}; done
  case $n in [89a-f]*) n=00$n ;; esac
  printf '02%02x%s' $((${#n} / 2)) "$n"
}

# Is the signature in $2 (both numbers, hexadecimal) the owner's, for the file $1?
is_signed() {
  case $2 in *[!0-9a-f]*) return 1 ;; esac
  [ ${#2} -eq 128 ] || return 1
  both=$(number "$(printf %s "$2" | cut -c1-64)")$(number "$(printf %s "$2" | cut -c65-128)")
  bytes "$(printf '30%02x' $((${#both} / 2)))$both" >"$1.der"
  {
    echo '-----BEGIN PUBLIC KEY-----'
    # In front of the key: "ECDSA, P-256".
    bytes "3059301306072a8648ce3d020106082a8648ce3d03010703420004$key" | openssl base64
    echo '-----END PUBLIC KEY-----'
  } >"$1.pem"
  [ "$(openssl dgst -sha256 -verify "$1.pem" -signature "$1.der" "$1" 2>/dev/null)" = 'Verified OK' ]
}

# However this ends: the old Swath is back when there is no new one, and nothing else stays.
tidy() {
  if [ -d "$work/old.app" ] && [ ! -e "$app" ]; then mv "$work/old.app" "$app" || return; fi
  rm -rf "$work"
}

main() {
  [ "$(uname -s)" = Darwin ] || stop 'This is for the Mac. Swath for Windows is at the same address.'
  [ "$(id -u)" -ne 0 ] || stop 'Please run this without sudo.'
  macos=$(sw_vers -productVersion)
  [ "${macos%%.*}" -ge 13 ] || stop "Swath needs macOS 13 or later. This Mac has $macos."

  newest=$(load -sSI -o /dev/null -w '%{url_effective}' "$home/releases/latest") || stop 'GitHub does not answer. Please try again later.'
  version=${newest##*/tag/v}
  case $version in '' | *[!0-9.]*) stop 'There is no version of Swath to load yet.' ;; esac

  folder=/Applications
  if [ ! -w "$folder" ] || [ -d "$HOME/Applications/Swath.app" ]; then folder=$HOME/Applications; fi
  mkdir -p "$folder"
  app=$folder/Swath.app
  work=$(mktemp -d "$folder/.swath.XXXXXX")
  trap tidy EXIT
  trap 'exit 1' HUP INT TERM

  echo "Loading Swath $version"
  zip=$work/swath.zip
  load --progress-bar -o "$zip" "$home/releases/download/v$version/Swath-$version-mac.zip" || stop 'Swath could not be loaded. Nothing has changed.'
  if [ -n "$key" ]; then
    signature=$(load -sS "$home/releases/download/v$version/Swath-$version-mac.zip.sig") || stop 'The signature could not be loaded. Nothing has changed.'
    is_signed "$zip" "$signature" || stop 'This file is not signed by the maker of Swath. Nothing has changed.'
  else
    echo 'Versions of Swath are not signed yet, so this one is not checked.'
  fi
  ditto -x -k "$zip" "$work/new" && codesign --verify --deep --strict "$work/new/Swath.app" || stop 'The file is damaged. Nothing has changed.'
  # An old version is signed too, so it has to say itself which one it is.
  [ "$("$work/new/Swath.app/Contents/MacOS/swath" --version)" = "$version" ] || stop "This is not Swath $version, or it does not run on this Mac. Nothing has changed."

  if runs; then
    echo 'Swath is open. It closes now and opens again when it is done. What it has loaded so far stays.'
    osascript -e 'tell application id "app.swath" to quit' >/dev/null 2>&1 || echo 'Please quit Swath yourself, in its menu at the top of the screen.'
    left=60
    while runs; do
      [ "$left" -gt 0 ] || stop 'Swath is still open, so nothing has changed. Quit it and run this line again.'
      left=$((left - 1))
      sleep 1
    done
  fi

  if [ -e "$app" ]; then
    mv "$app" "$work/old.app" || stop "macOS does not let this window replace $app. Move the old Swath to the Trash yourself and run this line again."
  fi
  mv "$work/new/Swath.app" "$app"
  echo "Swath $version is in $folder."
  open "$app"
}

# In the last line, so that nothing happens when only half of this file arrives.
main
