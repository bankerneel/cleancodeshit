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
other_user=''
admin_user=''
admin_password=''
sudoers_rule=''
mount_active=''
unstaged=''
root_stage=''
mounted_darwin=0
os_name=$(uname -s)

unmount_fixture() {
    if [[ -n $mount_active ]]; then
        if [[ $os_name == Linux ]]; then
            sudo -n umount "$mount_active" >/dev/null 2>&1 || true
        else
            sudo -n hdiutil detach -force "$mount_active" >/dev/null 2>&1 || true
        fi
        mount_active=''
    fi
}

remove_user() {
    local name=$1
    if [[ -n $name ]]; then
        if [[ $os_name == Linux ]]; then
            sudo -n userdel -r "$name" >/dev/null 2>&1 || true
        elif [[ $os_name == Darwin ]]; then
            sudo -n dscl . -delete "/Users/$name" >/dev/null 2>&1 || true
            sudo -n rm -rf "/Users/$name" >/dev/null 2>&1 || true
        fi
    fi
}

cleanup() {
    unmount_fixture
    if [[ -n $sudoers_rule ]]; then
        sudo -n rm -f "$sudoers_rule" >/dev/null 2>&1 || true
    fi
    remove_user "$disposable_user"
    remove_user "$other_user"
    remove_user "$admin_user"
    if [[ $mounted_darwin -eq 1 ]]; then
        hdiutil detach "$CCS_UNIX_FIXTURE_HOME/mounted" >/dev/null 2>&1 || true
    fi
    if [[ -n $stage && -d $stage ]]; then
        sudo -n rm -rf "$stage" >/dev/null 2>&1 || true
    fi
    if [[ -n $unstaged && -d $unstaged ]]; then
        rm -rf "$unstaged" >/dev/null 2>&1 || true
    fi
    if [[ -n $root_stage ]]; then
        sudo -n rm -f "$root_stage/cleancodeshit" >/dev/null 2>&1 || true
        sudo -n rmdir "$root_stage" >/dev/null 2>&1 || true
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

bun_cache="$CCS_UNIX_FIXTURE_HOME/.bun/install/cache"
mkdir -p -- "$bun_cache/.git" "$bun_cache/mounted" "$bun_cache/backup.sparsebundle"
awk 'BEGIN { s=""; for (i=0;i<64;i++) s=s "aaaaaaaa"; for (i=0;i<16;i++) printf "%s", s }' > "$bun_cache/plain.bin"
cp -- "$space/data" "$CCS_UNIX_FIXTURE_HOME/.bun/install/keep.txt"
printf '[core]' > "$bun_cache/.git/config"
cp -- "$space/data" "$bun_cache/image.iso"
cp -- "$space/data" "$bun_cache/disk.dmg"
cp -- "$space/data" "$bun_cache/backup.sparsebundle/sentinel.bin"
sudo -n install -d -m 0755 "$bun_cache/root-owned"
sudo -n install -m 0644 "$space/data" "$bun_cache/root-owned/file"

export CCS_UNIX_FIXTURE_ROOT_MOUNT="$space/home-root-mount"
root_mount_cache="$CCS_UNIX_FIXTURE_ROOT_MOUNT/.bun/install/cache"
mkdir -m 700 -- "$CCS_UNIX_FIXTURE_ROOT_MOUNT"
mkdir -p -- "$root_mount_cache"

case $(uname -s) in
    Linux)
        sudo -n mount --bind "$space/bind-source" "$bun_cache/mounted"
        sudo -n mount --bind "$space/bind-source" "$root_mount_cache"
        if [[ ${CCS_UNIX_IMMUTABLE:-} == 1 ]]; then
            cp -- "$space/data" "$bun_cache/immutable"
            sudo -n chattr +i "$bun_cache/immutable"
        fi
        ;;
    Darwin)
        hdiutil create -size 16m -fs HFS+ -volname CCSBunFixture "$space/bun-fixture.dmg"
        hdiutil attach -nobrowse -mountpoint "$bun_cache/mounted" "$space/bun-fixture.dmg"
        hdiutil create -size 16m -fs HFS+ -volname CCSRootMount "$space/root-mount-fixture.dmg"
        hdiutil attach -nobrowse -mountpoint "$root_mount_cache" "$space/root-mount-fixture.dmg"
        trap 'hdiutil detach "$root_mount_cache" || true; hdiutil detach "$bun_cache/mounted" || true; hdiutil detach "$CCS_UNIX_FIXTURE_HOME/mounted" || true; cleanup' EXIT
        cp -- "$space/data" "$bun_cache/mounted/keep"
        cp -- "$space/data" "$root_mount_cache/keep"
        cp -- "$space/data" "$bun_cache/immutable"
        chflags uchg "$bun_cache/immutable"
        ;;
