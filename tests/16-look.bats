#!/usr/bin/env bats

load test_helper

setup_look() {
  CONSOLE="$CASE_ROOT/console"
  : > "$CONSOLE"
  mkdir -p -- "$CASE_ROOT/bin"
  export CONSOLE PATH="$CASE_ROOT/bin:$PATH"
  export TERM=xterm-256color COLORTERM=truecolor CLEANCODESHIT_ASCII=1 COLUMNS=120
  unset NO_COLOR
  printf '#!/usr/bin/env bash\nprintf "%%s\\\\n" header "sample 1000000 700000 300000 70%% /"\n' > "$CASE_ROOT/bin/df"
  # Every measured folder is 1 MiB, so the sums below are exact.
  # The shim expands these arguments.
  # shellcheck disable=SC2016
  printf '#!/usr/bin/env bash\nprintf "1024\\t%%s\\n" "${@: -1}"\n' > "$CASE_ROOT/bin/du"
  chmod +x "$CASE_ROOT/bin/df" "$CASE_ROOT/bin/du"
}

teardown() {
  local dir="$HOME/.cargo/registry/cache/private"
  [ ! -d "$dir" ] || chmod u+rwx "$dir"
}

# Two safe items, one caution item and one danger item, in three groups.
sample_items() {
  fixture "$HOME/.npm/_cacache/fixture"
  fixture "$HOME/.cargo/registry/cache/fixture"
  fixture "$HOME/.gradle/caches/fixture"
  fixture "$HOME/.claude/projects/demo/session.jsonl"
}

screen_has() { final_lines | grep -F -- "$1"; }
screen_matches() { final_lines | grep -E -- "$1"; }
screen_lacks() { if final_lines | grep -E -- "$1"; then return 1; fi; }

@test "the color screen gives every group its color and total" {
  setup_look
  sample_items
  run ccs_terminal --list
  [ "$status" -eq 0 ]
  grep -aF $'\033[38;2;0;168;136m##\033[0m   \033[1mPackage managers' "$CONSOLE"
  grep -aF $'\033[38;2;51;140;237m##\033[0m   \033[1mBuild and tool caches' "$CONSOLE"
  grep -aF $'\033[38;2;109;107;220m##\033[0m   \033[1mAI coding agents' "$CONSOLE"
  screen_matches '^  ##   Package managers +1\.0 MiB  Packages kept'
  screen_matches '^  ##   Build and tool caches +2\.0 MiB  Leftovers'
}

@test "the color summary comes last and its presets match what s and a pick" {
  setup_look
  sample_items
  run ccs_terminal --list
  [ "$status" -eq 0 ]
  screen_has 'You can free up to  4.0 MiB'
  screen_matches '^   SAFE +2 items +2\.0 MiB'
  screen_matches '^   ALL +3 items +3\.0 MiB  safe, and 1 marked caution'
  screen_matches '^   DANGER +1 item +1\.0 MiB  can lose data'
  screen_lacks 'Listed:'
  [ "$(final_lines | grep -nF 'Nothing to clean (' | cut -d: -f1)" -lt "$(final_lines | grep -nF 'You can free' | cut -d: -f1)" ]
  run ccs_terminal --dry-run --select safe
  [ "$status" -eq 0 ]
  screen_has '2 item(s) picked, up to 2.0 MiB'
  run ccs_terminal --dry-run --select all
  [ "$status" -eq 0 ]
  screen_has '3 item(s) picked, up to 3.0 MiB'
}

@test "the color summary says none when no preset picks anything" {
  setup_look
  fixture "$HOME/.claude/projects/demo/session.jsonl"
  run ccs_terminal --list
  [ "$status" -eq 0 ]
  screen_has 'You can free up to  1.0 MiB'
  screen_matches '^   SAFE +none *$'
  screen_matches '^   ALL +none *$'
  screen_matches '^   DANGER +1 item'
}

@test "the color summary counts Docker bytes once and handles items without a size" {
  setup_look
  export CCS_DOCKER_ENABLED=1
  run ccs_terminal --list
  [ "$status" -eq 0 ]
  # 10 MB for all containers, 40 MB of images, 4 MB of build cache and 5 MB of volumes.
  screen_has 'You can free up to  56.3 MiB'
  screen_matches 'Unused networks +-  '
  # 8 MB of the unused images match the configuration, so the total stays the same.
  CLEANCODESHIT_DOCKER_IMAGES='ccs-test/alpha,ccs-test/beta' run ccs_terminal --list
  [ "$status" -eq 0 ]
  screen_matches 'Images matching your configuration +7\.6 MiB'
  screen_has 'You can free up to  56.3 MiB'
  printf '#!/usr/bin/env bash\nexit 1\n' > "$CASE_ROOT/bin/df"
  run ccs_terminal --list
  [ "$status" -eq 0 ]
  screen_matches '^  Disk  .*free of'
  screen_lacks 'error'
}

