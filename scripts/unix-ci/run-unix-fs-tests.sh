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