esac

run_fixture live::unix::tests::hosted_live_clean_enforces_mounts_permissions_immutable_and_protections
test ! -e "$bun_cache/plain.bin"
test "$(cat "$CCS_UNIX_FIXTURE_HOME/.bun/install/keep.txt")" = data
test "$(cat "$bun_cache/.git/config")" = '[core]'
test "$(cat "$bun_cache/image.iso")" = data
test "$(cat "$bun_cache/disk.dmg")" = data
test "$(cat "$bun_cache/backup.sparsebundle/sentinel.bin")" = data
test "$(cat "$bun_cache/mounted/keep")" = data
test "$(cat "$root_mount_cache/keep")" = data
test "$(cat "$bun_cache/root-owned/file")" = data
if [[ ${CCS_UNIX_IMMUTABLE:-} == 1 ]]; then
    test "$(cat "$bun_cache/immutable")" = data
fi

# ---------------------------------------------------------------------------
# Elevated deletion. Everything below runs on the disposable hosted runner.
#
# * The CLI helper is installed in a directory only root can change.
# * Two disposable users exist. The first has a sudoers rule that names only
#   that helper. The second has no rule.
# * Each scenario builds a fresh fixture inside a disposable home, runs the
#   hosted test driver as that user with a hostile environment, then checks the
#   result as root.
# ---------------------------------------------------------------------------

if [[ $os_name == Linux ]]; then
    root_group=root
    stage_parent=/usr/lib
    run_dir=/run
else
    root_group=wheel
    stage_parent=/Library
    run_dir=/private/var/run
fi

random_hex() {
    od -An -tx1 -N"$1" /dev/urandom | tr -d ' \t\n'
}

payload="$space/payload"
printf 'ccs-elevation-payload' > "$payload"

stage="$stage_parent/ccs-ci-stage-$(random_hex 6)"
sudo -n install -d -o 0 -g "$root_group" -m 0755 "$stage"
sudo -n install -o 0 -g "$root_group" -m 0755 "$test_exe" "$stage/ccs-core-tests"
sudo -n install -o 0 -g "$root_group" -m 0755 "$cli_exe" "$stage/cleancodeshit"
staged_test="$stage/ccs-core-tests"
staged_cli="$stage/cleancodeshit"

# Show who owns every directory above the helper, for the log.
if command -v namei > /dev/null 2>&1; then
    namei -l "$staged_cli"
else
    ls -ld / "$stage_parent" "$stage" "$staged_cli"
fi

# Sets new_uid, new_gid and new_home for a freshly created disposable user.
create_user() {
    local name=$1
    if [[ $os_name == Linux ]]; then
        sudo -n useradd -m -s /bin/bash "$name"
        new_uid=$(id -u "$name")
        new_gid=$(id -g "$name")
        new_home=$(getent passwd "$name" | cut -d: -f6)
    else
        new_uid=$(dscl . -list /Users UniqueID | awk '{ used[$NF] = 1 } END { for (id = 550; id < 999; id++) if (!(id in used)) { print id; exit } }')
        if [[ -z $new_uid ]]; then
            echo 'No free macOS disposable UID available' >&2
            exit 1
        fi
        sudo -n dscl . -create "/Users/$name"
        sudo -n dscl . -create "/Users/$name" UserShell /bin/bash
        sudo -n dscl . -create "/Users/$name" RealName "CCS Disposable CI User"
        sudo -n dscl . -create "/Users/$name" UniqueID "$new_uid"
        sudo -n dscl . -create "/Users/$name" PrimaryGroupID 20
        sudo -n dscl . -create "/Users/$name" NFSHomeDirectory "/Users/$name"
        sudo -n mkdir -m 700 "/Users/$name"
        sudo -n chown "$new_uid:20" "/Users/$name"
        new_gid=20
        new_home="/Users/$name"
    fi
}

disposable_user="ccs-ci-a$(random_hex 5)"
create_user "$disposable_user"
disposable_uid=$new_uid
disposable_gid=$new_gid
disposable_home=$new_home