@test "the color summary lists old project folders apart from the presets" {
  setup_look
  make_project demo
  run ccs_terminal --list --in "$HOME/work"
  [ "$status" -eq 0 ]
  screen_matches '^   ALL +none'
  screen_matches '^   PROJECTS +1 item +1\.0 MiB'
}

@test "the color summary makes no promise when a folder could not be measured in full" {
  setup_look
  rm -- "$CASE_ROOT/bin/du"
  fixture "$HOME/.cargo/registry/cache/open/package"
  fixture "$HOME/.cargo/registry/cache/private/package"
  chmod 000 "$HOME/.cargo/registry/cache/private"
  [ ! -r "$HOME/.cargo/registry/cache/private" ] || skip "fixture filesystem does not enforce Unix permissions"
  run ccs_terminal --list
  [ "$status" -eq 0 ]
  screen_has 'Found at least '
  screen_lacks 'You can free'
}

@test "the cleaning line never wraps, so it stays on one line" {
  setup_look
  mkdir -p "$HOME/.npm/_cacache"
  # The shim expands these arguments.
  # shellcheck disable=SC2016
  printf '#!/usr/bin/env bash\ncase " $* " in *" config get cache "*) echo "$HOME/.npm" ;; *" cache clean "*) sleep 1 ;; esac\n' > "$CASE_ROOT/bin/npm"
  chmod +x "$CASE_ROOT/bin/npm"
  fixture "$HOME/.npm/_npx/demo/fixture"
  run ccs_terminal --select npm,npx --yes
  tr '\r' '\n' <"$CONSOLE" | grep -a '1 of 2.*npm cache.*(' > "$CASE_ROOT/frames"
  [ -s "$CASE_ROOT/frames" ]
  if grep -avF $'\033[?7l' "$CASE_ROOT/frames"; then return 1; fi
  if grep -avF $'\033[?7h' "$CASE_ROOT/frames"; then return 1; fi
}

@test "the color screen finds nothing without a map or presets" {
  setup_look
  run ccs_terminal --list
  [ "$status" -eq 0 ]
  screen_has 'Nothing to clean was found.'
  screen_lacks 'You can free|SAFE'
  screen_matches '^  Disk '
}

@test "no table row wraps in a window of 80 columns, and none is cut in a narrow one" {
  setup_look
  export CCS_DOCKER_ENABLED=1
  sample_items
  fixture "$HOME/.cache/electron/fixture"
  export COLUMNS=80
  run ccs_terminal --list
  [ "$status" -eq 0 ]
  widest=$(final_lines | grep -E '^( *[0-9]+  |  ##|   (SAFE|ALL|DANGER) |  Disk )' | awk '{ if (length($0) > w) w = length($0) } END { print w }')
  printf 'widest line: %s\n' "$widest"
  [ "$widest" -gt 60 ]
  [ "$widest" -le 80 ]
  export COLUMNS=50
  run ccs_terminal --list
  [ "$status" -eq 0 ]
  screen_has 'Electron and electron-builder downloads'
  screen_matches 'npm cache +1\.0 MiB  safe'
}

@test "the scan shows a real percent and the amount found" {
  setup_look
  sample_items
  run ccs_terminal --list
  [ "$status" -eq 0 ]
  tr '\r' '\n' <"$CONSOLE" | sed $'s/\033\\[[0-9;?]*[A-Za-z]//g' > "$CASE_ROOT/frames"
  grep -E ' 0%  Scanning npm cache' "$CASE_ROOT/frames"
  grep -E ' [1-9][0-9]?% +1\.0 MiB found  Scanning npx downloaded tools' "$CASE_ROOT/frames"
  if grep -F '100%' "$CASE_ROOT/frames"; then return 1; fi
}

@test "the color result says flushed only when nothing is left to fix" {
  setup_look
  fixture "$HOME/.cargo/registry/cache/fixture"
  fixture "$HOME/.npm/_npx/demo/fixture"
  run ccs_terminal --select npx,cargo --yes
  [ "$status" -eq 0 ]
  screen_matches 'OK Flushed\.  2\.0 MiB  freed'
  tr '\r' '\n' <"$CONSOLE" | sed $'s/\033\\[[0-9;?]*[A-Za-z]//g' | grep -F '2 of 2  Measuring Cargo crate downloads'
  screen_lacks 'Looking only'
  # The npm shim fails, so its cache stays.
  fixture "$HOME/.npm/_cacache/fixture"
  export CCS_NPM_CLEAN_ERROR=sample
  run ccs_terminal --select npm --yes
  [ "$status" -eq 1 ]
  screen_has '! Not flushed yet.  0 B  freed'
  screen_lacks ' Flushed\.'
}

@test "plain output keeps its wording" {
  sample_items
  run ccs --list
  [ "$status" -eq 0 ]
  has '> Package managers'
  has 'Listed: '
  has 'Disk free: '
  lacks 'You can free'
  lacks 'SAFE'
  lacks 'Looking only'
  run ccs --select cargo --yes
  [ "$status" -eq 0 ]
  has 'Freed: '
  lacks 'Flushed'
}
