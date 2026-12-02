#!/usr/bin/env bash
# Install from the three files published with a Clean Code Shit release.
set -eu

die() { printf 'install.sh: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -ne 0 ] || die 'Run this installer as your regular user.'
[ -n "${HOME:-}" ] && [ "$HOME" != / ] || die 'HOME must name your user directory.'

source_dir=$(cd -P -- "$(dirname -- "$0")" && pwd -P)
source_file="$source_dir/cleancodeshit"
checksum_file="$source_dir/cleancodeshit.sha256"
[ -f "$source_file" ] && [ -f "$checksum_file" ] || die 'Put cleancodeshit and cleancodeshit.sha256 beside install.sh.'

if command -v sha256sum >/dev/null 2>&1; then
  sha256() { sha256sum <"$1"; }
elif command -v shasum >/dev/null 2>&1; then
  sha256() { shasum -a 256 <"$1"; }
else
  die 'Install sha256sum or shasum to verify the release.'
fi

expected=$(cat -- "$checksum_file")
if [[ ! "$expected" =~ ^[0-9a-fA-F]{64}[[:blank:]][[:blank:]]cleancodeshit$ ]]; then
  die 'Invalid checksum file.'
fi
expected=${expected%%[[:blank:]]*}
expected=$(printf '%s' "$expected" | LC_ALL=C tr '[:upper:]' '[:lower:]')
actual=$(sha256 "$source_file")
actual=${actual%%[[:blank:]]*}
[ "$actual" = "$expected" ] || die 'Checksum mismatch. Nothing was installed.'
printf 'Verified SHA-256 for %s\n' "$source_file"

home_dir=$(CDPATH='' cd -P -- "$HOME" && pwd -P)
[ "$home_dir" != / ] || die 'HOME must name your user directory.'
destination="$home_dir/.local/bin"
[ ! -L "$home_dir/.local" ] && [ ! -L "$destination" ] || die 'The destination contains a symbolic link.'
mkdir -p -- "$destination"
[ "$(CDPATH='' cd -P -- "$destination" && pwd -P)" = "$destination" ] || die 'The destination changed.'
staged=''
alias_stage=''
cleanup() {
  [ -z "$staged" ] || rm -f -- "$staged"
  if [ -n "$alias_stage" ]; then
    rm -f -- "$alias_stage/ccsh"
    rmdir -- "$alias_stage" 2>/dev/null || :
  fi
}
trap cleanup EXIT
trap 'exit 130' INT TERM

staged=$(mktemp "$destination/.cleancodeshit.XXXXXX")
install -m 755 -- "$source_file" "$staged"
actual=$(sha256 "$staged")
[ "${actual%%[[:blank:]]*}" = "$expected" ] || die 'The release file changed while copying.'
[ ! -d "$destination/cleancodeshit" ] && [ ! -L "$destination/cleancodeshit" ] || die 'Destination is a symbolic link or an existing directory.'
mv -f -- "$staged" "$destination/cleancodeshit"
staged=''
printf 'Installed %s\n' "$destination/cleancodeshit"

# The short name is a relative link to cleancodeshit. It never replaces anything:
# a file, directory or link (even a dangling one) named ccsh in the destination
# or anywhere else on PATH is left alone unless it is our own link.
link="$destination/ccsh"
alias_state=failed
alias_blocker=
points_here() {
  local target
  target=$(readlink -- "$1" 2>/dev/null) || return 1
  [ "$target" = cleancodeshit ] || [ "$target" = "$destination/cleancodeshit" ]
}
if [ -L "$link" ] || [ -e "$link" ]; then
  if [ -L "$link" ] && points_here "$link"; then
    alias_state=present
  else
    alias_state=skip
    alias_blocker=$link
  fi
else
  if [ -n "${PATH:-}" ]; then
    rest=$PATH:
    while [ -n "$rest" ]; do
      entry=${rest%%:*}
      rest=${rest#*:}
      dir=${entry:-.}
      real=$(CDPATH='' cd -P -- "$dir" 2>/dev/null && pwd -P) || continue
      [ "$real" != "$destination" ] || continue
      candidate="${real%/}/ccsh"
      if [ -L "$candidate" ] || [ -e "$candidate" ]; then
        alias_state=skip
        alias_blocker=$candidate
        break
      fi
    done
  fi
  if [ "$alias_state" != skip ]; then
    # Stage in a private directory on the same filesystem, then hard-link by
    # basename in destination so ln -P rejects any existing entry (including a
    # directory) with EEXIST and never nests or replaces.
    if alias_stage=$(mktemp -d "$destination/.ccsh.XXXXXX" 2>/dev/null) &&
       ln -s -- cleancodeshit "$alias_stage/ccsh" 2>/dev/null &&
       (CDPATH='' cd -P -- "$destination" && ln -P -- "$alias_stage/ccsh") 2>/dev/null; then
      alias_state=created
    elif [ -L "$link" ] || [ -e "$link" ]; then
      if [ -L "$link" ] && points_here "$link"; then
        alias_state=present
      else
        alias_state=skip
        alias_blocker=$link
      fi
    fi
  fi
fi
case "$alias_state" in
  created) printf 'Installed %s (a link to cleancodeshit)\n' "$link" ;;
  present) printf 'Kept %s (already a link to cleancodeshit)\n' "$link" ;;
  skip) printf "Skipped ccsh: %s already exists and is not this installer's link. To use that name for cleancodeshit anyway, add: alias ccsh=cleancodeshit\n" "$alias_blocker" ;;
  *) printf 'Could not create %s (a link to cleancodeshit). To use that name anyway, add: alias ccsh=cleancodeshit\n' "$link" ;;
esac

names=cleancodeshit
case "$alias_state" in
  created|present) names='cleancodeshit or ccsh' ;;
esac
case ":$PATH:" in
  *":$destination:"*) ;;
  *) printf 'Add %s to your PATH to run %s by name.\n' "$destination" "$names" ;;
esac