other_user="ccs-ci-b$(random_hex 5)"
create_user "$other_user"
other_uid=$new_uid
other_gid=$new_gid
other_home=$new_home

test "$disposable_uid" -ne "$other_uid"

# The first user may run the staged helper as root and nothing else.
sudoers_rule="/etc/sudoers.d/$disposable_user"
sudo -n mkdir -p /etc/sudoers.d
printf '%s ALL=(root) NOPASSWD: %s\n' "$disposable_user" "$staged_cli" | sudo -n tee "$sudoers_rule" > /dev/null
sudo -n chmod 0440 "$sudoers_rule"
sudo -n visudo -cf "$sudoers_rule"

# Fixture helpers. They act on fx_home, fx_uid and fx_gid.
fx_home=''
fx_uid=''
fx_gid=''

fx_select() {
    fx_home=$1
    fx_uid=$2
    fx_gid=$3
}
fx_root_dir() { sudo -n install -d -o 0 -g "$root_group" -m "$2" "${fx_home:?}/$1"; }
fx_user_dir() { sudo -n install -d -o "$fx_uid" -g "$fx_gid" -m "$2" "${fx_home:?}/$1"; }
fx_root_file() { sudo -n install -o 0 -g "$root_group" -m 0644 "$payload" "${fx_home:?}/$1"; }
fx_user_file() { sudo -n install -o "$fx_uid" -g "$fx_gid" -m 0644 "$payload" "${fx_home:?}/$1"; }

fx_reset() {
    case ${fx_home:?} in
        /home/ccs-ci-* | /Users/ccs-ci-*) ;;
        *)
            echo "Refusing to reset $fx_home" >&2
            exit 1
            ;;
    esac
    unmount_fixture
    sudo -n rm -rf "${fx_home:?}/.bun" "${fx_home:?}/.npm" "${fx_home:?}/keep" \
        "${fx_home:?}/victim" "${fx_home:?}/victim.txt" \
        "${fx_home:?}/outside-sentinel.txt" "${fx_home:?}/bin" "${fx_home:?}/reloc" \
        "${fx_home:?}/Sample.app"
    fx_user_file outside-sentinel.txt
}

# A root-owned Bun cache inside a user-owned install directory, as left by
# `sudo bun install`.
fx_standard() {
    fx_reset
    fx_user_dir .bun 0755
    fx_user_dir .bun/install 0755
    fx_root_dir .bun/install/cache 0755
    fx_root_dir .bun/install/cache/pkg 0755
    fx_root_file .bun/install/cache/pkg/data.tgz
    fx_root_file .bun/install/cache/top.bin
}

# A user-owned cache directory holding root-owned entries, so the user can
# rename and replace them.
fx_user_cache() {
    fx_reset
    fx_user_dir .bun 0755
    fx_user_dir .bun/install 0755
    fx_user_dir .bun/install/cache 0755
    fx_root_dir .bun/install/cache/pkg 0755
    fx_root_file .bun/install/cache/pkg/data.tgz
    fx_root_file .bun/install/cache/top.bin
    fx_user_file .bun/install/cache/mine.bin
    fx_user_file victim.txt
}

fx_hard_link() {
    fx_reset
    fx_user_dir .bun 0755
    fx_user_dir .bun/install 0755
    fx_root_dir .bun/install/cache 0755
    fx_root_file .bun/install/cache/linked.bin
    sudo -n ln "$fx_home/.bun/install/cache/linked.bin" "$fx_home/.bun/install/cache/linked-other.bin"
    fx_user_dir keep 0755
    sudo -n ln "$fx_home/.bun/install/cache/linked.bin" "$fx_home/keep/outside-link.bin"
}

fx_mount() {
    fx_reset
    fx_user_dir .bun 0755
    fx_user_dir .bun/install 0755
    fx_root_dir .bun/install/cache 0755
    fx_root_file .bun/install/cache/plain.txt
    fx_root_dir .bun/install/cache/mnt 0755
    mount_active="$fx_home/.bun/install/cache/mnt"
    if [[ $os_name == Linux ]]; then
        rm -rf "${space:?}/mount-src"
        mkdir -m 0755 "$space/mount-src"
        install -m 0644 "$payload" "$space/mount-src/inside.txt"
        sudo -n mount --bind "$space/mount-src" "$mount_active"
    else
        rm -f "${space:?}/mount.dmg"
        hdiutil create -size 8m -fs HFS+ -volname CCSMount "$space/mount.dmg"
        sudo -n hdiutil attach -nobrowse -mountpoint "$mount_active" "$space/mount.dmg"
        sudo -n chmod 0755 "$mount_active"
        sudo -n install -m 0644 "$payload" "$mount_active/inside.txt"
    fi
}

