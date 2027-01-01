#!/usr/bin/env bats

load test_helper

# These cases press Ctrl+C in a pseudo terminal. A signal sent with kill reaches
# the cleaner even when the terminal would have sent Ctrl+C somewhere else.
setup_interrupt() {
  python3 -c 'import pty' 2>/dev/null || skip "Python 3 with pseudo terminals is not available"
  CONSOLE="$CASE_ROOT/console"
  PIDS="$CASE_ROOT/interrupt-pids"
  # The npm and uv shims block while they clean when CCS_INTERRUPT_PIDS is set.
  export CCS_STEP_PIDS="$PIDS" CCS_INTERRUPT_PIDS="$PIDS"
  mkdir -p -- "$CASE_ROOT/bin"
  export PATH="$CASE_ROOT/bin:$PATH"
  fixture "$HOME/.npm/_cacache/fixture"
  fixture "$XDG_CACHE_HOME/node-gyp/fixture"
}

teardown() {
  local dir
  for dir in "$HOME/.npm/_cacache/private" "${NODE_GYP:-$HOME/none}/private"; do
    [ ! -d "$dir" ] || chmod u+rwx "$dir"
  done
}

color_terminal() {
  unset NO_COLOR
  export TERM=xterm-256color COLORTERM=truecolor
}

