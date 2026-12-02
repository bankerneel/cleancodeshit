#!/usr/bin/env bats

load test_helper

# Build a clean PATH containing only the tools install.sh needs so host PATH entries
# (including any ccsh on the test runner) cannot leak into installer tests.
make_hermetic_path() {
  REAL_BASH=$(command -v "${BASH_UNDER_TEST:-bash}") || return 1
  HERMETIC_BIN="$CASE_ROOT/sysbin"
  mkdir -p -- "$HERMETIC_BIN"
  local cmd real_cmd escaped
  for cmd in id dirname cat tr mkdir mktemp rm rmdir install mv readlink ln; do
    real_cmd=$(command -v "$cmd") || return 1
    escaped=${real_cmd//\'/\'\\\'\'}
    printf '#!/bin/sh\nexec '\''%s'\'' "$@"\n' "$escaped" > "$HERMETIC_BIN/$cmd"
    chmod +x -- "$HERMETIC_BIN/$cmd"
  done
  if real_cmd=$(command -v sha256sum 2>/dev/null); then
    cmd=sha256sum
  elif real_cmd=$(command -v shasum 2>/dev/null); then
    cmd=shasum
  else
    return 1
  fi
  escaped=${real_cmd//\'/\'\\\'\'}
  printf '#!/bin/sh\nexec '\''%s'\'' "$@"\n' "$escaped" > "$HERMETIC_BIN/$cmd"
  chmod +x -- "$HERMETIC_BIN/$cmd"
}

# Fake release directory with the three files install.sh needs.
stage_release() {
  assert_fake_home || return 1
  make_hermetic_path || return 1
  RELEASE="$CASE_ROOT/release"
  BIN="$HOME/.local/bin"
  mkdir -p -- "$RELEASE"
  cp -- "$PRODUCT" "${PRODUCT%/*}/install.sh" "${PRODUCT%/*}/cleancodeshit.sha256" "$RELEASE/"
}

install_release() {
  local path="${1:-$HERMETIC_BIN}"
  run env PATH="$path" "$REAL_BASH" "$RELEASE/install.sh"
}

no_staged_leftovers() {
  local leftover
  for leftover in "$BIN"/.cleancodeshit.* "$BIN"/.ccsh.*; do
    [ ! -e "$leftover" ] && [ ! -L "$leftover" ]
  done
}

make_ln_stub() {
  local dir="$CASE_ROOT/stubs"
  mkdir -p -- "$dir"
  cat > "$dir/ln"
  chmod +x -- "$dir/ln"
  STUB_LN_DIR="$dir"
}

version_of_product() { sed -n 's/^VERSION="\(.*\)"$/\1/p' "$PRODUCT"; }

@test "running through a ccsh link works, help shows ccsh, and the version stays canonical" {
  assert_fake_home
  mkdir -p -- "$CASE_ROOT/bin"
  cp -- "$PRODUCT" "$CASE_ROOT/bin/cleancodeshit"
  ln -s cleancodeshit "$CASE_ROOT/bin/ccsh" || skip "symbolic links unavailable"
  run "${BASH_UNDER_TEST:-bash}" "$CASE_ROOT/bin/ccsh" --help
  [ "$status" -eq 0 ]
  has "ccsh --list"
  has "ccsh --select ITEMS"
  lacks "cleancodeshit --list"
  run "${BASH_UNDER_TEST:-bash}" "$CASE_ROOT/bin/ccsh" --version
  [ "$status" -eq 0 ]
  [ "$output" = "cleancodeshit $(version_of_product)" ]
  run "${BASH_UNDER_TEST:-bash}" "$CASE_ROOT/bin/cleancodeshit" --help
  has "cleancodeshit --list"
  lacks "ccsh --list"
  run "${BASH_UNDER_TEST:-bash}" "$CASE_ROOT/bin/ccsh" --bogus
  [ "$status" -eq 2 ]
  has "ccsh: unknown option"
}

@test "installer links ccsh to cleancodeshit, names both commands, and leaves no staged files" {
  stage_release
  install_release
  [ "$status" -eq 0 ]
  has "Installed $BIN/cleancodeshit"
  has "Installed $BIN/ccsh"
  has "cleancodeshit or ccsh"
  [ -L "$BIN/ccsh" ] || skip "symbolic links unavailable"
  [ "$(readlink "$BIN/ccsh")" = cleancodeshit ]
  no_staged_leftovers
  run "${BASH_UNDER_TEST:-bash}" "$BIN/ccsh" --version
  [ "$output" = "cleancodeshit $(version_of_product)" ]
}

@test "reinstalling keeps own relative and absolute ccsh links and updates the command" {
  stage_release
  install_release
  [ "$status" -eq 0 ]
  [ -L "$BIN/ccsh" ] || skip "symbolic links unavailable"
  install_release
  [ "$status" -eq 0 ]
  has "Kept $BIN/ccsh"
  has "cleancodeshit or ccsh"
  [ "$(readlink "$BIN/ccsh")" = cleancodeshit ]
  no_staged_leftovers

  rm -- "$BIN/ccsh"
  ln -s -- "$BIN/cleancodeshit" "$BIN/ccsh"
  install_release
  [ "$status" -eq 0 ]
  has "Kept $BIN/ccsh"
  has "cleancodeshit or ccsh"
  [ "$(readlink "$BIN/ccsh")" = "$BIN/cleancodeshit" ]
  cmp "$PRODUCT" "$BIN/cleancodeshit"
  no_staged_leftovers
}

@test "installer preserves foreign ccsh file, directory, valid link, and dangling link in destination" {
  stage_release
  mkdir -p -- "$BIN"
  printf 'foreign\n' > "$BIN/ccsh"
  install_release
  [ "$status" -eq 0 ]
  has "Skipped ccsh: $BIN/ccsh"
  has "alias ccsh=cleancodeshit"
  lacks "cleancodeshit or ccsh"
  [ ! -L "$BIN/ccsh" ]
  [ "$(cat "$BIN/ccsh")" = foreign ]
  cmp "$PRODUCT" "$BIN/cleancodeshit"
  no_staged_leftovers

  rm -- "$BIN/ccsh"
  mkdir -p -- "$BIN/ccsh"
  printf 'keep\n' > "$BIN/ccsh/keep"
  install_release
  [ "$status" -eq 0 ]
  has "Skipped ccsh: $BIN/ccsh"
  has "alias ccsh=cleancodeshit"
  lacks "cleancodeshit or ccsh"
  [ -d "$BIN/ccsh" ] && [ ! -L "$BIN/ccsh" ]
  [ "$(cat "$BIN/ccsh/keep")" = keep ]
  [ ! -e "$BIN/ccsh/ccsh" ] && [ ! -L "$BIN/ccsh/ccsh" ]
  [ ! -e "$BIN/ccsh/cleancodeshit" ] && [ ! -L "$BIN/ccsh/cleancodeshit" ]
  no_staged_leftovers

  rm -rf -- "$BIN/ccsh"
  ln -s "$CASE_ROOT/missing-target" "$BIN/ccsh" || skip "symbolic links unavailable"
  install_release
  [ "$status" -eq 0 ]
  has "Skipped ccsh: $BIN/ccsh"
  [ "$(readlink "$BIN/ccsh")" = "$CASE_ROOT/missing-target" ]
  no_staged_leftovers

  rm -- "$BIN/ccsh"
  fixture "$CASE_ROOT/other-tool"
  ln -s "$CASE_ROOT/other-tool" "$BIN/ccsh"
  install_release
  [ "$status" -eq 0 ]
  has "Skipped ccsh: $BIN/ccsh"
  [ "$(readlink "$BIN/ccsh")" = "$CASE_ROOT/other-tool" ]
  no_staged_leftovers
}

@test "installer preserves foreign ccsh on PATH including relative and empty entries from caller cwd" {
  stage_release
  mkdir -p -- "$CASE_ROOT/elsewhere"
  fixture "$CASE_ROOT/elsewhere/ccsh"
  install_release "$CASE_ROOT/elsewhere:$HERMETIC_BIN"
  [ "$status" -eq 0 ]
  has "Skipped ccsh: $CASE_ROOT/elsewhere/ccsh"
  [ ! -e "$BIN/ccsh" ] && [ ! -L "$BIN/ccsh" ]
  [ -f "$BIN/cleancodeshit" ]
  no_staged_leftovers

  rm -- "$CASE_ROOT/elsewhere/ccsh"
  mkdir -p -- "$CASE_ROOT/elsewhere/ccsh"
  install_release "$CASE_ROOT/elsewhere:$HERMETIC_BIN"
  [ "$status" -eq 0 ]
  has "Skipped ccsh: $CASE_ROOT/elsewhere/ccsh"
  [ ! -e "$BIN/ccsh" ] && [ ! -L "$BIN/ccsh" ]
  no_staged_leftovers

  rmdir -- "$CASE_ROOT/elsewhere/ccsh"
  ln -s "$CASE_ROOT/missing-target" "$CASE_ROOT/elsewhere/ccsh" || skip "symbolic links unavailable"
  install_release "$CASE_ROOT/elsewhere:$HERMETIC_BIN"
  [ "$status" -eq 0 ]
  has "Skipped ccsh: $CASE_ROOT/elsewhere/ccsh"
  [ ! -e "$BIN/ccsh" ] && [ ! -L "$BIN/ccsh" ]
  [ "$(readlink "$CASE_ROOT/elsewhere/ccsh")" = "$CASE_ROOT/missing-target" ]

  mkdir -p -- "$CASE_ROOT/relbase/relbin"
  fixture "$CASE_ROOT/relbase/relbin/ccsh"
  run "$REAL_BASH" -c 'cd -- "$1" && PATH="relbin:$2" "$3" "$4"' bash \
    "$CASE_ROOT/relbase" "$HERMETIC_BIN" "$REAL_BASH" "$RELEASE/install.sh"
  [ "$status" -eq 0 ]
  has "Skipped ccsh: $CASE_ROOT/relbase/relbin/ccsh"
  [ ! -e "$BIN/ccsh" ] && [ ! -L "$BIN/ccsh" ]

  mkdir -p -- "$CASE_ROOT/cwd_blocker"
  fixture "$CASE_ROOT/cwd_blocker/ccsh"
  for path_spec in ":$HERMETIC_BIN" "$HERMETIC_BIN::$HERMETIC_BIN" "$HERMETIC_BIN:"; do
    run "$REAL_BASH" -c 'cd -- "$1" && PATH="$2" "$3" "$4"' bash \
      "$CASE_ROOT/cwd_blocker" "$path_spec" "$REAL_BASH" "$RELEASE/install.sh"
    [ "$status" -eq 0 ]
    has "Skipped ccsh: $CASE_ROOT/cwd_blocker/ccsh"
    [ ! -e "$BIN/ccsh" ] && [ ! -L "$BIN/ccsh" ]
  done

  run "$REAL_BASH" -c 'cd -- "$1" && PATH=":$2" "$3" "$4"' bash \
    "$BIN" "$HERMETIC_BIN" "$REAL_BASH" "$RELEASE/install.sh"
  [ "$status" -eq 0 ]
  has "Installed $BIN/ccsh"
  [ "$(readlink "$BIN/ccsh")" = cleancodeshit ]
  no_staged_leftovers
}

@test "installer handles concurrent directory collision without nesting or replacing" {
  stage_release
  ln -s cleancodeshit "$CASE_ROOT/probe" || skip "symbolic links unavailable"
  rm -- "$CASE_ROOT/probe"
  make_ln_stub <<'EOF'
#!/bin/sh
if [ "${1:-}" = -P ]; then
  mkdir -p -- "$CCS_TEST_BIN/ccsh"
  printf 'keep\n' > "$CCS_TEST_BIN/ccsh/keep"
fi
exec "$CCS_TEST_REAL_LN" "$@"
EOF
  run env CCS_TEST_BIN="$BIN" CCS_TEST_REAL_LN="$HERMETIC_BIN/ln" PATH="$STUB_LN_DIR:$HERMETIC_BIN" \
    "$REAL_BASH" "$RELEASE/install.sh"
  [ "$status" -eq 0 ]
  has "Skipped ccsh: $BIN/ccsh"
  has "alias ccsh=cleancodeshit"
  lacks "cleancodeshit or ccsh"
  [ -d "$BIN/ccsh" ] && [ ! -L "$BIN/ccsh" ]
  [ "$(cat "$BIN/ccsh/keep")" = keep ]
  [ ! -e "$BIN/ccsh/ccsh" ] && [ ! -L "$BIN/ccsh/ccsh" ]
  [ ! -e "$BIN/ccsh/cleancodeshit" ] && [ ! -L "$BIN/ccsh/cleancodeshit" ]
  no_staged_leftovers
}

@test "installer recognizes concurrent own link creation" {
  stage_release
  ln -s cleancodeshit "$CASE_ROOT/probe" || skip "symbolic links unavailable"
  rm -- "$CASE_ROOT/probe"
  make_ln_stub <<'EOF'
#!/bin/sh
if [ "${1:-}" = -P ]; then
  "$CCS_TEST_REAL_LN" -s -- cleancodeshit "$CCS_TEST_BIN/ccsh"
fi
exec "$CCS_TEST_REAL_LN" "$@"
EOF
  run env CCS_TEST_BIN="$BIN" CCS_TEST_REAL_LN="$HERMETIC_BIN/ln" PATH="$STUB_LN_DIR:$HERMETIC_BIN" \
    "$REAL_BASH" "$RELEASE/install.sh"
  [ "$status" -eq 0 ]
  has "Kept $BIN/ccsh"
  has "cleancodeshit or ccsh"
  lacks "Skipped ccsh"
  [ -L "$BIN/ccsh" ]
  [ "$(readlink "$BIN/ccsh")" = cleancodeshit ]
  no_staged_leftovers
}

@test "installer distinguishes true creation failure from collision" {
  stage_release
  make_ln_stub <<'EOF'
#!/bin/sh
if [ "${1:-}" = -P ]; then
  exit 1
fi
exec "$CCS_TEST_REAL_LN" "$@"
EOF
  run env CCS_TEST_REAL_LN="$HERMETIC_BIN/ln" PATH="$STUB_LN_DIR:$HERMETIC_BIN" \
    "$REAL_BASH" "$RELEASE/install.sh"
  [ "$status" -eq 0 ]
  has "Installed $BIN/cleancodeshit"
  has "Could not create $BIN/ccsh"
  has "alias ccsh=cleancodeshit"
  lacks "already exists"
  lacks "Kept $BIN/ccsh"
  lacks "cleancodeshit or ccsh"
  [ ! -e "$BIN/ccsh" ] && [ ! -L "$BIN/ccsh" ]
  no_staged_leftovers
}