# A failed scenario or assertion is recorded, and the rest still run, so one
# hosted run reports every problem.
failed=0
fail() {
    echo "FAILED: $*" >&2
    failed=1
}
assert_payload() {
    sudo -n cmp -s "$payload" "$1" || fail "expected the fixture payload in $1"
}
assert_absent() {
    if sudo -n test -e "$1" || sudo -n test -L "$1"; then
        fail "expected $1 to be removed"
    fi
}
assert_present() {
    if ! sudo -n test -e "$1" && ! sudo -n test -L "$1"; then
        fail "expected $1 to remain"
    fi
}

scenario_socket=''
# A command that starts the scenario, such as one that sets its login session.
scenario_prefix=()

run_scenario() {
    local scenario=$1 user=$2 uid=$3 home=$4
    local log="$space/scenario-$scenario.log" err_log="$space/scenario-$scenario.err.log" status=0
    echo "== scenario $scenario as $user"
    ${scenario_prefix[@]+"${scenario_prefix[@]}"} sudo -n -u "$user" env -i \
        PATH=/nonexistent:/usr/bin:/bin \
        HOME=/nonexistent-ccs-home \
        SUDO_USER=root \
        GITHUB_ACTIONS="$GITHUB_ACTIONS" \
        RUNNER_ENVIRONMENT="$RUNNER_ENVIRONMENT" \
        CCS_UNIX_SCENARIO="$scenario" \
        CCS_UNIX_HELPER="$staged_cli" \
        CCS_UNIX_HELPER_SOCKET="$scenario_socket" \
        CCS_UNIX_DISPOSABLE_UID="$uid" \
        CCS_UNIX_DISPOSABLE_HOME="$home" \
        CCS_UNIX_OTHER_UID="$other_uid" \
        CCS_UNIX_OTHER_HOME="$other_home" \
        CCS_UNIX_ADMIN_USER="$admin_user" \
        CCS_UNIX_ADMIN_PASSWORD="$admin_password" \
        "$staged_test" --ignored --exact --show-output unix_fs::elevated::tests::hosted_scenario \
        > "$log" 2> "$err_log" || status=$?
    cat "$log"
    cat "$err_log"
    # Success comes from the exit status and the summary line, which is always
    # on its own line. A stderr fragment without a trailing newline can glue
    # onto the per-test "ok" line when the streams are merged, so the per-test
    # line is not a reliable signal.
    if [[ $status -ne 0 ]]; then
        fail "scenario $scenario exited with status $status"
    elif ! grep -F 'test result: ok. 1 passed; 0 failed' "$log" > /dev/null; then
        fail "scenario $scenario did not report success"
    fi
}

home=$disposable_home
cache="$home/.bun/install/cache"

# A root-owned entry is removed through the helper and only through it.
fx_select "$disposable_home" "$disposable_uid" "$disposable_gid"
fx_standard
run_scenario delete-root-owned "$disposable_user" "$disposable_uid" "$disposable_home"
assert_absent "$cache"
assert_present "$home/.bun/install"
assert_payload "$home/outside-sentinel.txt"

# A user-owned directory above the cache is swapped for a symlink after the
# scan. The link leads to a root-owned copy of the same tree, so a helper that
# followed it would remove real entries.
fx_standard
fx_user_dir victim 0755
fx_root_dir victim/cache 0755
fx_root_dir victim/cache/pkg 0755
fx_root_file victim/cache/pkg/data.tgz
fx_root_file victim/cache/top.bin
run_scenario symlink-swap-dir "$disposable_user" "$disposable_uid" "$disposable_home"
assert_payload "$home/victim/cache/pkg/data.tgz"
assert_payload "$home/victim/cache/top.bin"
assert_payload "$home/.bun/install.moved/cache/pkg/data.tgz"
assert_payload "$home/.bun/install.moved/cache/top.bin"

# The leaf is swapped for a symlink after the scan.
fx_user_cache
run_scenario symlink-swap-leaf "$disposable_user" "$disposable_uid" "$disposable_home"
assert_payload "$home/victim.txt"

