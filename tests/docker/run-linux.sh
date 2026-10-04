#!/bin/sh
set -eu

mode=${1:-reference}
# Discover all retained E2E tests; the event checker excludes only the opt-in benchmark.
e2e_pattern='^TestE2E'
work_root=$(mktemp -d /tmp/artifact-fs-m0.XXXXXX)
artifact_dir=${AFS_TEST_ARTIFACT_DIR:-$work_root/artifacts}
mkdir -p "$artifact_dir"
export AFS_TEST_ARTIFACT_DIR="$artifact_dir"
{
    uname -a
    rustc --version
    cargo --version
    go version
    git --version
    id
} >"$artifact_dir/environment.txt"
{
    find src internal cmd tests benches -type f -print0
    find . -maxdepth 1 -type f \( -name '*.go' -o -name 'Cargo*' -o -name 'go.*' -o -name 'rust-toolchain.toml' \) -print0
} | sort -z | xargs -0 sha256sum >"$artifact_dir/source-sha256.txt"
home_dir="$work_root/home"
mkdir -p "$home_dir" "$work_root/state" "$work_root/tmp"
export HOME="$home_dir"
export GIT_CONFIG_GLOBAL="$home_dir/.gitconfig"
export GIT_CONFIG_NOSYSTEM=1
export GIT_TERMINAL_PROMPT=0
git config --global user.name "ArtifactFS E2E"
git config --global user.email "artifact-fs-e2e@example.invalid"
export ARTIFACT_FS_ROOT="$work_root/state"
export TMPDIR="$work_root/tmp"
unset AFS_E2E_REPO || true

