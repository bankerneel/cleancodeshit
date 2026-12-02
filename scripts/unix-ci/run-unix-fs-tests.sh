#!/usr/bin/env bash
set -euo pipefail

if [[ ${GITHUB_ACTIONS:-} != true || ${RUNNER_ENVIRONMENT:-} != github-hosted || $(id -u) -eq 0 ]]; then
    echo 'These fixtures require a disposable GitHub-hosted runner and a standard user.' >&2
    exit 1
fi

space=$(mktemp -d "${RUNNER_TEMP:?}/ccs-unix.XXXXXXXX")
space=$(cd -- "$space" && pwd -P)
export CCS_UNIX_FIXTURE_HOME="$space/home"
mkdir -m 700 -- "$CCS_UNIX_FIXTURE_HOME"
mkdir -- "$CCS_UNIX_FIXTURE_HOME/mounted"
printf data > "$space/data"
printf data > "$CCS_UNIX_FIXTURE_HOME/immutable"

stage=''
disposable_user=''
mounted_darwin=0
os_name=$(uname -s)

cleanup() {
    if [[ -n $disposable_user ]]; then
        if [[ $os_name == Linux ]]; then
            sudo -n userdel -r "$disposable_user" >/dev/null 2>&1 || true
        elif [[ $os_name == Darwin ]]; then
            sudo -n dscl . -delete "/Users/$disposable_user" >/dev/null 2>&1 || true
            sudo -n rm -rf "/Users/$disposable_user" >/dev/null 2>&1 || true
        fi
    fi
    if [[ $mounted_darwin -eq 1 ]]; then
        hdiutil detach "$CCS_UNIX_FIXTURE_HOME/mounted" >/dev/null 2>&1 || true
    fi
    if [[ -n $stage && -d $stage ]]; then
        sudo -n rm -rf "$stage" >/dev/null 2>&1 || true
    fi
}
trap cleanup EXIT

# Root only creates fixtures. Linux bind mounts and root-owned or immutable
# files that the test user cannot remove are disposed with the hosted VM.
sudo -n install -d -m 0755 "$CCS_UNIX_FIXTURE_HOME/root-owned"
sudo -n install -m 0644 "$space/data" "$CCS_UNIX_FIXTURE_HOME/root-owned/file"

case $os_name in
    Linux)
        mkdir -- "$space/bind-source"
        cp -- "$space/data" "$space/bind-source/keep"
        sudo -n mount --bind "$space/bind-source" "$CCS_UNIX_FIXTURE_HOME/mounted"
        if sudo -n chattr +i "$CCS_UNIX_FIXTURE_HOME/immutable"; then
            export CCS_UNIX_IMMUTABLE=1
        else
            echo 'The Linux immutable-file fixture was skipped because chattr +i failed.'
        fi
        ;;
    Darwin)
        hdiutil create -size 16m -fs HFS+ -volname CCSFixture "$space/fixture.dmg"
        hdiutil attach -nobrowse -mountpoint "$CCS_UNIX_FIXTURE_HOME/mounted" "$space/fixture.dmg"
        mounted_darwin=1
        chflags uchg "$CCS_UNIX_FIXTURE_HOME/immutable"
        export CCS_UNIX_IMMUTABLE=1
        ;;
    *)
        echo 'Unsupported Unix fixture platform.' >&2
        exit 1
        ;;
esac

locate_artifact() {
    local target_name=$1 target_kind=$2 is_test=$3 json_file=$4
    python3 - "$target_name" "$target_kind" "$is_test" "$json_file" <<'PY'
import json
import os
import sys

name, kind, is_test_str, json_path = sys.argv[1:5]
want_test = is_test_str == "1"
found = []
with open(json_path, "r", encoding="utf-8") as handle:
    for raw in handle:
        raw = raw.strip()
        if not raw:
            continue
        try:
            msg = json.loads(raw)
        except json.JSONDecodeError:
            continue
        if msg.get("reason") != "compiler-artifact":
            continue
        target = msg.get("target") or {}
        if target.get("name") != name or kind not in (target.get("kind") or []):
            continue
        if bool((msg.get("profile") or {}).get("test")) != want_test:
            continue
        exe = msg.get("executable")
        if exe and exe not in found:
            found.append(exe)
if len(found) != 1 or not os.path.isfile(found[0]):
    raise SystemExit(f"Expected 1 artifact for {name}/{kind} test={want_test}, got {found}")
print(found[0])
PY
}

