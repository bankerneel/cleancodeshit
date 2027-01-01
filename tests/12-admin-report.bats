#!/usr/bin/env bats

load test_helper

teardown() {
  local dir
  for dir in "${RESTRICTED_DIRS[@]}"; do
    [ ! -d "$dir" ] || chmod u+rwx "$dir"
  done
}

restrict_dir() {
  RESTRICTED_DIR="$1"
  RESTRICTED_DIRS[${#RESTRICTED_DIRS[@]}]="$RESTRICTED_DIR"
  chmod "$2" "$RESTRICTED_DIR"
  [ ! -w "$RESTRICTED_DIR" ] || skip "fixture filesystem does not enforce Unix permissions"
}

no_sudo_called() {
  [ "$(command -v sudo)" = "$TESTS_DIR/shims/sudo" ] || return 1
  ! grep -Eq '^sudo([[:space:]]|$)' "$CCS_CLEANUP_LOG"
}

@test "npm EACCES offers a retry that defaults to No and reports measured bytes" {
  fixture "$HOME/.npm/_cacache/content-v2/package"
  restrict_dir "$HOME/.npm/_cacache/content-v2" 555
  export CCS_NPM_CLEAN_ERROR="$RESTRICTED_DIR/package" CCS_TEST_STDOUT_TTY=1
  export TERM=xterm-256color COLORTERM=truecolor
  unset NO_COLOR
  size=$(du -sk "$HOME/.npm/_cacache" | awk '{ printf "%.1f KiB", $1 }')
  run ccs_confirm $'y\n' --select npm --ascii
  [ "$status" -eq 1 ]
  has "$size in 1 item(s) needs admin rights"
  has $'\033[38;2;255;200;61mneeds admin\033[0m'
  has "Files owned by root"
  lacks "failed (exit"
  has "Remove them with admin rights?"
  has "[y/N]"
  [ -f "$RESTRICTED_DIR/package" ]
  grep -F "needs admin: $HOME/.npm/_cacache" "$XDG_STATE_HOME/cleancodeshit"/cleancodeshit-*
  no_sudo_called
}

@test "a successful tool that leaves blocked cache bytes also reports needs admin" {
  fixture "$HOME/.npm/_cacache/content-v2/package"
  restrict_dir "$HOME/.npm/_cacache/content-v2" 555
  run ccs_confirm y --select npm --yes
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
  run ccs_confirm $'y\ny' --dry-run --select npm
  [ "$status" -eq 0 ]
  has "Dry run: nothing was changed."
  lacks "Remove them with admin rights?"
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
  run ccs_confirm $'y\ny' --select npm
  [ "$status" -eq 1 ]
  has "failed (exit 1)"
  lacks "needs admin"
  lacks "Remove them with admin rights?"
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
  RESTRICTED_DIRS[${#RESTRICTED_DIRS[@]}]="$HOME/.npm/_cacache/private"
  export CCS_NPM_REPLACEMENT="$HOME/replacement" CCS_NPM_CLEAN_ERROR="$HOME/.npm/_cacache/private/package"
  run ccs_confirm y --select npm
  [ "$status" -eq 1 ]
  lacks "needs admin"
  [ -f "$HOME/.npm/_cacache/private/package" ]
  [ -f "$HOME/npm-original/_cacache/package" ]
  no_sudo_called
}

admin_fixture() {
  export CCS_SUDO_CASE="$1" CCS_TEST_STDOUT_TTY=1
  case "$CCS_REAL_UNAME" in
    Linux) ADMIN_LOG_DIR="$XDG_STATE_HOME/cleancodeshit" ;;
    Darwin) ADMIN_LOG_DIR="$HOME/Library/Logs/cleancodeshit" ;;
    *) skip "native Linux or macOS utilities required" ;;
  esac
  export CCS_FAKE_UNAME="$CCS_REAL_UNAME"
  fixture "$HOME/.npm/_cacache/private/package"
  fixture "$CASE_ROOT/outside/package"
  restrict_dir "$HOME/.npm/_cacache/private" 555
  export CCS_NPM_CLEAN_ERROR="$RESTRICTED_DIR/package"
}

@test "interactive stdin with redirected stdout never offers or runs sudo" {
  admin_fixture success
  unset CCS_TEST_STDOUT_TTY
  run ccs_confirm $'y\ny' --select npm
  [ "$status" -eq 1 ]
  has "Rerun interactively"
  lacks "Remove them with admin rights?"
  [ -f "$RESTRICTED_DIR/package" ]
  no_sudo_called
}

@test "approved retries authenticate once and remove only selected paths with the fixed shell" {
  admin_fixture success
  fixture "$HOME/.npm/_npx/private/package"
  restrict_dir "$HOME/.npm/_npx/private" 555
  fixture "$HOME/.bun/install/cache/unselected/package"

  run ccs_confirm $'y\ny' --select npm,npx
  [ "$status" -eq 0 ]
  has "Admin retry deletes these paths in full"
  has "$HOME/.npm/_cacache"
  has "$HOME/.npm/_npx"
  has "[admin]"
  lacks "needs admin"
  [ ! -e "$HOME/.npm/_cacache" ]
  [ ! -e "$HOME/.npm/_npx" ]
  [ -f "$HOME/.bun/install/cache/unselected/package" ]
  [ -f "$CASE_ROOT/outside/package" ]
  [ "$(grep -Fc $'sudo\t-v' "$CCS_CLEANUP_LOG")" -eq 1 ]
  [ "$(grep -Fc $'sudo\t-n\t-u\troot\t--\t/bin/sh\t-c\t' "$CCS_CLEANUP_LOG")" -eq 2 ]
  [ "$(grep -Fc $'\tcache\tclean\t' "$CCS_CLEANUP_LOG")" -eq 1 ]
  grep -F 'admin authentication exit 0' "$ADMIN_LOG_DIR"/cleancodeshit-*
  grep -F "admin retry exit 0 for $HOME/.npm/_cacache" "$ADMIN_LOG_DIR"/cleancodeshit-*
  if [ "$CCS_REAL_UNAME" = Darwin ]; then
    [ "$(stat -f '%Lp' "$ADMIN_LOG_DIR"/cleancodeshit-*)" = 600 ]
  else
    [ "$(stat -c '%a' "$ADMIN_LOG_DIR"/cleancodeshit-*)" = 600 ]
  fi
}

@test "tools that keep a part of their folder never get an admin retry of the whole folder" {
  admin_fixture success
  export PNPM_HOME="$HOME/caches/pnpm" UV_CACHE_DIR="$HOME/caches/uv"
  export GOCACHE="$HOME/caches/go-build" HOMEBREW_CACHE="$HOME/caches/brew"
  local folder folders=("$HOME/caches/pnpm/store/v10" "$HOME/caches/uv" "$HOME/caches/go-build" "$HOME/caches/brew")
  for folder in "${folders[@]}"; do
    fixture "$folder/private/in-use"
    restrict_dir "$folder/private" 555
  done

  run ccs_confirm $'y\ny' --select pnpm,uv,go,brew
  [ "$status" -eq 1 ]
  has "4 item(s) needs admin rights"
  has "These folders, or some files in them, belong to another owner"
  has "There is no admin retry here"
  has "See 'Files owned by root' in the README"
  lacks "Admin retry deletes"
  lacks "Remove them with admin rights?"
  for folder in "${folders[@]}"; do
    has "     $folder"
    [ -f "$folder/private/in-use" ]
  done
  no_sudo_called

  run ccs_confirm y --select pnpm,uv,go,brew --yes
  [ "$status" -eq 1 ]
  has "There is no admin retry here"
  lacks "Rerun interactively"
  no_sudo_called
}

@test "an admin retry for one item leaves the folder of a tool that keeps a part alone" {
  admin_fixture success
  export UV_CACHE_DIR="$HOME/caches/uv"
  fixture "$HOME/caches/uv/private/in-use"
  restrict_dir "$HOME/caches/uv/private" 555

  run ccs_confirm $'y\ny' --select npm,uv
  [ "$status" -eq 1 ]
  has "Admin retry deletes these paths in full"
  has "1 item(s) needs admin rights"
  [ ! -e "$HOME/.npm/_cacache" ]
  [ -f "$HOME/caches/uv/private/in-use" ]
  [ "$(grep -Fc $'sudo\t-n\t-u\troot\t--\t/bin/sh\t-c\t' "$CCS_CLEANUP_LOG")" -eq 1 ]
  ! grep -F "admin retry removing $HOME/caches/uv" "$ADMIN_LOG_DIR"/cleancodeshit-*
}

# npm clears its whole folder. The others keep a part of it, and keeps_part_of_folder
# names them. This list makes whoever adds a tool decide on which side it belongs.
@test "every item that a tool cleans is known to clear its folder or to keep a part" {
  tools=$(awk '/^clean_[a-z_]+\(\)/ { name = $1; sub(/^clean_/, "", name); sub(/\(.*/, "", name) }
    /run_in_home_cache "/ { print name }' "$PRODUCT" | sort | paste -sd ' ' -)
  [ "$tools" = "brew go npm pnpm uv" ]
  grep -Fq 'pnpm|uv|go|brew) ;; *) return 1' "$PRODUCT"
}

@test "failed authentication does not run the removal shell and keeps needs admin" {
  admin_fixture auth-failure
  run ccs_confirm $'y\ny' --select npm
  [ "$status" -eq 1 ]
  has "needs admin"
  lacks "[admin]"
  [ "$(grep -Fc $'sudo\t-v' "$CCS_CLEANUP_LOG")" -eq 1 ]
  ! grep -Fq $'sudo\t-n' "$CCS_CLEANUP_LOG"
  [ -f "$RESTRICTED_DIR/package" ]
  grep -F 'admin authentication exit 1' "$ADMIN_LOG_DIR"/cleancodeshit-*
}

@test "the user-side recheck refuses a leaf symlink placed during authentication" {
  admin_fixture auth-symlink
  RESTRICTED_DIRS[${#RESTRICTED_DIRS[@]}]="$HOME/.npm/original/private"
  run ccs_confirm $'y\ny' --select npm
  [ "$status" -eq 1 ]
  [ -L "$HOME/.npm/_cacache" ]
  [ -f "$CASE_ROOT/outside/package" ]
  [ -f "$HOME/.npm/original/private/package" ]
  ! grep -Fq $'sudo\t-n' "$CCS_CLEANUP_LOG"
  grep -F 'admin retry skipped changed or ineligible path' "$ADMIN_LOG_DIR"/cleancodeshit-*
}

@test "the exact removal shell refuses a parent replaced after the user-side check" {
  admin_fixture parent-swap
  RESTRICTED_DIRS[${#RESTRICTED_DIRS[@]}]="$HOME/.npm.original/_cacache/private"
  run ccs_confirm $'y\ny' --select npm
  [ "$status" -eq 1 ]
  [ -f "$HOME/.npm/_cacache/package" ]
  [ -f "$HOME/.npm.original/_cacache/private/package" ]
  grep -F 'admin retry exit 65' "$ADMIN_LOG_DIR"/cleancodeshit-*
}

@test "the exact removal shell refuses a symlink present before its leaf check" {
  admin_fixture early-symlink
  RESTRICTED_DIRS[${#RESTRICTED_DIRS[@]}]="$HOME/.npm/_cacache.original/private"
  run ccs_confirm $'y\ny' --select npm
  [ "$status" -eq 1 ]
  [ -L "$HOME/.npm/_cacache" ]
  [ -f "$CASE_ROOT/outside/package" ]
  [ -f "$HOME/.npm/_cacache.original/private/package" ]
  grep -F 'admin retry exit 66' "$ADMIN_LOG_DIR"/cleancodeshit-*
}

@test "rm unlinks a symlink placed after the final leaf check and leaves its target alone" {
  admin_fixture late-symlink
  RESTRICTED_DIRS[${#RESTRICTED_DIRS[@]}]="$HOME/.npm/_cacache.original/private"
  run ccs_confirm $'y\ny' --select npm
  [ "$status" -eq 0 ]
  has "[admin]"
  [ ! -L "$HOME/.npm/_cacache" ]
  [ -f "$CASE_ROOT/outside/package" ]
  [ -f "$HOME/.npm/_cacache.original/private/package" ]
  grep -F 'admin retry exit 0' "$ADMIN_LOG_DIR"/cleancodeshit-*
}

@test "the exact removal shell refuses a native mount on the leaf after the user-side check" {
  [ "${CI:-}" = true ] && [ "$CCS_REAL_UNAME" = Linux ] || skip "Linux CI only"
  command -v unshare >/dev/null && unshare --user --map-root-user --mount --propagation private true 2>/dev/null ||
    skip "unprivileged private mount namespaces unavailable"
  admin_fixture mount
  run ccs_confirm $'y\ny' --select npm
  [ "$status" -eq 1 ]
  if grep -Fq 'admin retry exit 77' "$ADMIN_LOG_DIR"/cleancodeshit-*; then skip "tmpfs mount unavailable in user namespace"; fi
  [ -f "$RESTRICTED_DIR/package" ]
  grep -F 'admin retry exit 68' "$ADMIN_LOG_DIR"/cleancodeshit-*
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
