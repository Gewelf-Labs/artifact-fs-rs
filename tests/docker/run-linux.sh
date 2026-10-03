#!/bin/sh
set -eu

mode=${1:-reference}
e2e_pattern='^(TestE2E|TestE2EAsync.*|TestE2EFilesystem.*|TestE2EGit.*|TestE2EVerifiedSource)$'
work_root=$(mktemp -d /tmp/artifact-fs-m0.XXXXXX)
home_dir="$work_root/home"
mkdir -p "$home_dir" "$work_root/state" "$work_root/tmp"
export HOME="$home_dir"
export GIT_CONFIG_GLOBAL="$home_dir/.gitconfig"
export GIT_CONFIG_NOSYSTEM=1
export GIT_TERMINAL_PROMPT=0
export ARTIFACT_FS_ROOT="$work_root/state"
export TMPDIR="$work_root/tmp"
unset AFS_E2E_REPO || true

cleanup() {
    # E2E cleanup normally unmounts each owned mount before returning. This
    # final check ensures the runner does not report success with a leftover
    # mount under its private test root.
    if mount | grep -F "$work_root" >/dev/null 2>&1; then
        echo "owned FUSE mount remains under $work_root" >&2
        mount | grep -F "$work_root" >&2 || true
        exit 1
    fi
}
trap cleanup EXIT HUP INT TERM

run_logged() {
    label=$1
    shift
    log_file="$work_root/${label}.log"
    echo "+ $*"
    if ! "$@" >"$log_file" 2>&1; then
        cat "$log_file"
        return 1
    fi
    cat "$log_file"
}

required_go_test() {
    label=$1
    pattern=$2
    timeout=$3
    log_file="$work_root/${label}.log"
    echo "+ go test -count=1 -run $pattern -timeout $timeout -v ."
    if ! go test -count=1 -run "$pattern" -timeout "$timeout" -v . >"$log_file" 2>&1; then
        cat "$log_file"
        return 1
    fi
    cat "$log_file"
    if grep -E '^--- SKIP:' "$log_file" >/dev/null; then
        echo "required mounted tests skipped in $label" >&2
        return 1
    fi
    if ! grep -E '^--- PASS: Test' "$log_file" >/dev/null; then
        echo "no required Go tests ran in $label" >&2
        return 1
    fi
}

case "$mode" in
    reference)
        test -c /dev/fuse || { echo "/dev/fuse is unavailable in the Linux test container" >&2; exit 1; }
        baseline_status=0
        if ! run_logged reference-build go build ./cmd/artifact-fs; then baseline_status=1; fi
        if ! run_logged reference-vet go vet ./...; then baseline_status=1; fi
        if ! run_logged reference-unit go test ./...; then baseline_status=1; fi
        export AFS_RUN_E2E_TESTS=1
        if ! required_go_test reference-mount-smoke '^TestFUSEMountSmoke$' 2m; then baseline_status=1; fi
        if ! required_go_test reference-e2e "$e2e_pattern" 20m; then baseline_status=1; fi
        exit "$baseline_status"
        ;;
    rust)
        test -c /dev/fuse || { echo "/dev/fuse is unavailable in the Linux test container" >&2; exit 1; }
        cargo test --locked --workspace -- --nocapture
        ;;
    acceptance)
        test -c /dev/fuse || { echo "/dev/fuse is unavailable in the Linux test container" >&2; exit 1; }
        baseline_status=0
        if ! run_logged reference-build go build ./cmd/artifact-fs; then baseline_status=1; fi
        if ! run_logged reference-vet go vet ./...; then baseline_status=1; fi
        if ! run_logged reference-unit go test ./...; then baseline_status=1; fi
        export AFS_RUN_E2E_TESTS=1
        if ! required_go_test reference-mount-smoke '^TestFUSEMountSmoke$' 2m; then baseline_status=1; fi
        if ! required_go_test reference-e2e "$e2e_pattern" 20m; then baseline_status=1; fi
        if ! cargo test --locked --workspace -- --nocapture; then baseline_status=1; fi
        exit "$baseline_status"
        ;;
    *)
        echo "usage: $0 {reference|rust|acceptance}" >&2
        exit 2
        ;;
esac