# Runs the cleaner in a pseudo terminal with the given steps, then "--" and its options.
terminal_run() {
  local steps=()
  assert_fake_home || return 1
  while [ "$1" != -- ]; do steps[${#steps[@]}]="$1"; shift; done
  shift
  python3 "$TESTS_DIR/pty-run.py" "$CONSOLE" --pids "$PIDS" "${steps[@]}" \
    -- "${BASH_UNDER_TEST:-bash}" "$PRODUCT" "$@"
}

# Wraps a tool so calls whose arguments match PATTERN run for SECONDS first. The
# wrapper and its child record their process ids. HANDLER is a trap for Ctrl+C.
# With SLOW_AFTER set, calls are slow only once that path exists.
slow_step() {
  local tool="$1" pattern="$2" seconds="$3" handler="${4:-}" next
  next=$(command -v "$tool") || return 1
  {
    printf '#!/usr/bin/env bash\n'
    printf 'if [[ " $* " == %s && -e %q ]]; then\n' "$pattern" "${SLOW_AFTER:-/}"
    [ -z "$handler" ] || printf '  trap %q INT\n' "$handler"
    printf '  sleep %s &\n  printf "%%s %%s\\n" "$$" "$!" >"$CCS_STEP_PIDS"\n  wait "$!"\nfi\n' "$seconds"
    printf 'exec %q "$@"\n' "$next"
  } > "$CASE_ROOT/bin/$tool"
  chmod +x "$CASE_ROOT/bin/$tool"
}

# The run ended with the short message and nothing else after TEXT: no job message,
# no Bash error, no result table, and nothing it started is still running.
stopped_cleanly() {
  local after="$1" rest
  printf '%s\n' "$output"
  [ "$output" = 'exit 130' ] || { cat "$CONSOLE"; return 1; }
  rest=$(sed $'s/.*\r\\(.\\)/\\1/; s/\033\\[[0-9;?]*[A-Za-z]//g' "$CONSOLE" | tr -d '\r')
  rest="${rest##*"$after"}"
  printf '%s\n' "$rest"
  [ "$(grep -c 'Interrupted. Items already cleaned stay cleaned.' <<< "$rest")" -eq 1 ] || return 1
  if grep -E 'line [0-9]+:|Terminated|Killed|Done|ITEM_INDEX|expected|failed|Result|Freed' <<< "$rest"; then return 1; fi
}

shows_log() {
  local log
  log=$(printf '%s\n' "$XDG_STATE_HOME/cleancodeshit"/cleancodeshit-*)
  [ -f "$log" ] && grep -aF "Log: $log" "$CONSOLE"
}

# The last cursor change must show the cursor again, and line wrap must be back on.
terminal_restored() {
  local last
  last=$(grep -aoE $'\033\\[\\?25[hl]' "$CONSOLE" | tail -n 1)
  [ "$last" = $'\033[?25h' ] || return 1
  last=$(grep -aoE $'\033\\[\\?7[hl]' "$CONSOLE" | tail -n 1)
  [ "$last" = $'\033[?7h' ]
}

step_calls() { grep -c "$1" "$CCS_CLEANUP_LOG"; }

both_caches_kept() {
  [ -f "$HOME/.npm/_cacache/fixture" ] && [ -f "$XDG_CACHE_HOME/node-gyp/fixture" ]
}

@test "Ctrl+C in a color terminal stops the cleaning step and starts nothing more" {
  setup_interrupt
  color_terminal
  run terminal_run --file "$PIDS" --keys ^C -- --select npm,nodegyp --yes
  stopped_cleanly Cleaning
  shows_log
  terminal_restored
  both_caches_kept
}

@test "Ctrl+C in a plain terminal stops the cleaning step without a job message" {
  setup_interrupt
  run terminal_run --file "$PIDS" --keys ^C -- --select npm,nodegyp --yes
  stopped_cleanly Cleaning
  shows_log
  both_caches_kept
}

@test "TERM stops the cleaning step the same way in color and plain terminals" {
  setup_interrupt
  run terminal_run --file "$PIDS" --signal TERM -- --select npm,nodegyp --yes
  stopped_cleanly Cleaning
  shows_log
  both_caches_kept
  rm -f -- "$PIDS" "$XDG_STATE_HOME/cleancodeshit"/cleancodeshit-*
  color_terminal
  run terminal_run --file "$PIDS" --signal TERM -- --select npm,nodegyp --yes
  stopped_cleanly Cleaning
  shows_log
  terminal_restored
  both_caches_kept
}

@test "Ctrl+C at the start of a folder removal stops it with the folder in place" {
  setup_interrupt
  color_terminal
  slow_step rm "*' ./node-gyp '*" 5
  run terminal_run --file "$PIDS" --keys ^C -- --select nodegyp --yes
  stopped_cleanly Cleaning
  both_caches_kept
}

# Bash forgets a Ctrl+C that comes while it waits for a command substitution whose
# program has closed its output and is about to end. This date takes its time there,
# so a date that runs beside a cleaning step would lose the key.
@test "Ctrl+C is not lost while a cleaning step runs" {
  setup_interrupt
  {
    printf '#!/usr/bin/env bash\ntrap "" INT\n%q "$@"\n' "$(command -v date)"
    printf '[ ! -s "$CCS_STEP_PIDS" ] || { exec >&-; sleep 2; }\n'
  } > "$CASE_ROOT/bin/date"
  chmod +x "$CASE_ROOT/bin/date"
  run terminal_run --file "$PIDS" --keys ^C -- --select npm,nodegyp --yes
  stopped_cleanly Cleaning
  both_caches_kept
  rm -f -- "$PIDS"
  color_terminal
  run terminal_run --file "$PIDS" --keys ^C -- --select npm,nodegyp --yes
  stopped_cleanly Cleaning
  terminal_restored
  both_caches_kept
}

# The same between the confirmation and the first step, while the log is started.
@test "Ctrl+C after the confirmation starts no cleaning step" {
  local marker="$CASE_ROOT/log-started"
  setup_interrupt
  unset CCS_INTERRUPT_PIDS
  {
    printf '#!/usr/bin/env bash\n[ "$#" -eq 0 ] || exec %q "$@"\n' "$(command -v date)"
    printf 'trap "" INT\n%q\necho started > %q\nexec >&-\nsleep 2\n' "$(command -v date)" "$marker"
  } > "$CASE_ROOT/bin/date"
  chmod +x "$CASE_ROOT/bin/date"
  run terminal_run --file "$marker" --keys ^C -- --select npm,nodegyp --yes
  stopped_cleanly 'could be freed'
  both_caches_kept
  rm -f -- "$marker"
  color_terminal
  run terminal_run --text 'Proceed?' --keys y^M --file "$marker" --keys ^C -- --select npm,nodegyp
  stopped_cleanly 'Proceed?'
  both_caches_kept
  [ ! -s "$CCS_CLEANUP_LOG" ] || [ "$(step_calls 'cache clean')" -eq 0 ]
}

# With --yes nothing is asked before the first step, so a key that Bash forgets at any
# time before it must still stop the run. This uname closes its output and then takes
# its time, and the key comes meanwhile.
@test "Ctrl+C before the first step is not forgotten with --yes" {
  local marker="$CASE_ROOT/started" color
  setup_interrupt
  unset CCS_INTERRUPT_PIDS
  {
    printf '#!/usr/bin/env bash\n[ "$*" = -s ] && [ ! -e %q ] || exec %q "$@"\n' "$marker" "$(command -v uname)"
    printf 'trap "" INT\n%q "$@"\necho started > %q\nexec >&-\nsleep 2\n' "$(command -v uname)" "$marker"
  } > "$CASE_ROOT/bin/uname"
  chmod +x "$CASE_ROOT/bin/uname"
  for color in no yes; do
    [ "$color" = no ] || color_terminal
    run terminal_run --file "$marker" --keys ^C -- --select npm,nodegyp --yes
    stopped_cleanly 'could be freed'
    both_caches_kept
    if grep -aF Cleaning "$CONSOLE"; then return 1; fi
    rm -f -- "$marker"
  done
  [ ! -s "$CCS_CLEANUP_LOG" ] || [ "$(step_calls 'cache clean')" -eq 0 ]
}

# The same for the moments around a step. Only calls after the log exists count.
@test "a cleaning step starts no date of its own" {
  setup_interrupt
  color_terminal
  {
    printf '#!/usr/bin/env bash\n'
    printf 'for log in "$XDG_STATE_HOME"/cleancodeshit/cleancodeshit-*; do\n'
    printf '  [ ! -s "$log" ] || ! grep -q "=====" "$log" || echo late >> %q\ndone\n' "$CASE_ROOT/late"
    printf 'exec %q "$@"\n' "$(command -v date)"
  } > "$CASE_ROOT/bin/date"
  chmod +x "$CASE_ROOT/bin/date"
  unset CCS_INTERRUPT_PIDS
  run terminal_run -- --select npm,nodegyp --yes
  [ "$output" = 'exit 0' ]
  [ ! -e "$CASE_ROOT/late" ]
}

@test "Ctrl+C stops a cleaning step that ignores polite requests to stop" {
  setup_interrupt
  color_terminal
  slow_step npm "*' cache clean '*" 5
  # The wrapper and its child both ignore every signal that can be ignored.
  sed "2s/^/trap '' INT TERM HUP; /" "$CASE_ROOT/bin/npm" > "$CASE_ROOT/npm"
  cat "$CASE_ROOT/npm" > "$CASE_ROOT/bin/npm"
  run terminal_run --file "$PIDS" --keys ^C -- --select npm,nodegyp --yes
  stopped_cleanly Cleaning
  both_caches_kept
}

@test "Ctrl+C stops a step with a time limit and does not retry it" {
  setup_interrupt
  fixture "$XDG_CACHE_HOME/uv/fixture"
  export CCS_UV_LOCK="$CASE_ROOT/uv.lock" CLEANCODESHIT_UV_LOCK_TIMEOUT=30
  fixture "$CCS_UV_LOCK"
  run terminal_run --file "$PIDS" --keys ^C -- --select uv,nodegyp --yes
  stopped_cleanly Cleaning
  rm -f -- "$PIDS"
  color_terminal
  run terminal_run --file "$PIDS" --keys ^C -- --select uv,nodegyp --yes
  stopped_cleanly Cleaning
  terminal_restored
  [ "$(step_calls prune)" -eq 2 ]
  [ "$(step_calls force)" -eq 0 ]
  both_caches_kept
}

@test "a step stopped by its time limit prints no job message" {
  setup_interrupt
  fixture "$XDG_CACHE_HOME/uv/fixture"
  export CCS_UV_LOCK="$CASE_ROOT/uv.lock" CLEANCODESHIT_UV_LOCK_TIMEOUT=2
  fixture "$CCS_UV_LOCK"
  run terminal_run -- --select uv --yes
  [ "$output" = 'exit 0' ]
  grep -aF 'Retrying once with uv cache prune --force.' "$CONSOLE"
  [ "$(grep -acE 'Terminated|Killed|ITEM_INDEX' "$CONSOLE")" -eq 0 ]
}

@test "a cleaning step that reads the terminal gets no input and ends" {
  setup_interrupt
  unset CCS_INTERRUPT_PIDS
  slow_step npm "*' cache clean '*" 0
  sed '2s/^/[[ " $* " != *" cache clean "* ]] || cat; /' "$CASE_ROOT/bin/npm" > "$CASE_ROOT/npm"
  cat "$CASE_ROOT/npm" > "$CASE_ROOT/bin/npm"
  run terminal_run -- --select npm --yes
  printf '%s\n' "$output"
  [ "$output" = 'exit 0' ]
  [ "$(step_calls 'cache.clean')" -eq 1 ]
}

@test "Ctrl+C and TERM stop the cleaner at each prompt with nothing changed" {
  setup_interrupt
  color_terminal
  export CCS_DOCKER_ENABLED=1
  for stop in '--keys ^C' '--signal TERM'; do
    # shellcheck disable=SC2086
    run terminal_run --text 'quit' $stop --
    stopped_cleanly 'quit'
    # shellcheck disable=SC2086
    run terminal_run --text 'Proceed?' $stop -- --select npm
    stopped_cleanly '[y/N]'
    # shellcheck disable=SC2086
    run terminal_run --text 'to continue:' $stop -- --select dk_volumes
    stopped_cleanly 'to continue:'
  done
  [ ! -e "$XDG_STATE_HOME/cleancodeshit" ]
  both_caches_kept
}

@test "Ctrl+C stops a scan in a terminal, also when the running tool handles it itself" {
  setup_interrupt
  color_terminal
  export CCS_DOCKER_ENABLED=1
  slow_step docker "*' system df '*" 5
  run terminal_run --file "$PIDS" --keys ^C -- --list
  stopped_cleanly 'real-life usage.'
  terminal_restored
  # A tool that handles Ctrl+C and ends with its own status.
  rm -f -- "$PIDS" "$CASE_ROOT/bin/docker"
  slow_step docker "*' system df '*" 5 'exit 1'
  run terminal_run --file "$PIDS" --keys ^C -- --list
  stopped_cleanly 'real-life usage.'
}

@test "Ctrl+C while Docker does not answer still prints the message" {
  setup_interrupt
  color_terminal
  export CCS_DOCKER_ENABLED=1
  slow_step docker "*' version '*" 5
  run terminal_run --file "$PIDS" --keys ^C -- --list
  stopped_cleanly 'real-life usage.'
  terminal_restored
}

@test "Ctrl+C while the results are measured prints the message and the log" {
  setup_interrupt
  color_terminal
  unset CCS_INTERRUPT_PIDS
  export CCS_DOCKER_ENABLED=1
  # The log folder appears when cleaning starts, so the scan stays fast.
  SLOW_AFTER="$XDG_STATE_HOME/cleancodeshit"
  slow_step docker "*' version '*" 5
  run terminal_run --file "$PIDS" --keys ^C -- --select nodegyp --yes
  stopped_cleanly Cleaning
  shows_log
}

# Leaves both caches with a folder that only administrator rights can remove.
blocked_caches() {
  unset CCS_INTERRUPT_PIDS
  export CCS_SUDO_CASE=success CCS_FAKE_UNAME="$CCS_REAL_UNAME"
  NODE_GYP="$XDG_CACHE_HOME/node-gyp"
  # The removal uses the real rm, so these cases use the cache folder of the host.
  [ "$CCS_REAL_UNAME" != Darwin ] || NODE_GYP="$HOME/Library/Caches/node-gyp"
  fixture "$HOME/.npm/_cacache/private/package"
  fixture "$NODE_GYP/private/package"
  chmod 555 "$HOME/.npm/_cacache/private" "$NODE_GYP/private"
  [ ! -w "$HOME/.npm/_cacache/private" ] || skip "fixture filesystem does not enforce Unix permissions"
}

@test "Ctrl+C at the administrator steps removes nothing with administrator rights" {
  setup_interrupt
  color_terminal
  blocked_caches
  run terminal_run --text 'Proceed?' --keys y^M --text 'Remove them with admin rights?' --keys ^C -- --select npm,nodegyp
  stopped_cleanly '[y/N]'
  [ "$(step_calls ^sudo)" -eq 0 ]

  # While sudo asks for the password.
  slow_step sudo "' -v '" 5
  run terminal_run --text 'Proceed?' --keys y^M --text 'Remove them with admin rights?' --keys y^M \
    --file "$PIDS" --keys ^C -- --select npm,nodegyp
  stopped_cleanly '[y/N]'
  [ "$(step_calls ^sudo)" -eq 0 ]

  # While sudo runs the first removal.
  rm -f -- "$PIDS" "$CASE_ROOT/bin/sudo"
  slow_step sudo "' -n '*" 5
  run terminal_run --text 'Proceed?' --keys y^M --text 'Remove them with admin rights?' --keys y^M \
    --file "$PIDS" --keys ^C -- --select npm,nodegyp
  stopped_cleanly '[y/N]'
  terminal_restored
  [ "$(step_calls 'sudo.*-v')" -eq 1 ]
  [ -f "$HOME/.npm/_cacache/private/package" ]
  [ -f "$NODE_GYP/private/package" ]
}

@test "TERM during an administrator removal starts no further removal" {
  setup_interrupt
  color_terminal
  blocked_caches
  slow_step sudo "' -n '*" 2
  run terminal_run --text 'Proceed?' --keys y^M --text 'Remove them with admin rights?' --keys y^M \
    --file "$PIDS" --signal TERM -- --select npm,nodegyp
  stopped_cleanly '[y/N]'
  terminal_restored
  # This user cannot signal a process that runs as root, so the removal that was
  # already running ends by itself and the next one never starts.
  [ ! -e "$HOME/.npm/_cacache" ]
  [ -f "$NODE_GYP/private/package" ]
}

@test "an administrator removal ended by Ctrl+C alone starts no further removal" {
  setup_interrupt
  color_terminal
  blocked_caches
  # sudo can run the removal in its own terminal, so the cleaner gets no signal.
  # The wrapper ends the way sudo then does.
  for code in 130 143; do
    printf '#!/usr/bin/env bash\n[ "$1" = -v ] || { echo call >>"$CCS_STEP_PIDS.calls"; exit %s; }\n' "$code" \
      > "$CASE_ROOT/bin/sudo"
    chmod +x "$CASE_ROOT/bin/sudo"
    : > "$PIDS.calls"
    run terminal_run --text 'Proceed?' --keys y^M --text 'Remove them with admin rights?' --keys y^M \
      -- --select npm,nodegyp
    stopped_cleanly '[y/N]'
    terminal_restored
    [ "$(grep -c call "$PIDS.calls")" -eq 1 ]
  done
  [ -f "$HOME/.npm/_cacache/private/package" ]
  [ -f "$NODE_GYP/private/package" ]
}
