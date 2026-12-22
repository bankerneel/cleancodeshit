#!/usr/bin/env bats

load test_helper

setup_progress() {
  CONSOLE="$CASE_ROOT/console"
  MARKS="$CASE_ROOT/marks"
  : > "$CONSOLE"
  : > "$MARKS"
  mkdir -p -- "$CASE_ROOT/bin"
  export CONSOLE MARKS PATH="$CASE_ROOT/bin:$PATH"
  # The ASCII frames are single bytes, so they can be counted in any locale.
  export TERM=xterm-256color COLORTERM=truecolor CLEANCODESHIT_ASCII=1
  unset NO_COLOR
}

# Wraps a tool or shim so calls whose arguments match PATTERN block for SECONDS.
# Each slow call records how much the cleaner had printed before and after it.
slow_tool() {
  local tool="$1" pattern="$2" seconds="$3" next
  next=$(command -v "$tool") || return 1
  {
    printf '#!/usr/bin/env bash\n'
    printf 'if [[ " $* " == %s ]]; then\n' "$pattern"
    printf '  before=$(wc -c <"$CONSOLE")\n  : >"$MARKS.started"\n  sleep %s\n' "$seconds"
    printf '  printf "%%s %%s\\n" "$before" "$(wc -c <"$CONSOLE")" >>"$MARKS"\nfi\n'
    printf 'exec %q "$@"\n' "$next"
  } > "$CASE_ROOT/bin/$tool"
  chmod +x "$CASE_ROOT/bin/$tool"
}

