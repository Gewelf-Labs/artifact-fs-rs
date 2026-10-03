# Linux FUSE validation in Docker

**Status:** The M0 image and runner are implemented and exercised in Docker Desktop's Linux VM. See [`compatibility-results.md`](../../../migration/compatibility-results.md) for the current run record. This document applies to every individual plan that calls for Linux mounted integration.

## Environment contract

- Use a Linux Docker engine (including Docker Desktop's Linux VM when developing on Windows). The engine host/VM must expose a working `/dev/fuse`; installing a userspace package inside the image alone cannot provide the kernel device.
- Start the dedicated test container with `--device /dev/fuse --cap-add SYS_ADMIN`. This matches Docker's documented FUSE setup and the repository's current example. Do not default to `--privileged`.
- If the engine host uses AppArmor and its profile blocks mounting, use a FUSE-specific profile, or the repository-documented `--security-opt apparmor:unconfined` for this isolated test container. Treat a mount denial as an environment failure, not a successful skipped test.
- Build and run all binaries for Linux inside the test environment. Go stays installed for the reference implementation and retained E2E harness. Rust toolchain/dependency versions must be pinned when selected; this phase does not choose unverified versions.
- The proposed image needs Go compatible with `go.mod` (currently 1.26), Rust/Cargo, Git, `/bin/sh`, `fuse3`, C compiler/linker tools, `pkg-config`, CA certificates, and the headers required by the selected FUSE/SQLite bindings (for example `libfuse3-dev` if linking libfuse3). Keep real fixture Git available at `/usr/bin/git` where existing wrapper tests assume it.
- Copy the source into the image or a Linux-backed work volume. Keep temporary bare remotes, working trees, SQLite/WAL files, blob caches, and FUSE mountpoints on the container's Linux filesystem. Do not place mounted test state on a Windows-host bind mount. Use fresh state per case; reuse it only for a deliberate restart/migration case.
- The daemon, Git workloads, assertions, and unmount cleanup run inside the same container/mount namespace. No host mount propagation is needed to test this arrangement.
- Use local bare Git remotes by default. Leave `AFS_E2E_REPO` unset unless a test explicitly requires a real remote. Network-dependent performance tests remain opt-in.
- Run with a container-local home/Git config so `safe.directory` setup and credential fixtures cannot modify the developer's host configuration. Do not mount host credentials for local fixtures.

## Test-image commands

Build the image from the repository root. The Dockerfile entrypoint is the test runner; pass its mode (`reference`, `rust`, or `acceptance`) as the container command. The repository is copied into the image, and test state and fixtures stay on the container's Linux filesystem.

```sh
docker build -f tests/docker/Dockerfile.linux-fuse -t artifact-fs-rust-test .
docker run --rm --init --cap-add SYS_ADMIN --device /dev/fuse \
  artifact-fs-rust-test reference
```

Reference mode runs the Go build, vet, package tests, mount smoke, and functional E2E baseline. The smoke and E2E cases validate the **Go** implementation. Existing root tests construct Go services directly. They cannot validate Rust merely because a Rust executable is present in the image. Rust mode runs `cargo test --locked --workspace`, including production-module tests and mounted compatibility probes; acceptance mode runs both.

For each per-file plan's `cargo test ...` command, run it as the command of this same image. Unit tests that do not mount FUSE do not need extra mount privileges; mounted tests do. The selected filters and Rust modules will only exist after implementation.

## Reference and replacement acceptance

1. Preflight `test -c /dev/fuse`, then require the mount smoke test to actually execute and pass. Capture output or structured test events and reject required-test skips. A zero exit status accompanied by FUSE skips is insufficient.
2. Establish the Go baseline in the image, in repository order: `go build ./cmd/artifact-fs`, `go vet ./...`, `go test ./...`; retain targeted `go test -race` runs for the reference concurrency-sensitive packages.
3. Run existing functional mounted Go tests with `AFS_RUN_E2E_TESTS=1`, `-count=1`, and bounded timeouts (current CI gives the functional `^TestE2E` group 20 minutes). Root performance tests remain separately opt-in.
4. Adapt root E2E setup to launch a selectable executable, provisionally using `AFS_TEST_BINARY=/work/target/debug/artifact-fs`. That environment variable is a **proposed harness interface**, not currently implemented. Preserve `PATH`, test-wrapper environment, `ARTIFACT_FS_ROOT`, and the separate daemon mount root. Replace direct Go status/prepare/restart calls with CLI/process operations. Cover every duplicated setup helper, not just one constructor.
5. Run the same retained assertions against the Go executable and Rust executable with separate fresh roots. The Go tests must not silently call Go internals when Rust is selected. Record actual test counts and executable identity.
6. Run ported Rust unit/adapter tests inside Linux Docker, with meaningful concurrency stress tests. Go `-race` does not inspect Rust; select target-native concurrency checking during the boundary review. Do not claim Rust compilation proves absence of deadlocks, starvation, or lifecycle bugs.
7. Run explicit restart and cross-version persistence cases on copied fixtures: Go creates state, exits cleanly, Rust opens and preserves it. Test reverse compatibility only if chosen as a supported contract. Crash-recovery behavior needs dedicated cases and is not proved by graceful restart alone.
8. On success and failure, stop the daemon, reap owned child processes, unmount its mountpoints, and verify no live test mount remains. Bound cleanup to the test's own paths/processes. Container teardown is a final containment measure, not a substitute for shutdown assertions.

## Platform and benchmark limits

Docker Linux tests validate Linux FUSE, even when Docker Desktop runs on macOS or Windows. They do not validate the macFUSE adapter or promise native Windows filesystem support. Keep native macOS cases on a macFUSE-equipped runner.

Benchmark Go and Rust in the same Linux environment with the same fixtures and explicit cold/warm cache conditions. Include child Git processes in resource accounting. Avoid interpreting Windows bind-mount overhead or a different cache state as a language performance difference. Internal Go benchmarks require porting or equivalent executable workloads before they can compare Rust.

## Sources

- Repository [container example](../../../../examples/README.md), [Linux E2E setup](../../../../e2e_setup_linux_test.go), and [current CI](../../../../.github/workflows/build-test.yml).
- [Docker: FUSE requires both capability and device access](https://docs.docker.com/engine/containers/run/).
- [Docker: AppArmor profiles](https://docs.docker.com/engine/security/apparmor/).
- [Docker Desktop WSL 2 filesystem guidance](https://docs.docker.com/desktop/features/wsl/best-practices/).

The M0 run verified engine connectivity, `/dev/fuse`, image build, and Linux probe mounts in Docker Desktop. Go build, vet, package tests, and mount smoke passed. Two functional Go E2E cases reproducibly fail there; do not treat the baseline as clean. See the run record and compare against native Linux before assigning cause.