test_json="$space/ccs-core-lib-test.json"
cargo +"${TOOLCHAIN:?}" test -p ccs-core --lib --no-run --locked --message-format=json-render-diagnostics > "$test_json"
test_exe=$(locate_artifact ccs_core lib 1 "$test_json")

cli_json="$space/cleancodeshit-bin.json"
cargo +"${TOOLCHAIN:?}" build -p cleancodeshit --bin cleancodeshit --locked --message-format=json-render-diagnostics > "$cli_json"
cli_exe=$(locate_artifact cleancodeshit bin 0 "$cli_json")

run_fixture() {
    local test_name=$1 output
    if ! output=$("$test_exe" --ignored --exact "$test_name" 2>&1); then
        printf '%s\n' "$output"
        return 1
    fi
    printf '%s\n' "$output"
    grep -Fx "test $test_name ... ok" <<< "$output"
}

run_fixture unix_fs::tests::hosted_mount_and_root_owned_fixtures
test "$(cat "$CCS_UNIX_FIXTURE_HOME/root-owned/file")" = data
if [[ $os_name == Darwin ]]; then
    run_fixture unix_fs::tests::hosted_hfs_protects_git_identity
fi
if [[ ${CCS_UNIX_IMMUTABLE:-} == 1 ]]; then
    run_fixture unix_fs::tests::hosted_immutable_file_is_refused
    test "$(cat "$CCS_UNIX_FIXTURE_HOME/immutable")" = data
fi

# Disposable-user cross-UID elevation fixture (principal, socket, and full-chain containment).
stage=$(mktemp -d /tmp/ccs-unix-stage.XXXXXXXX)
chmod 0755 "$stage"
staged_test="$stage/ccs-core-tests"
staged_cli="$stage/cleancodeshit"
install -m 0755 "$test_exe" "$staged_test"
install -m 0755 "$cli_exe" "$staged_cli"

user_suffix=$(od -An -tx1 -N6 /dev/urandom | tr -d ' \t\n')
disposable_user="ccs-ci-$user_suffix"

if [[ $os_name == Linux ]]; then
    sudo -n useradd -m -s /bin/bash "$disposable_user"
    disposable_uid=$(id -u "$disposable_user")
    disposable_gid=$(id -g "$disposable_user")
    disposable_home=$(getent passwd "$disposable_user" | cut -d: -f6)
    run_dir=/run
    expected_sha=$(printf 'ccs-sha256-cross-check' | sha256sum | awk '{print $1}')
else
    disposable_uid=$(python3 - <<'PY'
import subprocess
used = set()
out = subprocess.check_output(["dscl", ".", "-list", "/Users", "UniqueID"], text=True)
for line in out.splitlines():
    parts = line.split()
    if len(parts) >= 2 and parts[-1].isdigit():
        used.add(int(parts[-1]))
for candidate in range(550, 999):
    if candidate not in used:
        print(candidate)
        break
else:
    raise SystemExit("No free macOS disposable UID available")
PY
)
    sudo -n dscl . -create "/Users/$disposable_user"
    sudo -n dscl . -create "/Users/$disposable_user" UserShell /bin/bash
    sudo -n dscl . -create "/Users/$disposable_user" RealName "CCS Disposable CI User"
    sudo -n dscl . -create "/Users/$disposable_user" UniqueID "$disposable_uid"
    sudo -n dscl . -create "/Users/$disposable_user" PrimaryGroupID 20
    sudo -n dscl . -create "/Users/$disposable_user" NFSHomeDirectory "/Users/$disposable_user"
    sudo -n mkdir -m 700 "/Users/$disposable_user"
    sudo -n chown "$disposable_uid:20" "/Users/$disposable_user"
    disposable_gid=20
    disposable_home="/Users/$disposable_user"
    run_dir=/private/var/run
    expected_sha=$(printf 'ccs-sha256-cross-check' | shasum -a 256 | awk '{print $1}')
fi