# Runs the cleaner as if stdout were a color terminal, with the output in a file.
ccs_terminal() {
  assert_fake_home || return 1
  # The Bash child expands these arguments and parameters.
  # shellcheck disable=SC2016
  exec "${BASH_UNDER_TEST:-bash}" -c '
    function [ {
      if [[ "${1:-}" = -t && "${2:-}" = 1 ]]; then return 0; fi
      builtin [ "$@"
    }
    product=$1; shift
    . "$product"
  ' "$PRODUCT" "$PRODUCT" "$@" >"$CONSOLE" 2>&1
}

# Counts the frames naming LABEL that were drawn during slow call NUMBER.
moved_during() {
  local number="$1" label="$2" minimum="$3" before after lines frames shapes
  read -r before after < <(sed -n "${number}p" "$MARKS") || return 1
  lines=$(tail -c "+$((before + 1))" "$CONSOLE" | head -c "$((after - before))" | tr '\r' '\n' |
    sed $'s/\033\\[[0-9;?]*[A-Za-z]//g' | grep -F -- "$label") || :
  frames=$(grep -c . <<< "$lines") || :
  shapes=$(sort -u <<< "$lines" | grep -c .) || :
  printf 'slow call %s: %s frame(s) named "%s", %s shape(s)\n' "$number" "$frames" "$label" "$shapes"
  [ "$frames" -ge "$minimum" ] && [ "$shapes" -ge 4 ]
}

# Prints what stays on screen: the text after the last carriage return of each line.
final_lines() { sed $'s/.*\r//; s/\033\\[[0-9;?]*[A-Za-z]//g' "$CONSOLE"; }

# A bare "! command" does not fail a Bats test, so these return the result.
nothing_left() { if final_lines | grep -E -- "$1"; then return 1; fi; }
no_job_message() { if grep -aiE 'killed|terminated' "$CONSOLE"; then return 1; fi; }

console_size() { wc -c <"$CONSOLE" | tr -d ' '; }

# The last cursor change on the console must be the one that shows it again.
cursor_visible() {
  local last
  last=$(grep -aoE $'\033\\[\\?25[hl]' "$CONSOLE" | tail -n 1)
  [ "$last" = $'\033[?25h' ]
}

wait_for() {
  local i
  for ((i=0; i<200; i++)); do
    if "$@" 2>/dev/null; then return 0; fi
    sleep 0.05
  done
  return 1
}
# Ended processes that nobody has collected yet, state Z, do not count.
group_members() { "$CCS_REAL_PS" -A -o pgid=,pid=,stat=,command= | awk -v group="$1" '$1 == group && $3 !~ /^Z/'; }
group_gone() { [ -z "$(group_members "$1")" ]; }

# Sends SIGNAL to the cleaner while a slow Docker call blocks its scan. SIGINT goes
# to the whole foreground process group, the way a terminal delivers Ctrl+C.
stop_during_scan() (
  signal="$1"
  assert_fake_home || return 1
  parent=
  trap '[ -z "$parent" ] || kill -KILL -- "-$parent" 2>/dev/null || :' EXIT
  set -m
  ccs_terminal --list &
  parent=$!
  wait_for test -e "$MARKS.started" || return 1
  sleep 1
  frames=$(tr '\r' '\n' <"$CONSOLE" | grep -c 'Scanning Docker') || :
  [ "$frames" -ge 4 ] || { printf 'only %s frame(s) before the signal\n' "$frames"; return 1; }
  if [ "$signal" = INT ]; then kill -INT -- "-$parent"; else kill "-$signal" "$parent"; fi
  rc=0
  wait "$parent" 2>/dev/null || rc=$?
  printf 'exit %s\n' "$rc"
  if [ "$signal" = INT ]; then wait_for group_gone "$parent" || { group_members "$parent"; return 1; }; else sleep 0.5; fi
  size=$(console_size)
  sleep 0.5
  [ "$(console_size)" = "$size" ] || { printf 'the animation is still running\n'; return 1; }
)

@test "the animation keeps moving and names the step while a scan step blocks for 5 seconds" {
  setup_progress
  export CCS_DOCKER_ENABLED=1
  slow_tool docker "*' system df '*" 5
  run ccs_terminal --list
  [ "$status" -eq 0 ]
  moved_during 1 'Scanning Docker' 12
  nothing_left 'Scanning'
  final_lines | grep -F 'Docker'
  cursor_visible
}

@test "the animation moves while npm reports its cache folder and while a cache is measured" {
  setup_progress
  fixture "$HOME/.npm/_cacache/fixture"
  slow_tool npm "*' config get cache '*" 2
  slow_tool du "*'/_cacache '*" 2
  run ccs_terminal --list
  [ "$status" -eq 0 ]
  moved_during 1 'Scanning tool settings' 5
  moved_during 2 'Scanning npm cache' 5
  nothing_left 'Scanning'
}

@test "the animation moves while an item is cleaned and while the results are measured" {
  setup_progress
  export CCS_DOCKER_ENABLED=1
  fixture "$HOME/.npm/_cacache/fixture"
  slow_tool npm "*' cache clean '*" 2
  slow_tool docker "*' system df '*" 2
  slow_tool du "*'/_cacache '*" 2
  run ccs_terminal --select npm --yes
  [ "$status" -eq 0 ]
  moved_during 1 'Scanning Docker' 5
  moved_during 2 'Scanning npm cache' 5
  moved_during 3 'npm cache' 5
  moved_during 4 'Measuring Docker' 5
  moved_during 5 'Measuring npm cache' 5
  nothing_left 'Scanning|Measuring'
  final_lines | grep -E 'OK npm cache +[0-9]+s'
  # Stopping the animation must not leave a job message from the shell.
  no_job_message
  cursor_visible
}

@test "the animation waits for the admin prompts and moves during the admin removal" {
  setup_progress
  export CCS_SUDO_CASE=success
  fixture "$HOME/.npm/_cacache/private/package"
  chmod 555 "$HOME/.npm/_cacache/private"
  [ ! -w "$HOME/.npm/_cacache/private" ] || skip "fixture filesystem does not enforce Unix permissions"
  export CCS_TEST_STDOUT_TTY=1
  slow_tool sudo "' '*" 2
  ccs_confirm $'y\ny' --select npm >"$CONSOLE" 2>&1
  # sudo -v can ask for a password, so nothing may draw over it.
  read -r before after < <(sed -n 1p "$MARKS")
  [ "$before" -eq "$after" ]
  moved_during 2 'Removing npm cache' 5
  [ ! -e "$HOME/.npm/_cacache" ]
  grep -aF 'Remove them with admin rights?' "$CONSOLE"
  nothing_left 'Checking|Measuring|Removing'
  cursor_visible
}

@test "Ctrl+C during a slow scan step stops the animation and shows the cursor again" {
  setup_progress
  export CCS_DOCKER_ENABLED=1
  slow_tool docker "*' system df '*" 30
  run stop_during_scan INT
  printf '%s\n' "$output"
  [ "$status" -eq 0 ]
  has 'exit 130'
  final_lines | grep -F 'Interrupted.'
  no_job_message
  nothing_left 'Scanning'
  cursor_visible
}

@test "the animation ends by itself when the cleaner is killed" {
  setup_progress
  export CCS_DOCKER_ENABLED=1
  slow_tool docker "*' system df '*" 30
  run stop_during_scan KILL
  printf '%s\n' "$output"
  [ "$status" -eq 0 ]
  has 'exit 137'
}

@test "plain and redirected output never contain the animation" {
  setup_progress
  export CCS_DOCKER_ENABLED=1
  slow_tool docker "*' system df '*" 1
  run ccs_terminal --list --no-color
  [ "$status" -eq 0 ]
  cp -- "$CONSOLE" "$CASE_ROOT/plain"
  run ccs --list
  [ "$status" -eq 0 ]
  [ "$output" = "$(cat "$CASE_ROOT/plain")" ]
  lacks 'Scanning'
  lacks $'\r'
  lacks $'\033'
}
