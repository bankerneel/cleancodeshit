#!/usr/bin/env bats

load test_helper

teardown() {
  if [ -n "${RESTRICTED_DIR:-}" ] && [ -d "$RESTRICTED_DIR" ]; then
    chmod u+rwx -- "$RESTRICTED_DIR"
  fi
}

restrict_dir() {
  RESTRICTED_DIR="$1"
  chmod "$2" -- "$RESTRICTED_DIR"
  [ ! -w "$RESTRICTED_DIR" ] || skip "fixture filesystem does not enforce Unix permissions"
}

no_sudo_called() {
  [ "$(command -v sudo)" = "$TESTS_DIR/shims/sudo" ] || return 1
  ! grep -Eq '^sudo([[:space:]]|$)' "$CCS_CLEANUP_LOG"
}

@test "npm EACCES leaves measured bytes, reports needs admin, and never asks for sudo" {
  fixture "$HOME/.npm/_cacache/content-v2/package"
  restrict_dir "$HOME/.npm/_cacache/content-v2" 555
  export CCS_NPM_CLEAN_ERROR="$RESTRICTED_DIR/package" CCS_TEST_STDOUT_TTY=1
  export TERM=xterm-256color COLORTERM=truecolor
  unset NO_COLOR
  size=$(du -sk "$HOME/.npm/_cacache" | awk '{ printf "%.1f KiB", $1 }')
  run ccs_confirm $'y\ny' --select npm --ascii
  [ "$status" -eq 1 ]
  has "$size in 1 item(s) needs admin rights"
  has $'\033[38;2;255;200;61mneeds admin\033[0m'
  has "Files owned by root"
  lacks "failed (exit"
  lacks "Remove them with admin rights?"
  [ -f "$RESTRICTED_DIR/package" ]
  grep -F "needs admin: $HOME/.npm/_cacache" "$XDG_STATE_HOME/cleancodeshit"/cleancodeshit-*
  no_sudo_called
}

@test "a successful tool that leaves blocked cache bytes also reports needs admin" {
  fixture "$HOME/.npm/_cacache/content-v2/package"
  restrict_dir "$HOME/.npm/_cacache/content-v2" 555
  run ccs --select npm --yes
  [ "$status" -eq 1 ]
  has "1 item(s) needs admin rights"
  lacks "Proceed?"
  lacks "Remove them with admin rights?"
  lacks $'\033['
  no_sudo_called
}

@test "a partially readable cache shows a lower bound and stays intact with no-sudo" {
  fixture "$HOME/.bun/install/cache/open/package"
  fixture "$HOME/.bun/install/cache/private/package"
  restrict_dir "$HOME/.bun/install/cache/private" 000
  run ccs_confirm y --select bun --no-sudo
  [ "$status" -eq 1 ]
  [[ "$output" =~ \>=.*' in 1 item(s) needs admin rights' ]]
  lacks "Files owned by root"
  lacks "Remove them with admin rights?"
  [ -f "$HOME/.bun/install/cache/open/package" ]
  no_sudo_called
}

@test "declining cleanup and dry runs leave blocked caches alone" {
  fixture "$HOME/.npm/_cacache/content-v2/package"
  restrict_dir "$HOME/.npm/_cacache/content-v2" 555
  run ccs_confirm n --select npm
  [ "$status" -eq 0 ]
  has "Cancelled. Nothing changed."
  run ccs --dry-run --select npm --yes --no-sudo
  [ "$status" -eq 0 ]
  has "Dry run: nothing was changed."
  [ -f "$RESTRICTED_DIR/package" ]
  [ ! -d "$XDG_STATE_HOME/cleancodeshit" ]
  ! grep -F $'\tcache\tclean' "$CCS_CLEANUP_LOG"
  no_sudo_called
}

@test "an unrelated npm EACCES and an unselected blocked path give no admin result" {
  fixture "$HOME/.npm/_cacache/package"
  fixture "$HOME/.npm/_npx/private/package"
  restrict_dir "$HOME/.npm/_npx/private" 555
  export CCS_NPM_CLEAN_ERROR="$HOME/.npm/_npx/private/package"
  run ccs --select npm --yes
  [ "$status" -eq 1 ]
  has "failed (exit 1)"
  lacks "needs admin"
  no_sudo_called
}