cleanup() {
    # Export command logs, test inventory and JSON events even after a failure.
    for evidence in "$work_root"/*.log "$work_root"/*.json "$work_root"/*.list; do
        if test -f "$evidence"; then cp "$evidence" "$artifact_dir/"; fi
    done
    cat /proc/self/mountinfo >"$artifact_dir/final-mountinfo.txt"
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

run_logged() (
    label=$1
    shift
    log_file="$work_root/${label}.log"
    echo "+ $*"
    if ! "$@" >"$log_file" 2>&1; then
        cat "$log_file"
        return 1
    fi
    cat "$log_file"
)

required_go_test() (
    label=$1
    discovery_pattern=$2
    timeout=$3
    log_file="$work_root/${label}.log"
    list_file="$work_root/${label}.list"
    events_file="$work_root/${label}.json"
    event_checker="$work_root/check-go-events"
    if ! test -x "$event_checker"; then
        if ! go build -o "$event_checker" ./tests/docker/check-go-events; then return 1; fi
    fi
    # Discover before executing, then require every discovered test to finish.
    # The exact regex includes new scenarios such as SelectedBinaryCleanup.
    if ! go test -list "$discovery_pattern" . >"$list_file" 2>"$log_file"; then
        cat "$list_file" "$log_file"
        return 1
    fi
    if ! required_pattern=$("$event_checker" -list "$list_file" -pattern); then return 1; fi
    echo "+ go test -count=1 -run $required_pattern -timeout $timeout -json ."
    required_status=0
    if ! go test -count=1 -run "$required_pattern" -timeout "$timeout" -json . >"$events_file" 2>"$log_file"; then
        required_status=1
    fi
    cat "$log_file"
    # Validate even failed runs so missing tests, nested skips, and incomplete
    # event streams are visible alongside the original assertion failures.
    if ! "$event_checker" -list "$list_file" -events "$events_file"; then required_status=1; fi
    return "$required_status"
)

selected_go_e2e() {
    selected_label=$1
    selected_binary=$2
    echo "selected E2E binary ($selected_label): $selected_binary"
    if ! test -x "$selected_binary"; then
        echo "selected E2E binary is not executable: $selected_binary" >&2
        return 1
    fi
    export AFS_RUN_E2E_TESTS=1
    export AFS_TEST_BINARY="$selected_binary"
    export AFS_TEST_BACKEND="$selected_label"
    backend_status=0
    if ! required_go_test "$selected_label-mount-smoke" '^TestFUSEMountSmoke$' 2m; then backend_status=1; fi
    if ! required_go_test "$selected_label-e2e" "$e2e_pattern" 20m; then backend_status=1; fi
    unset AFS_TEST_BINARY
    unset AFS_TEST_BACKEND
    return "$backend_status"
}

case "$mode" in
    checks)
        test -c /dev/fuse || { echo "/dev/fuse unavailable" >&2; exit 1; }
        checks_status=0
        if ! run_logged checks-go-build go build ./cmd/artifact-fs; then checks_status=1; fi
        if ! run_logged checks-go-vet go vet ./...; then checks_status=1; fi
        if ! run_logged checks-go-unit go test ./...; then checks_status=1; fi
        if ! run_logged checks-go-modernize go run golang.org/x/tools/go/analysis/passes/modernize/cmd/modernize@latest ./...; then checks_status=1; fi
        if ! run_logged checks-go-race go test -race ./internal/gitstore ./internal/daemon ./internal/fusefs ./internal/overlay; then checks_status=1; fi
        if ! run_logged checks-format cargo fmt --all -- --check; then checks_status=1; fi
        if ! run_logged checks-clippy cargo clippy --locked --workspace --all-targets -- -D warnings; then checks_status=1; fi
        if ! run_logged checks-benches cargo check --locked --workspace --benches; then checks_status=1; fi
        if ! run_logged checks-crosswalk go run ./tests/crosswalk -json "$artifact_dir/crosswalk-report.json"; then checks_status=1; fi
        if ! run_logged checks-rust cargo test --locked --workspace -- --nocapture --test-threads=1; then checks_status=1; fi
        exit "$checks_status"
        ;;
    reliability)
        test -c /dev/fuse || { echo "/dev/fuse unavailable" >&2; exit 1; }
        test -n "${AFS_FAULT_DIR:-}" || { echo "AFS_FAULT_DIR must name a private small tmpfs" >&2; exit 1; }
        run_logged reliability go run ./tests/docker/reliability
        ;;
    stress|benchmark)
        test -c /dev/fuse || { echo "/dev/fuse unavailable" >&2; exit 1; }
        comparison_status=0
        go_binary="$work_root/artifact-fs-go"
        rust_binary="$work_root/artifact-fs-rust"
        if ! run_logged comparison-go-build go build -o "$go_binary" ./cmd/artifact-fs; then comparison_status=1; fi
        if run_logged comparison-rust-build cargo build --locked --release --bin artifact-fs; then
            cp target/release/artifact-fs "$rust_binary"
        else
            comparison_status=1
        fi
        export AFS_RUN_E2E_TESTS=1
        if test "$mode" = benchmark; then
            export AFS_RUN_E2E_BENCH=1
            comparison_pattern='^TestComparisonBenchmark$'
        else
            export AFS_RUN_STRESS=1
            : "${AFS_SEQUENCE_STEPS:=1000}"
            : "${AFS_STRESS_CYCLES:=20}"
            export AFS_SEQUENCE_STEPS AFS_STRESS_CYCLES
            comparison_pattern='^(TestFilesystemStress|TestE2EFilesystemSequences)$'
        fi
        for backend in go rust; do
            export AFS_TEST_BACKEND="$backend"
            export AFS_TEST_BINARY="$work_root/artifact-fs-$backend"
            if test -x "$AFS_TEST_BINARY"; then
                if ! required_go_test "$mode-$backend" "$comparison_pattern" 25m; then comparison_status=1; fi
            else
                comparison_status=1
            fi
        done
        exit "$comparison_status"
        ;;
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
        cargo test --locked --workspace -- --nocapture --test-threads=1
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
        if ! cargo test --locked --workspace -- --nocapture --test-threads=1; then baseline_status=1; fi
        exit "$baseline_status"
        ;;
    selected)
        test -c /dev/fuse || { echo "/dev/fuse is unavailable in the Linux test container" >&2; exit 1; }
        selected_status=0
        go_binary="$work_root/artifact-fs-go"
        rust_binary="$work_root/artifact-fs-rust"
        if ! run_logged selected-go-build go build -o "$go_binary" ./cmd/artifact-fs; then selected_status=1; fi
        if run_logged selected-rust-build cargo build --locked --bin artifact-fs; then
            if ! cp target/debug/artifact-fs "$rust_binary"; then selected_status=1; rust_binary=""; fi
        else
            selected_status=1
            rust_binary=""
        fi
        if test -x "$go_binary"; then
            if ! selected_go_e2e go "$go_binary"; then selected_status=1; fi
        fi
        if test -n "$rust_binary" && test -x "$rust_binary"; then
            if ! selected_go_e2e rust "$rust_binary"; then selected_status=1; fi
        fi
        if test -x "$go_binary" && test -n "$rust_binary" && test -x "$rust_binary"; then
            export AFS_RUN_INTERCHANGE=1 AFS_RUN_E2E_TESTS=1
            export AFS_TEST_GO_BINARY="$go_binary" AFS_TEST_RUST_BINARY="$rust_binary"
            if ! required_go_test interchange '^TestCrossImplementationRestart$' 5m; then selected_status=1; fi
        fi
        exit "$selected_status"
        ;;
    *)
        echo "usage: $0 {checks|selected|reliability|stress|benchmark|reference|rust|acceptance}" >&2
        exit 2
        ;;
esac
