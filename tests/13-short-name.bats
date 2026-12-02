#!/usr/bin/env bats

load test_helper

# Fake release directory with the three files install.sh needs.
stage_release() {
  assert_fake_home || return 1
  RELEASE="$CASE_ROOT/release"
  BIN="$HOME/.local/bin"
  mkdir -p -- "$RELEASE"
  cp -- "$PRODUCT" "${PRODUCT%/*}/install.sh" "${PRODUCT%/*}/cleancodeshit.sha256" "$RELEASE/"
}

install_release() {
  run "${BASH_UNDER_TEST:-bash}" "$RELEASE/install.sh"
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

@test "installer links ccsh to cleancodeshit and names both commands" {
  stage_release
  install_release
  [ "$status" -eq 0 ]
  has "Installed $BIN/cleancodeshit"
  has "Installed $BIN/ccsh"
  has "cleancodeshit or ccsh"
  [ -L "$BIN/ccsh" ] || skip "symbolic links unavailable"
  [ "$(readlink "$BIN/ccsh")" = cleancodeshit ]
  run "${BASH_UNDER_TEST:-bash}" "$BIN/ccsh" --version
  [ "$output" = "cleancodeshit $(version_of_product)" ]
}

@test "reinstalling keeps the same ccsh link and updates the command" {
  stage_release
  install_release
  [ "$status" -eq 0 ]
  [ -L "$BIN/ccsh" ] || skip "symbolic links unavailable"
  install_release
  [ "$status" -eq 0 ]
  has "Kept $BIN/ccsh"
  [ "$(readlink "$BIN/ccsh")" = cleancodeshit ]
  cmp "$PRODUCT" "$BIN/cleancodeshit"
}

@test "installer skips a foreign ccsh file in the destination and prints an alias hint" {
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
}

@test "installer skips foreign and dangling ccsh links in the destination" {
  stage_release
  mkdir -p -- "$BIN"
  ln -s "$CASE_ROOT/missing-target" "$BIN/ccsh" || skip "symbolic links unavailable"
  install_release
  [ "$status" -eq 0 ]
  has "Skipped ccsh: $BIN/ccsh"
  [ "$(readlink "$BIN/ccsh")" = "$CASE_ROOT/missing-target" ]
  rm -- "$BIN/ccsh"
  fixture "$CASE_ROOT/other-tool"
  ln -s "$CASE_ROOT/other-tool" "$BIN/ccsh"
  install_release
  [ "$status" -eq 0 ]
  has "Skipped ccsh: $BIN/ccsh"
  [ "$(readlink "$BIN/ccsh")" = "$CASE_ROOT/other-tool" ]
}

@test "installer skips ccsh when another one is on PATH, including a dangling link" {
  stage_release
  mkdir -p -- "$CASE_ROOT/elsewhere"
  fixture "$CASE_ROOT/elsewhere/ccsh"
  PATH="$CASE_ROOT/elsewhere:$PATH" install_release
  [ "$status" -eq 0 ]
  has "Skipped ccsh: $CASE_ROOT/elsewhere/ccsh"
  [ ! -e "$BIN/ccsh" ] && [ ! -L "$BIN/ccsh" ]
  [ -f "$BIN/cleancodeshit" ]
  rm -- "$CASE_ROOT/elsewhere/ccsh"
  ln -s "$CASE_ROOT/missing-target" "$CASE_ROOT/elsewhere/ccsh" || skip "symbolic links unavailable"
  PATH="$CASE_ROOT/elsewhere:$PATH" install_release
  [ "$status" -eq 0 ]
  has "Skipped ccsh: $CASE_ROOT/elsewhere/ccsh"
  [ ! -e "$BIN/ccsh" ] && [ ! -L "$BIN/ccsh" ]
  [ "$(readlink "$CASE_ROOT/elsewhere/ccsh")" = "$CASE_ROOT/missing-target" ]
}
