#!/usr/bin/env bats

load test_helper

# Every request in this file goes through the real curl to a server on this computer
# that stands in for github.com and api.github.com. Nothing here reaches the internet.

NEW=9.0.0
GITHUB=https://github.com/bankerneel/cleancodeshit/releases

teardown() { [ -z "${SERVER_PID:-}" ] || kill "$SERVER_PID" 2>/dev/null || :; }

# Puts a file where the server finds it: place HOST PATH [SUFFIX] <content
place() {
  local name=${2//[^A-Za-z0-9.-]/_}
  mkdir -p -- "$SERVER/${1//[^a-z.]/_}"
  cat > "$SERVER/${1//[^a-z.]/_}/$name${3:-}"
}

asset() { place github.com "bankerneel/cleancodeshit/releases/download/v$NEW/$1" "${2:-}"; }
latest() { printf '%s' "$1" | place github.com bankerneel/cleancodeshit/releases/latest "${2:-.to}"; }
digest() { if command -v sha256sum >/dev/null; then sha256sum; else shasum -a 256; fi | cut -d' ' -f1; }
record() { place api.github.com "repos/bankerneel/cleancodeshit/attestations/sha256:$1" "${2:-}"; }
requests() { if [ -f "$SERVER/requests" ]; then grep -c "${1:-}" "$SERVER/requests" || :; else echo 0; fi; }

# The published file is $1, and every check on it passes.
publish() {
  local sum
  sum=$(digest <"$1")
  latest "$GITHUB/tag/v$NEW"
  asset cleancodeshit <"$1"
  printf '%s  cleancodeshit\n' "$sum" | asset cleancodeshit.sha256
  printf '{\n  "attestations": [\n    {\n      "repository_id": 1473641879,\n      "bundle": {}\n    }\n  ]\n}\n' | record "$sum"
}

setup_update() {
  local real_curl
  real_curl=$(PATH=${PATH//"$TESTS_DIR/shims:"/} command -v curl) && command -v openssl >/dev/null &&
    python3 -c 'import ssl, pty' 2>/dev/null || skip "curl, openssl and Python 3 are needed"
  unset CLEANCODESHIT_NO_UPDATE_CHECK
  SERVER="$CASE_ROOT/server"
  BIN="$HOME/.local/bin"
  COPY="$BIN/cleancodeshit"
  STATE="$XDG_STATE_HOME/cleancodeshit/update-check"
  CONSOLE="$CASE_ROOT/console"
  CURRENT=$(sed -n 's/^VERSION="\(.*\)"$/\1/p' "$PRODUCT")
  mkdir -p -- "$SERVER" "$BIN" "$CASE_ROOT/bin"
  printf '%s\n' '[req]' 'distinguished_name=dn' 'x509_extensions=ext' 'prompt=no' '[dn]' 'CN=Fake GitHub for tests' \
    '[ext]' 'subjectAltName=DNS:github.com,DNS:api.github.com,DNS:example.invalid' 'basicConstraints=critical,CA:TRUE' \
    'extendedKeyUsage=serverAuth' > "$SERVER/cert.conf"
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 2 -config "$SERVER/cert.conf" \
    -keyout "$SERVER/key.pem" -out "$SERVER/cert.pem" 2>/dev/null
  python3 "$TESTS_DIR/fake-releases.py" "$SERVER" </dev/null >/dev/null 2>&1 3>&- &
  SERVER_PID=$!
  for _ in $(seq 200); do [ ! -s "$SERVER/port" ] || break; sleep 0.1; done
  [ -s "$SERVER/port" ] || { echo 'The fake server did not start.'; return 1; }
  # The cleaner's own curl options stay in front, and every host ends up at the server.
  {
    printf '#!/usr/bin/env bash\nunset http_proxy https_proxy all_proxy HTTPS_PROXY ALL_PROXY\n'
    printf 'exec %q "$@" --cacert %q --connect-to ":80:127.0.0.1:%s" --connect-to "::127.0.0.1:%s"\n' \
      "$real_curl" "$SERVER/cert.pem" "$(cat "$SERVER/plain")" "$(cat "$SERVER/port")"
  } > "$CASE_ROOT/bin/curl"
  chmod +x "$CASE_ROOT/bin/curl"
  export PATH="$CASE_ROOT/bin:$PATH"
  cp -- "$PRODUCT" "$COPY"
  chmod 755 "$COPY"
  ln -s cleancodeshit "$BIN/ccsh"
  sed "s/^VERSION=.*/VERSION=\"$NEW\"/" "$PRODUCT" > "$CASE_ROOT/new"
  publish "$CASE_ROOT/new"
}

update() {
  assert_fake_home || return 1
  "${BASH_UNDER_TEST:-bash}" "$COPY" update "$@"
}

# The copy is the one from before and no download is left.
untouched() {
  cmp "$PRODUCT" "$COPY"
  [ "$(ls -A "$BIN")" = $'ccsh\ncleancodeshit' ]
}

refuses() {
  run update
  [ "$status" -eq 1 ]
  has "$1"
  has 'Nothing changed'
  untouched
}

# Runs the cleaner in a pseudo terminal: at_terminal STEP... -- OPTION...
at_terminal() {
  local steps=()
  assert_fake_home || return 1
  while [ "$1" != -- ]; do steps[${#steps[@]}]="$1"; shift; done
  shift
  python3 "$TESTS_DIR/pty-run.py" "$CONSOLE" --pids "$CASE_ROOT/no-pids" "${steps[@]}" \
    -- "${BASH_UNDER_TEST:-bash}" "$COPY" "$@"
}

# A normal run that looks and quits. With a pattern it first waits until the note of the
# check matches: this terminal ends with the cleaner, and a check that still runs with it.
look() {
  local steps=(--text 'Choose items')
  [ -z "${1:-}" ] || steps+=(--match "$STATE=$1")
  fixture "$HOME/.bun/install/cache/package"
  run at_terminal "${steps[@]}" --keys 'q^M' --
  [ "$output" = 'exit 0' ]
}

console_lacks() { if grep -F -- "$1" "$CONSOLE"; then return 1; fi; }

note_state() {
  mkdir -p -- "${STATE%/*}"
  printf '%s\n' "$1" > "$STATE"
}

@test "update replaces a copy from install.sh, keeps ccsh, and leaves nothing else" {
  setup_update
  run update
  [ "$status" -eq 0 ]
  has "Updated $COPY to version $NEW."
  cmp "$CASE_ROOT/new" "$COPY"
  [ -x "$COPY" ]
  [ "$(ls -A "$BIN")" = $'ccsh\ncleancodeshit' ]
  [ "$("${BASH_UNDER_TEST:-bash}" "$BIN/ccsh" --version)" = "cleancodeshit $NEW" ]
  # Each request carries the fixed name and nothing about this computer.
  [ "$(requests)" = "$(requests ' cleancodeshit$')" ]
  [ "$(requests "$CURRENT")" = 0 ]
  run update
  [ "$status" -eq 0 ]
  has "Version $NEW is the latest."
}

@test "update works through the ccsh link and a link elsewhere" {
  setup_update
  ln -s "$BIN/ccsh" "$CASE_ROOT/bin/flush"
  run "${BASH_UNDER_TEST:-bash}" "$CASE_ROOT/bin/flush" update
  [ "$status" -eq 0 ]
  cmp "$CASE_ROOT/new" "$COPY"
  [ -L "$CASE_ROOT/bin/flush" ] && [ -L "$BIN/ccsh" ]
}

@test "update --check only looks" {
  setup_update
  run update --check
  [ "$status" -eq 0 ]
  has "Version $NEW is out, and this is $CURRENT."
  has 'To install it, run: cleancodeshit update'
  untouched
  [ "$(requests)" = 1 ]
  run update --list
  [ "$status" -eq 2 ]
  has "unknown option '--list' for update"
  untouched
}

@test "update never installs the same or an older version" {
  setup_update
  latest "$GITHUB/tag/v$CURRENT"
  run update
  [ "$status" -eq 0 ]
  has "Version $CURRENT is the latest."
  for old in 1.4.9 0.99.99 1.0.0; do
    latest "$GITHUB/tag/v$old"
    run update
    [ "$status" -eq 0 ]
    has "The latest release is $old, which is older."
  done
  untouched
  [ "$(requests download)" = 0 ]
}

@test "update compares numbers and not text" {
  setup_update
  local next
  next="${CURRENT%.*}.$((${CURRENT##*.} + 10))"
  latest "$GITHUB/tag/v$next"
  run update --check
  has "Version $next is out"
}

@test "only a full release of this repository counts as the latest" {
  setup_update
  local target count=1
  run update --check
  has "Version $NEW is out"
  for target in "$GITHUB/tag/desktop-v9.0.0" "$GITHUB/tag/v9.0.0-alpha.1" "$GITHUB/tag/v9.0" "$GITHUB/tag/v9.0.0.1" \
    "$GITHUB/tag/v09.0.0" "$GITHUB/tag/v9.0.0/../../x" https://example.invalid/releases/tag/v9.0.0 \
    "$GITHUB" https://github.com/login; do
    latest "$target"
    refuses 'Could not read the latest version'
    count=$((count + 1))
    [ "$(requests /releases/latest)" = "$count" ]
  done
  rm -- "$SERVER/github.com/bankerneel_cleancodeshit_releases_latest.to"
  refuses 'Could not read the latest version'
  latest 500 .status
  refuses 'Could not read the latest version'
}

@test "update refuses a file that does not match its checksum, or a damaged checksum" {
  setup_update
  printf '# one more line\n' | cat "$CASE_ROOT/new" - | asset cleancodeshit
  refuses 'does not match its checksum'
  publish "$CASE_ROOT/new"
  printf 'not a checksum\n' | asset cleancodeshit.sha256
  refuses 'checksum is damaged'
  printf '%s  install.sh\n' "$(digest <"$CASE_ROOT/new")" | asset cleancodeshit.sha256
  refuses 'checksum is damaged'
}

@test "update refuses a file that GitHub has no build record of" {
  setup_update
  local sum
  sum=$(digest <"$CASE_ROOT/new")
  rm -- "$SERVER/api.github.com/"*
  refuses 'no build record'
  printf '{"attestations":[]}' | record "$sum"
  refuses 'no build record'
  printf '{"attestations":[{"repository_id":14736418790,"bundle":{}}]}' | record "$sum"
  refuses 'no build record'
  printf '403' | record "$sum" .status
  refuses 'takes no more questions'
  printf '500' | record "$sum" .status
  refuses 'Could not ask GitHub for the build record'
}

@test "update refuses an old file under a new release" {
  setup_update
  publish "$PRODUCT"
  refuses "The download is not version $NEW"
}

@test "update refuses a cut download and a redirect away from HTTPS" {
  setup_update
  asset cleancodeshit .cut <"$CASE_ROOT/new"
  refuses 'The download failed'
  rm -- "$SERVER/github.com/bankerneel_cleancodeshit_releases_download_v${NEW}_cleancodeshit.cut"
  place example.invalid cleancodeshit <"$CASE_ROOT/new"
  printf 'https://example.invalid/cleancodeshit' | asset cleancodeshit .to
  run update
  [ "$status" -eq 0 ]
  [ "$(requests https://example.invalid)" = 1 ]
  cp -- "$PRODUCT" "$COPY"
  printf 'http://example.invalid/cleancodeshit' | asset cleancodeshit .to
  refuses 'The download failed'
  [ "$(requests http://example.invalid)" = 0 ]
}

@test "update ignores .curlrc and refuses a folder it may not change" {
  setup_update
  printf 'header = "User-Agent: leaky"\n' > "$HOME/.curlrc"
  run update --check
  has "Version $NEW is out"
  [ "$(requests leaky)" = 0 ]
  chmod 555 "$BIN"
  run update
  chmod 755 "$BIN"
  [ "$status" -eq 1 ]
  has 'its folder cannot be changed. Nothing changed.'
  untouched
}

@test "update leaves other copies alone and says what to do" {
  setup_update
  mkdir -p -- "$CASE_ROOT/checkout"
  cp -- "$PRODUCT" "$CASE_ROOT/checkout/cleancodeshit"
  run "${BASH_UNDER_TEST:-bash}" "$CASE_ROOT/checkout/cleancodeshit" update
  [ "$status" -eq 1 ]
  has 'only updates copies from Homebrew or install.sh'
  has "$GITHUB/tag/v$NEW"
  cmp "$PRODUCT" "$CASE_ROOT/checkout/cleancodeshit"

  # A link in place of the file leads to the checkout, and that is not ours to change.
  rm -- "$COPY"
  ln -s "$CASE_ROOT/checkout/cleancodeshit" "$COPY"
  run update
  [ "$status" -eq 1 ]
  has 'only updates copies from Homebrew or install.sh'
  [ -L "$COPY" ]
  cmp "$PRODUCT" "$CASE_ROOT/checkout/cleancodeshit"

  # The same when the folder is a link.
  rm -rf -- "$BIN"
  mkdir -p -- "$CASE_ROOT/elsewhere"
  cp -- "$PRODUCT" "$CASE_ROOT/elsewhere/cleancodeshit"
  ln -s "$CASE_ROOT/elsewhere" "$BIN"
  run update
  [ "$status" -eq 1 ]
  cmp "$PRODUCT" "$CASE_ROOT/elsewhere/cleancodeshit"
  [ "$(ls -A "$CASE_ROOT/elsewhere")" = cleancodeshit ]
  [ "$(requests download)" = 0 ]
}

@test "update leaves a copy of an Arch package to pacman" {
  setup_update
  printf '#!/usr/bin/env bash\n[ "$*" = "-Qqo -- %s" ] && echo cleancodeshit\n' "$CASE_ROOT/usr/cleancodeshit" > "$CASE_ROOT/bin/pacman"
  chmod +x "$CASE_ROOT/bin/pacman"
  mkdir -p -- "$CASE_ROOT/usr"
  cp -- "$PRODUCT" "$CASE_ROOT/usr/cleancodeshit"
  run "${BASH_UNDER_TEST:-bash}" "$CASE_ROOT/usr/cleancodeshit" update
  [ "$status" -eq 1 ]
  has 'belongs to an Arch package'
  has "$GITHUB/download/v$NEW/PKGBUILD"
  cmp "$PRODUCT" "$CASE_ROOT/usr/cleancodeshit"
}

# A Homebrew prefix whose brew notes its calls and runs $1 for an upgrade.
make_prefix() {
  PREFIX="$CASE_ROOT/prefix"
  local keg="$PREFIX/Cellar/cleancodeshit/$CURRENT/bin"
  rm -rf -- "$PREFIX"
  mkdir -p -- "$PREFIX/bin" "$keg" "$PREFIX/Cellar/cleancodeshit/$NEW/bin"
  cp -- "$PRODUCT" "$keg/cleancodeshit"
  cp -- "$CASE_ROOT/new" "$PREFIX/Cellar/cleancodeshit/$NEW/bin/cleancodeshit"
  chmod 755 "$PREFIX/Cellar/cleancodeshit/"*/bin/cleancodeshit
  ln -s "../Cellar/cleancodeshit/$CURRENT/bin/cleancodeshit" "$PREFIX/bin/cleancodeshit"
  printf '#!/usr/bin/env bash\nprintf "%%s\\n" "$*" >> %q\n[ "$1" != upgrade ] || { %s; }\n' "$CASE_ROOT/brew-calls" "$1" > "$PREFIX/bin/brew"
  chmod +x "$PREFIX/bin/brew"
}

@test "update lets the brew of the same prefix update a Homebrew copy" {
  setup_update
  make_prefix "ln -sf ../Cellar/cleancodeshit/$NEW/bin/cleancodeshit \"\${0%/*}/cleancodeshit\""
  run "$PREFIX/bin/cleancodeshit" update
  [ "$status" -eq 0 ]
  has "Homebrew updated cleancodeshit to version $NEW."
  [ "$(cat "$CASE_ROOT/brew-calls")" = $'update\nupgrade bankerneel/tap/cleancodeshit' ]
  [ "$(requests download)" = 0 ]
  cmp "$PRODUCT" "$PREFIX/Cellar/cleancodeshit/$CURRENT/bin/cleancodeshit"
}

@test "update says when Homebrew fails, has nothing newer, or is missing" {
  setup_update
  make_prefix 'exit 0'
  run "$PREFIX/bin/cleancodeshit" update
  [ "$status" -eq 1 ]
  has 'did not install a newer version'
  make_prefix 'exit 1'
  run "$PREFIX/bin/cleancodeshit" update
  [ "$status" -eq 1 ]
  has 'Homebrew could not finish'
  rm -- "$PREFIX/bin/brew"
  run "$PREFIX/bin/cleancodeshit" update
  [ "$status" -eq 1 ]
  has 'Run: brew upgrade cleancodeshit'
}

@test "Ctrl+C during the download changes nothing and leaves nothing" {
  setup_update
  : | asset cleancodeshit .hang
  local keys
  for keys in '^C' '^C^C' '^C^C^C'; do
    run at_terminal --text 'Downloading version' --keys "$keys" -- update
    [ "$output" = 'exit 130' ]
    untouched
  done
}

@test "the first run only says that later runs ask, and the next one asks" {
  setup_update
  look
  grep -F 'From the next run on, this asks GitHub once a day' "$CONSOLE"
  [ "$(cat "$STATE")" = "0 $CURRENT" ]
  [ "$(requests)" = 0 ]
  look "^[1-9][0-9]+ $NEW"
  [ "$(requests)" = 1 ]
  [ "$(requests '^HEAD https://github.com/bankerneel/cleancodeshit/releases/latest cleancodeshit$')" = 1 ]
  look
  grep -F "Version $NEW is out, this is $CURRENT. To install it, run: cleancodeshit update" "$CONSOLE"
  console_lacks 'From the next run on'
  # Once a day is enough.
  [ "$(requests)" = 1 ]
  untouched
}

@test "a day later it asks again, also when the clock was wrong" {
  setup_update
  local now
  now=$(date +%s)
  note_state "$((now - 86000)) $CURRENT"
  look
  sleep 1
  [ "$(requests)" = 0 ]
  note_state "$((now - 86500)) $CURRENT"
  look " $NEW"
  note_state "$((now + 500000)) $CURRENT"
  look " $NEW"
  [ "$(requests)" = 2 ]
}

@test "a check that fails is silent, keeps the last answer, and counts for the day" {
  setup_update
  latest 500 .status
  rm -- "$SERVER/github.com/bankerneel_cleancodeshit_releases_latest.to"
  note_state "1 $NEW"
  look "^[1-9][0-9]{8,} $NEW"
  grep -F "Version $NEW is out" "$CONSOLE"
  console_lacks curl:
  console_lacks 'from GitHub'
  look
  sleep 1
  [ "$(requests)" -le 1 ]
}

@test "a server that never answers does not hold the cleaner back" {
  setup_update
  latest '' .hang
  note_state "1 $CURRENT"
  local before=$SECONDS
  look "^[1-9][0-9]{8,} $CURRENT"
  # The check itself gives up only after 20 seconds.
  [ $((SECONDS - before)) -lt 15 ]
}

@test "list, dry run, yes and pipes ask nothing and write nothing" {
  setup_update
  fixture "$HOME/.bun/install/cache/package"
  local before
  before=$(snapshot)
  for options in --list --dry-run '--dry-run --select safe'; do
    # The options are separate words.
    # shellcheck disable=SC2086
    run at_terminal --keys 's^M' -- $options
    [ "$output" = 'exit 0' ]
    console_lacks 'asks GitHub'
  done
  run ccs --list
  [ "$status" -eq 0 ]
  [ "$(snapshot)" = "$before" ]
  # What is known is still shown on a terminal, and only there.
  note_state "1 $NEW"
  run at_terminal --keys '' -- --list
  grep -F "Version $NEW is out" "$CONSOLE"
  run ccs --list
  lacks "Version $NEW is out"
  run at_terminal --keys '' -- --select bun --yes
  [ "$output" = 'exit 0' ]
  console_lacks "Version $NEW is out"
  sleep 1
  [ "$(cat "$STATE")" = "1 $NEW" ]
  [ "$(requests)" = 0 ]
}

@test "the notice keeps the exit code of a cleaning run" {
  setup_update
  note_state "$(date +%s) $NEW"
  fixture "$HOME/.bun/install/cache/package"
  run at_terminal --text 'Proceed?' --keys 'y^M' -- --select bun
  [ "$output" = 'exit 0' ]
  grep -F "Version $NEW is out" "$CONSOLE"
  [ ! -e "$HOME/.bun/install/cache" ]
}

@test "each off switch stops the check and the notice" {
  setup_update
  local config="$XDG_CONFIG_HOME/cleancodeshit/config" line
  note_state "1 $NEW"
  CLEANCODESHIT_NO_UPDATE_CHECK=1 look
  console_lacks "Version $NEW is out"
  for line in update_check=off '  update_check=off  ' update_check=no update_check= 'update_check = off' update-check=off; do
    printf '%s\n' "$line" > "$config"
    look
    console_lacks "Version $NEW is out"
  done
  # A configuration that cannot be read may hold the switch, so it counts as off.
  printf 'update_check=off\n' > "$config"
  local closed
  for closed in "$config" "${config%/*}" "$XDG_CONFIG_HOME"; do
    chmod 000 "$closed"
    look
    chmod 700 "$closed"
    console_lacks "Version $NEW is out"
  done
  rm -- "$config"
  for closed in missing "$CASE_ROOT"; do
    ln -s "$closed" "$config"
    look
    rm -- "$config"
    console_lacks "Version $NEW is out"
  done
  if [ "$CCS_REAL_UNAME" = Linux ] && ! cat /proc/1/maps >/dev/null 2>&1 && [ -r /proc/1/maps ]; then
    # This one looks readable, and the system still refuses it.
    ln -s /proc/1/maps "$config"
    look
    rm -- "$config"
    console_lacks "Version $NEW is out"
  fi
  sleep 1
  [ "$(cat "$STATE")" = "1 $NEW" ]
  [ "$(requests)" = 0 ]
  printf 'update_check=on\n' > "$config"
  look
  grep -F "Version $NEW is out" "$CONSOLE"
  # The command is a clear wish, so it works with the check off.
  printf 'update_check=off\n' > "$config"
  run update --check
  has "Version $NEW is out"
}

@test "the off switch and Docker image patterns share the configuration file" {
  printf 'update_check=off\ndocker_images=ccs-test/alpha\n' > "$XDG_CONFIG_HOME/cleancodeshit/config"
  export CCS_DOCKER_ENABLED=1
  run ccs --list
  [ "$status" -eq 0 ]
  has 'Images matching your configuration'
  lacks 'invalid configuration line'
}

@test "damaged, linked and blocked notes never stop a run or leave their place" {
  setup_update
  local line
  for line in '' junk "1 $NEW extra" '1 9.0' "01 $NEW" '1 $(touch x)' "99999999999999999999 $NEW"; do
    note_state "$line"
    look
    [ "$(cat "$STATE")" = "0 $CURRENT" ]
  done
  rm -- "$STATE"
  printf 'keep\n' > "$CASE_ROOT/other"
  ln -s "$CASE_ROOT/other" "$STATE"
  look
  [ "$(cat "$CASE_ROOT/other")" = keep ]
  rm -- "$STATE"
  mkdir -- "$STATE"
  look
  [ -z "$(ls -A "$STATE")" ]
  [ "$(ls -A "${STATE%/*}")" = update-check ]
  [ "$(requests)" = 0 ]
}