# A user-owned directory above the cache is replaced after the scan.
fx_standard
run_scenario dir-replaced "$disposable_user" "$disposable_uid" "$disposable_home"
assert_payload "$cache/pkg/data.tgz"
assert_payload "$cache/top.bin"
assert_payload "$home/.bun/install.moved/cache/pkg/data.tgz"
assert_payload "$home/.bun/install.moved/cache/top.bin"

# The user-owned cache directory is replaced after the scan.
fx_user_cache
run_scenario leaf-dir-replaced "$disposable_user" "$disposable_uid" "$disposable_home"
assert_payload "$cache/pkg/data.tgz"
assert_payload "$cache/top.bin"
assert_payload "$home/.bun/install/cache.moved/pkg/data.tgz"
assert_payload "$home/.bun/install/cache.moved/top.bin"

# A mount point and a file inside a mount are refused.
fx_mount
run_scenario mount-point "$disposable_user" "$disposable_uid" "$disposable_home"
assert_payload "$home/.bun/install/cache/plain.txt"
assert_payload "$home/.bun/install/cache/mnt/inside.txt"
unmount_fixture

# Entries outside the approved scope, outside the home or beyond a link.
fx_standard
sudo -n ln -s /etc "$cache/escape"
run_scenario outside-home "$disposable_user" "$disposable_uid" "$disposable_home"
assert_payload "$home/outside-sentinel.txt"
assert_present "$cache/escape"
assert_present "$cache/top.bin"

# A manifest naming another user, another home or root is refused.
fx_select "$other_home" "$other_uid" "$other_gid"
fx_standard
fx_select "$disposable_home" "$disposable_uid" "$disposable_gid"
fx_standard
run_scenario wrong-principal "$disposable_user" "$disposable_uid" "$disposable_home"
assert_payload "$cache/top.bin"
assert_payload "$other_home/.bun/install/cache/top.bin"
assert_payload "$other_home/.bun/install/cache/pkg/data.tgz"

# A hard linked file loses only the approved name.
fx_hard_link
run_scenario hard-link "$disposable_user" "$disposable_uid" "$disposable_home"
assert_absent "$cache/linked.bin"
assert_payload "$cache/linked-other.bin"
assert_payload "$home/keep/outside-link.bin"

# An entry the user could remove without privileges is refused.
fx_user_cache
run_scenario user-owned-entry "$disposable_user" "$disposable_uid" "$disposable_home"
assert_payload "$cache/mine.bin"

# Directory relocation. A root-owned directory that the user cannot write sits
# in a user-owned parent. The user must not be able to move it into another
# directory, or a parent could leave its verified place after the last check.
# The scenario asserts the refusal and reports the result either way.
fx_reset
fx_user_dir reloc 0755
fx_user_dir reloc/src 0755
fx_user_dir reloc/dst 0755
fx_root_dir reloc/src/rootdir 0755
fx_root_file reloc/src/rootdir/file
run_scenario rename-probe "$disposable_user" "$disposable_uid" "$disposable_home"

# The user cannot create, rename, replace or link a name in a root-owned
# directory, so a verified leaf cannot be swapped before the unlink. Nothing
# changed, so the helper then removes exactly the entries.
fx_standard
run_scenario leaf-swap-impossible "$disposable_user" "$disposable_uid" "$disposable_home"
assert_absent "$cache/pkg"
assert_absent "$cache/top.bin"
assert_absent "$home/moved-pkg"
assert_payload "$home/outside-sentinel.txt"

# A directory in the chain that the user can write through an ACL (macOS) or a
# group-write mask (Linux) is refused.
fx_standard
if [[ $os_name == Linux ]]; then
    command -v setfacl > /dev/null 2>&1 || sudo -n apt-get install -y -qq acl > /dev/null
    sudo -n setfacl -m "u:$disposable_user:rwx" "$cache/pkg"
else
    sudo -n chmod +a "everyone allow add_file,add_subdirectory,delete_child" "$cache/pkg"
fi
run_scenario acl-write "$disposable_user" "$disposable_uid" "$disposable_home"
assert_payload "$cache/top.bin"
assert_payload "$cache/pkg/data.tgz"

# A user-owned directory between the first root-owned one and the entry's
# parent is refused, and so is a root-owned directory whose parent is the user's.
fx_standard
fx_user_dir .bun/install/cache/mid 0755
fx_root_dir .bun/install/cache/mid/pkg 0755
fx_root_file .bun/install/cache/mid/pkg/data.tgz
run_scenario user-owned-below-anchor "$disposable_user" "$disposable_uid" "$disposable_home"
assert_payload "$cache/mid/pkg/data.tgz"

