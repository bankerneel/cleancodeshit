#!/usr/bin/env bash
# Packs a built Mac app the way the updater unpacks it, and checks that the app
# and its signature come out whole.
#   pack-mac-update.sh <App.app> <output.app.tar.gz>
set -euo pipefail

app=$1
output=$2
test -d "$app"
mkdir -p "$(dirname "$output")"
# Without this, tar adds files with the Mac's own attributes, which would break
# the signature of the app.
COPYFILE_DISABLE=1 tar -czf "$output" -C "$(dirname "$app")" "$(basename "$app")"

check=$(mktemp -d)
trap 'rm -rf "$check"' EXIT
tar -xzf "$output" -C "$check"
unpacked="$check/$(basename "$app")"
codesign --verify --deep --strict "$unpacked"
diff -r "$app" "$unpacked"
if tar -tzf "$output" | grep -q '/\._'; then
  echo "The archive holds files with Mac attributes." >&2
  exit 1
fi