sudo -n install -d -o "$disposable_uid" -g "$disposable_gid" -m 0700 "$disposable_home/.bun"
sudo -n install -d -o "$disposable_uid" -g "$disposable_gid" -m 0700 "$disposable_home/.bun/install"
sudo -n install -d -o 0 -g 0 -m 0755 "$disposable_home/.bun/install/cache"
printf 'elevated fixture' > "$space/blocked.txt"
sudo -n install -o 0 -g 0 -m 0644 "$space/blocked.txt" "$disposable_home/.bun/install/cache/blocked.txt"
printf 'hardlink fixture' > "$space/aliased.txt"
sudo -n install -o 0 -g 0 -m 0644 "$space/aliased.txt" "$disposable_home/.bun/install/cache/aliased.txt"
sudo -n ln "$disposable_home/.bun/install/cache/aliased.txt" "$disposable_home/.bun/install/cache/aliased-other.txt"
printf 'outside cache' > "$space/sentinel.txt"
sudo -n install -o "$disposable_uid" -g "$disposable_gid" -m 0644 "$space/sentinel.txt" "$disposable_home/outside-sentinel.txt"

for operation in writable-ancestor forged-uid forged-home unapproved-item changed-manifest sudo-uid-mismatch hard-link; do
    sock_token=$(od -An -tx1 -N16 /dev/urandom | tr -d ' \t\n')
    sock="$run_dir/ccs-elevated-$sock_token.sock"
    server_sudo_uid=$disposable_uid
    if [[ $operation == sudo-uid-mismatch ]]; then
        server_sudo_uid=0
    fi
    server_log="$space/server-$operation.log"
    client_log="$space/client-$operation.log"

    sudo -n env -u SUDO_UID -u PKEXEC_UID \
        GITHUB_ACTIONS="$GITHUB_ACTIONS" \
        RUNNER_ENVIRONMENT="$RUNNER_ENVIRONMENT" \
        CCS_UNIX_HELPER_SOCKET="$sock" \
        CCS_UNIX_HELPER_OPERATION="$operation" \
        CCS_UNIX_DISPOSABLE_UID="$disposable_uid" \
        CCS_UNIX_DISPOSABLE_HOME="$disposable_home" \
        SUDO_UID="$server_sudo_uid" \
        "$staged_test" --ignored --exact unix_fs::elevated::tests::hosted_server > "$server_log" 2>&1 &
    server_pid=$!

    client_status=0
    sudo -n -u "$disposable_user" env -u HOME -u SUDO_UID -u PKEXEC_UID \
        GITHUB_ACTIONS="$GITHUB_ACTIONS" \
        RUNNER_ENVIRONMENT="$RUNNER_ENVIRONMENT" \
        CCS_UNIX_HELPER_SOCKET="$sock" \
        CCS_UNIX_HELPER_OPERATION="$operation" \
        CCS_UNIX_DISPOSABLE_UID="$disposable_uid" \
        CCS_UNIX_DISPOSABLE_HOME="$disposable_home" \
        CCS_EXPECTED_SHA256="$expected_sha" \
        "$staged_test" --ignored --exact unix_fs::elevated::tests::hosted_client > "$client_log" 2>&1 || client_status=$?

    server_status=0
    wait "$server_pid" || server_status=$?

    cat "$client_log"
    cat "$server_log"
    test "$client_status" -eq 0
    test "$server_status" -eq 0
    grep -Fx 'test unix_fs::elevated::tests::hosted_client ... ok' "$client_log"
    grep -Fx 'test unix_fs::elevated::tests::hosted_server ... ok' "$server_log"

    sudo -n cmp -s "$space/blocked.txt" "$disposable_home/.bun/install/cache/blocked.txt"
    sudo -n cmp -s "$space/aliased.txt" "$disposable_home/.bun/install/cache/aliased.txt"
    sudo -n cmp -s "$space/sentinel.txt" "$disposable_home/outside-sentinel.txt"
done

# The public elevated-delete CLI must fail closed even when invoked as root.
zero_sock="$run_dir/ccs-elevated-00000000000000000000000000000000.sock"
zero_digest="0000000000000000000000000000000000000000000000000000000000000000"
cli_status=0
sudo -n "$staged_cli" elevated-delete --manifest "$zero_sock" --sha256 "$zero_digest" > "$space/cli.log" 2>&1 || cli_status=$?
cat "$space/cli.log"
test "$cli_status" -ne 0
sudo -n cmp -s "$space/blocked.txt" "$disposable_home/.bun/install/cache/blocked.txt"
sudo -n cmp -s "$space/sentinel.txt" "$disposable_home/outside-sentinel.txt"