# Consent that is missing, expired, from the future, that does not cover the
# entries or that was made for a different list is refused. The scan lists
# late.bin, so the scenario can leave it out of a consent or put it in a request
# that the consent was not made for.
fx_standard
fx_root_file .bun/install/cache/late.bin
run_scenario consent-refusals "$disposable_user" "$disposable_uid" "$disposable_home"
assert_payload "$cache/top.bin"
assert_payload "$cache/late.bin"
assert_payload "$cache/pkg/data.tgz"

# A consent record is good for one helper run: the same request sent twice is
# refused the second time as a replay.
fx_standard
run_scenario consent-replay "$disposable_user" "$disposable_uid" "$disposable_home"
assert_absent "$cache/top.bin"
assert_absent "$cache/pkg"
assert_payload "$home/outside-sentinel.txt"

# A file and a directory that another account owns, here the second disposable
# user, sit in a root-owned cache. Root removes what root owns, so the scan does
# not list them, a request that names them is refused with the typed reason and
# a normal run leaves them in place.
fx_standard
sudo -n install -o "$other_uid" -g "$other_gid" -m 0644 "$payload" "$cache/svc.bin"
sudo -n install -d -o "$other_uid" -g "$other_gid" -m 0755 "$cache/svc-dir"
run_scenario foreign-owner "$disposable_user" "$disposable_uid" "$disposable_home"
assert_payload "$cache/svc.bin"
assert_present "$cache/svc-dir"
assert_absent "$cache/top.bin"
assert_absent "$cache/pkg"

# A standard cleanup that holds the home directory's flock makes the helper
# return Busy, and the helper proceeds once the holder lets go.
fx_standard
run_scenario home-flock-busy "$disposable_user" "$disposable_uid" "$disposable_home"
assert_absent "$cache/top.bin"
assert_absent "$cache/pkg"