@test "mounted cache entries are left alone and never reported as admin candidates" {
  fixture "$HOME/.npm/_cacache/mounted/package"
  restrict_dir "$HOME/.npm/_cacache/mounted" 555
  export CCS_FAKE_MOUNT="$RESTRICTED_DIR"
  run ccs --select npm --yes
  [ "$status" -eq 1 ]
  lacks "needs admin"
  [ -f "$RESTRICTED_DIR/package" ]
  no_sudo_called
}

@test "a changed catalog directory is never reported as an admin candidate" {
  fixture "$HOME/.npm/_cacache/package"
  fixture "$HOME/replacement/_cacache/private/package"
  restrict_dir "$HOME/replacement/_cacache/private" 555
  RESTRICTED_DIR="$HOME/.npm/_cacache/private"
  export CCS_NPM_REPLACEMENT="$HOME/replacement" CCS_NPM_CLEAN_ERROR="$HOME/.npm/_cacache/private/package"
  run ccs_confirm y --select npm
  [ "$status" -eq 1 ]
  lacks "needs admin"
  [ -f "$RESTRICTED_DIR/package" ]
  [ -f "$HOME/npm-original/_cacache/package" ]
  no_sudo_called
}

@test "a replaced symlink ancestor and an external cache override stay out of admin reporting" {
  fixture "$HOME/.npm/_cacache/package"
  fixture "$CASE_ROOT/outside/_cacache/package"
  link_dir "$CASE_ROOT/outside" "$HOME/replacement" || skip "directory symlinks unavailable"
  export CCS_NPM_REPLACEMENT="$HOME/replacement" CCS_NPM_CLEAN_ERROR="$HOME/.npm/_cacache/package"
  run ccs_confirm y --select npm
  [ "$status" -eq 1 ]
  lacks "needs admin"
  lacks "Remove them with admin rights?"
  export npm_config_cache="$CASE_ROOT/outside"
  run ccs --select npm --yes
  [ "$status" -eq 2 ]
  [ -f "$CASE_ROOT/outside/_cacache/package" ]
  no_sudo_called
}

@test "startup still refuses root before scanning or writing a log" {
  assert_fake_home
  # shellcheck disable=SC2016
  run "${BASH_UNDER_TEST:-bash}" -c 'id() { echo 0; }; product=$1; shift; . "$product"' ccs "$PRODUCT"
  [ "$status" -eq 1 ]
  has "do not run this as root"
  [ ! -s "$CCS_CLEANUP_LOG" ]
  [ ! -d "$XDG_STATE_HOME/cleancodeshit" ]
  no_sudo_called
}

@test "a blocked danger item still requires the full typed confirmation" {
  fixture "$HOME/.codex/history.jsonl"
  restrict_dir "$HOME/.codex" 555
  run ccs_confirm y --select codex_history
  [ "$status" -eq 0 ]
  has "Cancelled. Nothing changed."
  [ ! -d "$XDG_STATE_HOME/cleancodeshit" ]
  run ccs_confirm yes --select codex_history
  [ "$status" -eq 1 ]
  has "1 item(s) needs admin rights"
  [ -f "$HOME/.codex/history.jsonl" ]
  no_sudo_called
}

@test "the banner credit is dim on color terminals and plain with NO_COLOR or --ascii" {
  credit='Created by Neel Banker, based on real-life usage.'
  export CCS_TEST_STDOUT_TTY=1 TERM=xterm-256color COLORTERM=truecolor
  unset NO_COLOR CLEANCODESHIT_ASCII
  run ccs_confirm '' --list
  [ "$status" -eq 0 ]
  has $'\033[38;2;142;145;155m'"$credit"$'\033[0m'
  [ "$(grep -Fc "$credit" <<< "$output")" -eq 1 ]
  run ccs_confirm '' --list --ascii
  [ "$status" -eq 0 ]
  has $'\n  '"$credit"$'\n'
  [ "$(grep -Fc "$credit" <<< "$output")" -eq 1 ]
  export NO_COLOR=1
  fixture "$HOME/.bun/install/cache/package"
  run ccs_confirm y --select bun
  [ "$status" -eq 0 ]
  has $'\n  '"$credit"$'\n'
  lacks $'\033['
  [ "$(grep -Fc "$credit" <<< "$output")" -eq 1 ]
  ! grep -F "$credit" "$XDG_STATE_HOME/cleancodeshit"/cleancodeshit-*
}
