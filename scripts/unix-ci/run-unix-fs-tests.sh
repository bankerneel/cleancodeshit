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

# Root only creates fixtures. Linux bind mounts and root-owned or immutable
# files that the test user cannot remove are disposed with the hosted VM.
sudo -n install -d -m 0755 "$CCS_UNIX_FIXTURE_HOME/root-owned"
sudo -n install -m 0644 "$space/data" "$CCS_UNIX_FIXTURE_HOME/root-owned/file"

case $(uname -s) in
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
        trap 'hdiutil detach "$CCS_UNIX_FIXTURE_HOME/mounted"' EXIT
        chflags uchg "$CCS_UNIX_FIXTURE_HOME/immutable"
        export CCS_UNIX_IMMUTABLE=1
        ;;
    *)
        echo 'Unsupported Unix fixture platform.' >&2
        exit 1
        ;;
esac

run_fixture() {
    local test_name=$1 output
    if ! output=$(cargo +"${TOOLCHAIN:?}" test --locked -p ccs-core --lib -- \
        --ignored --exact "$test_name" 2>&1); then
        printf '%s\n' "$output"
        return 1
    fi
    printf '%s\n' "$output"
    grep -Fx "test $test_name ... ok" <<< "$output"
}

run_fixture unix_fs::tests::hosted_mount_and_root_owned_fixtures
test "$(cat "$CCS_UNIX_FIXTURE_HOME/root-owned/file")" = data
if [[ $(uname -s) == Darwin ]]; then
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
        trap 'hdiutil detach "$root_mount_cache" || true; hdiutil detach "$bun_cache/mounted" || true; hdiutil detach "$CCS_UNIX_FIXTURE_HOME/mounted" || true' EXIT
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