# A second helper for the same home is refused while the first holds the lock.
# Root holds the lock file that the helper would take, then the scenario asks
# for a real helper run.
fx_standard
run_scenario lock-path "$disposable_user" "$disposable_uid" "$disposable_home"
lock_path=$(sed -n 's/^LOCK_PATH=//p' "$space/scenario-lock-path.log" | head -n 1)
test -n "$lock_path"
lock_release="$space/lock-release"
rm -f "$lock_release"
lock_holder='
import fcntl, os, sys, time
fd = os.open(sys.argv[1], os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
print("held", flush=True)
deadline = time.time() + 120
while not os.path.exists(sys.argv[2]) and time.time() < deadline:
    time.sleep(0.2)
'
sudo -n "$(command -v python3)" -c "$lock_holder" "$lock_path" "$lock_release" > "$space/lock-holder.log" 2>&1 &
lock_holder_pid=$!
for _ in $(seq 1 50); do
    grep -Fx held "$space/lock-holder.log" > /dev/null 2>&1 && break
    sleep 0.2
done
grep -Fx held "$space/lock-holder.log" > /dev/null || fail "the lock holder did not start"
run_scenario second-helper-busy "$disposable_user" "$disposable_uid" "$disposable_home"
touch "$lock_release"
wait "$lock_holder_pid" || true
cat "$space/lock-holder.log"
assert_payload "$cache/top.bin"
assert_payload "$cache/pkg/data.tgz"

# With the lock free again, a request in which an early entry is removed, a
# later one fails and the last is removed reports each entry.
fx_root_file .bun/install/cache/last.bin
run_scenario mid-run-failure "$disposable_user" "$disposable_uid" "$disposable_home"
assert_absent "$cache/top.bin"
assert_absent "$cache/last.bin"
assert_payload "$cache/pkg/data.tgz"

# A user without a sudoers rule never reaches the helper.
fx_select "$other_home" "$other_uid" "$other_gid"
fx_standard
run_scenario no-sudo-rule "$other_user" "$other_uid" "$other_home"
assert_payload "$other_home/.bun/install/cache/top.bin"
assert_payload "$other_home/.bun/install/cache/pkg/data.tgz"

# A helper that the user owns is never run as root.
fx_select "$disposable_home" "$disposable_uid" "$disposable_gid"
fx_standard
run_scenario user-owned-helper "$disposable_user" "$disposable_uid" "$disposable_home"
assert_payload "$cache/top.bin"

# The helper was started for another user. This user connects with a valid
# request anyway and is refused. The helper then gives up.
fx_standard
zero_digest=0000000000000000000000000000000000000000000000000000000000000000
scenario_socket="$run_dir/ccs-elevated-$(random_hex 16).sock"
helper_log="$space/helper-other.log"
sudo -n env SUDO_UID="$other_uid" "$staged_cli" elevated-delete \
    --manifest "$scenario_socket" --sha256 "$zero_digest" > "$helper_log" 2>&1 &
helper_pid=$!
run_scenario launched-for-other-user "$disposable_user" "$disposable_uid" "$disposable_home"
helper_status=0
wait "$helper_pid" || helper_status=$?
cat "$helper_log"
test "$helper_status" -ne 0
scenario_socket=''
assert_payload "$cache/top.bin"
assert_payload "$cache/pkg/data.tgz"

# The helper binary refuses to act outside its launch contract. Each refusal
# must be immediate and must leave the fixture alone.
zero_sock="$run_dir/ccs-elevated-00000000000000000000000000000000.sock"

# Not root.
status=0
"$staged_cli" elevated-delete --manifest "$zero_sock" --sha256 "$zero_digest" > "$space/cli-user.log" 2>&1 || status=$?
cat "$space/cli-user.log"
test "$status" -ne 0

# Root, but not started by sudo or pkexec.
status=0
sudo -n env -u SUDO_UID -u PKEXEC_UID "$staged_cli" elevated-delete \
    --manifest "$zero_sock" --sha256 "$zero_digest" > "$space/cli-direct.log" 2>&1 || status=$?
cat "$space/cli-direct.log"
test "$status" -ne 0
grep -F 'not started by sudo or pkexec' "$space/cli-direct.log"

# The user that the macOS prompt names counts only for a copy that it staged.
status=0
sudo -n env -u SUDO_UID -u PKEXEC_UID CCS_ELEVATED_UID="$disposable_uid" "$staged_cli" elevated-delete \
    --manifest "$zero_sock" --sha256 "$zero_digest" > "$space/cli-direct.log" 2>&1 || status=$?
cat "$space/cli-direct.log"
test "$status" -ne 0
grep -F 'not started by sudo or pkexec' "$space/cli-direct.log"

# Root and started by sudo, but installed where a user can replace it.
unstaged=$(mktemp -d "$RUNNER_TEMP/ccs-unstaged.XXXXXXXX")
install -m 0755 "$cli_exe" "$unstaged/cleancodeshit"
status=0
sudo -n env SUDO_UID="$disposable_uid" "$unstaged/cleancodeshit" elevated-delete \
    --manifest "$zero_sock" --sha256 "$zero_digest" > "$space/cli-unstaged.log" 2>&1 || status=$?
cat "$space/cli-unstaged.log"
test "$status" -ne 0
grep -F 'not in a root-controlled location' "$space/cli-unstaged.log"

assert_payload "$cache/top.bin"
assert_payload "$cache/pkg/data.tgz"
assert_payload "$home/outside-sentinel.txt"

# ---------------------------------------------------------------------------
# The macOS administrator prompt that the desktop app uses.
#
# Nobody can type on a hosted runner, so the scenarios hand the prompt the
# password of a third disposable account, an administrator. The app side runs
# as the first disposable user, who is not one. The dialog itself needs a check
# on a real Mac.
# ---------------------------------------------------------------------------

if [[ $os_name == Darwin ]]; then
    admin_user="ccs-ci-c$(random_hex 5)"
    create_user "$admin_user"
    admin_password=$(random_hex 12)
    echo "::add-mask::$admin_password"
    sudo -n dscl . -passwd "/Users/$admin_user" "$admin_password"
    sudo -n dseditgroup -o edit -a "$admin_user" -t user admin

    # Sign a user in to a new audit session, as the login window does, then run
    # the rest of the arguments in it. Only root can.
    login_session='
import ctypes, os, sys
class Info(ctypes.Structure):
    _fields_ = [("user", ctypes.c_uint32), ("mask", ctypes.c_uint32 * 2),
                ("port", ctypes.c_int32), ("kind", ctypes.c_uint32),
                ("address", ctypes.c_uint32 * 4), ("session", ctypes.c_int32),
                ("flags", ctypes.c_uint64)]
info = Info(user=int(sys.argv[1]), kind=4, session=-1)
libc = ctypes.CDLL(None, use_errno=True)
if libc.setaudit_addr(ctypes.byref(info), ctypes.sizeof(info)) != 0:
    raise OSError(ctypes.get_errno(), "setaudit_addr")
os.execvp(sys.argv[2], sys.argv[2:])
'

    # The app as its user installed it, with the helper beside its program.
    fx_app() {
        fx_standard
        fx_user_dir Sample.app 0755
        fx_user_dir Sample.app/Contents 0755
        fx_user_dir Sample.app/Contents/MacOS 0755
        sudo -n install -o "$fx_uid" -g "$fx_gid" -m 0755 "$cli_exe" \
            "$fx_home/Sample.app/Contents/MacOS/ccs-elevate"
    }
    # Root's staged copy must be gone after every run.
    assert_unstaged() {
        local listing
        listing=$(sudo -n ls -A /private/var/root) || fail 'cannot list the home of root'
        if grep -F .ccs-elevated- <<< "$listing"; then
            fail 'expected no staged helper in the home of root'
        fi
    }

    fx_select "$disposable_home" "$disposable_uid" "$disposable_gid"
    scenario_prefix=(sudo -n "$(command -v python3)" -c "$login_session" "$disposable_uid")

    # What the prompt hands to its script, for the log. macOS starts the script
    # from a system service, so nothing in it names the user of the app.
    echo '== identity behind the prompt'
    "${scenario_prefix[@]}" sudo -n -u "$disposable_user" env -i PATH=/usr/bin:/bin /usr/bin/osascript \
        -e 'on run argv' \
        -e 'do shell script (item 1 of argv) user name (item 2 of argv) password (item 3 of argv) with administrator privileges' \
        -e 'end run' \
        'exec 2>&1; id -ru; id -u; id -A; env | cut -d= -f1; ps -o pid,ppid,ruid,uid,comm -p $$,$PPID' \
        "$admin_user" "$admin_password" | tr '\r' '\n' || fail 'the prompt did not run its script'

    # The confirmed list goes and nothing else does.
    fx_app
    fx_user_file .bun/keep.txt
    run_scenario desktop-prompt "$disposable_user" "$disposable_uid" "$disposable_home"
    assert_absent "$cache/top.bin"
    assert_absent "$cache/pkg"
    assert_payload "$home/.bun/keep.txt"
    assert_payload "$home/outside-sentinel.txt"
    assert_unstaged

    # A wrong password, a helper that was replaced after the app pinned it and a
    # manifest that names another user or home change nothing.
    for scenario in desktop-wrong-password desktop-swapped-helper desktop-forged-manifest; do
        fx_app
        run_scenario "$scenario" "$disposable_user" "$disposable_uid" "$disposable_home"
        assert_payload "$cache/top.bin"
        assert_payload "$cache/pkg/data.tgz"
        assert_unstaged
    done

    # A staged helper was started for the second user. The first user
    # connects with a valid request anyway and is refused.
    fx_standard
    root_stage=$(sudo -n mktemp -d /private/var/root/.ccs-elevated-XXXXXXXXXX)
    sudo -n install -o 0 -g "$root_group" -m 0500 "$cli_exe" "$root_stage/cleancodeshit"
    scenario_prefix=()
    scenario_socket="$run_dir/ccs-elevated-$(random_hex 16).sock"
    helper_log="$space/helper-staged.log"
    sudo -n env -u SUDO_UID CCS_ELEVATED_UID="$other_uid" \
        "$root_stage/cleancodeshit" elevated-delete \
        --manifest "$scenario_socket" --sha256 "$zero_digest" > "$helper_log" 2>&1 &
    helper_pid=$!
    run_scenario launched-for-other-user "$disposable_user" "$disposable_uid" "$disposable_home"
    helper_status=0
    wait "$helper_pid" || helper_status=$?
    cat "$helper_log"
    test "$helper_status" -ne 0
    grep -F 'the connecting user is not the user the launcher started the helper for' "$helper_log" > /dev/null ||
        fail 'the staged helper did not refuse a user it was not started for'
    scenario_socket=''
    sudo -n rm -f "$root_stage/cleancodeshit"
    sudo -n rmdir "$root_stage"
    root_stage=''
    assert_payload "$cache/top.bin"
    assert_payload "$cache/pkg/data.tgz"
fi

if [[ $failed -ne 0 ]]; then
    echo 'One or more Unix elevation scenarios failed.' >&2
    exit 1
fi
echo 'Unix elevation fixtures passed.'
