# Rust migration file ownership

Ownership means one accountable implementation role, not a named human or a currently running agent. Each source has one primary milestone; later integration checks do not transfer ownership. The current task creates plans only.

## Rules

- The owner of a production module owns its colocated tests, including ports from multiple Go files.
- Other contributors request interface/file changes from the owner; they do not concurrently patch owned files or revert others' work.
- Integration alone edits `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `src/lib.rs`, root test harnesses and CI. Subsystem owners send exact dependency/module requests. Nested module declarations belong to their subsystem owner.
- Canonical model records, errors and traits belong to Contracts. Consumer requests go through Contracts and update all affected callers/tests together. No local subset interfaces.
- Git owns `src/test_support/git_fixture.rs`; consumers reuse it under `cfg(test)`. Integration owns the test-support module declaration in `src/lib.rs`. Filesystem owns its full-trait fake stores; hydration owns its full GitStore fake. Do not create a general mocking framework.
- Explicit lifecycle `close/stop/join` semantics remain in their source-owning modules; test fixture convenience cannot override shutdown behavior.
- The Rust canonical repository ID spelling is `model::RepoId` (mapping Go RepoID). Per-file alternative spellings yield to that contract.
- The original Go source files are read-only reference during the port except root harness files explicitly assigned to Integration.
- Destination paths below supersede tentative physical layouts in phase 1. Splitting a module later requires recording the new path under the same owner and updating its plan references.

## All 45 source files

| Source plan | Accountable owner | Primary milestone | Rust destination responsibility |
|---|---|---|---|
| [internal/auth/redact_test.go](files/internal-auth-redact_test.go.md) | Contracts | [M1](milestones/m1.md) | Colocated tests in src/auth.rs (matching source subject) |
| [internal/auth/redact.go](files/internal-auth-redact.go.md) | Contracts | [M1](milestones/m1.md) | src/auth.rs |
| [internal/cli/cli_test.go](files/internal-cli-cli_test.go.md) | Lifecycle | [M6](milestones/m6.md) | Colocated tests in src/cli.rs (matching source subject) |
| [internal/cli/cli.go](files/internal-cli-cli.go.md) | Lifecycle | [M6](milestones/m6.md) | src/cli.rs |
| [internal/daemon/async_test.go](files/internal-daemon-async_test.go.md) | Lifecycle | [M6](milestones/m6.md) | Colocated tests in src/daemon/service.rs; src/daemon/size_update_batcher.rs; mount-check modules (matching source subject) |
| [internal/daemon/daemon.go](files/internal-daemon-daemon.go.md) | Lifecycle | [M6](milestones/m6.md) | src/daemon/service.rs; src/daemon/size_update_batcher.rs; mount-check modules |
| [internal/daemon/mount_check_darwin.go](files/internal-daemon-mount_check_darwin.go.md) | Lifecycle | [M6](milestones/m6.md) | src/daemon/mount_check_darwin.rs |
| [internal/daemon/mount_check_linux.go](files/internal-daemon-mount_check_linux.go.md) | Lifecycle | [M6](milestones/m6.md) | src/daemon/mount_check_linux.rs |
| [internal/daemon/status_test.go](files/internal-daemon-status_test.go.md) | Lifecycle | [M6](milestones/m6.md) | Colocated tests in src/daemon/service.rs; src/daemon/size_update_batcher.rs; mount-check modules (matching source subject) |
| [internal/fusefs/fuse_darwin.go](files/internal-fusefs-fuse_darwin.go.md) | Filesystem | [M5](milestones/m5.md) | src/fusefs/platform_darwin.rs |
| [internal/fusefs/fuse_linux.go](files/internal-fusefs-fuse_linux.go.md) | Filesystem | [M5](milestones/m5.md) | src/fusefs/platform_linux.rs |
| [internal/fusefs/fuse_unix_test.go](files/internal-fusefs-fuse_unix_test.go.md) | Filesystem | [M5](milestones/m5.md) | Colocated tests in src/fusefs/merged.rs; src/fusefs/ops.rs; src/fusefs/ready_gate.rs; src/fusefs/adapter.rs; platform modules (matching source subject) |
| [internal/fusefs/fuse_unix.go](files/internal-fusefs-fuse_unix.go.md) | Filesystem | [M5](milestones/m5.md) | src/fusefs/adapter.rs |
| [internal/fusefs/gated_fs_test.go](files/internal-fusefs-gated_fs_test.go.md) | Filesystem | [M5](milestones/m5.md) | Colocated tests in src/fusefs/merged.rs; src/fusefs/ops.rs; src/fusefs/ready_gate.rs; src/fusefs/adapter.rs; platform modules (matching source subject) |
| [internal/fusefs/gated_fs.go](files/internal-fusefs-gated_fs.go.md) | Filesystem | [M5](milestones/m5.md) | src/fusefs/adapter.rs (folded gate policy) |
| [internal/fusefs/merged_test.go](files/internal-fusefs-merged_test.go.md) | Filesystem | [M5](milestones/m5.md) | Colocated tests in src/fusefs/merged.rs; src/fusefs/ops.rs; src/fusefs/ready_gate.rs; src/fusefs/adapter.rs; platform modules (matching source subject) |
| [internal/fusefs/merged.go](files/internal-fusefs-merged.go.md) | Filesystem | [M5](milestones/m5.md) | src/fusefs/merged.rs |
| [internal/fusefs/ops_test.go](files/internal-fusefs-ops_test.go.md) | Filesystem | [M5](milestones/m5.md) | Colocated tests in src/fusefs/merged.rs; src/fusefs/ops.rs; src/fusefs/ready_gate.rs; src/fusefs/adapter.rs; platform modules (matching source subject) |
| [internal/fusefs/ops.go](files/internal-fusefs-ops.go.md) | Filesystem | [M5](milestones/m5.md) | src/fusefs/ops.rs |
| [internal/fusefs/readsymlink_unix_test.go](files/internal-fusefs-readsymlink_unix_test.go.md) | Filesystem | [M5](milestones/m5.md) | Colocated tests in src/fusefs/merged.rs; src/fusefs/ops.rs; src/fusefs/ready_gate.rs; src/fusefs/adapter.rs; platform modules (matching source subject) |
| [internal/fusefs/ready_gate_test.go](files/internal-fusefs-ready_gate_test.go.md) | Filesystem | [M5](milestones/m5.md) | Colocated tests in src/fusefs/merged.rs; src/fusefs/ops.rs; src/fusefs/ready_gate.rs; src/fusefs/adapter.rs; platform modules (matching source subject) |
| [internal/fusefs/ready_gate.go](files/internal-fusefs-ready_gate.go.md) | Filesystem | [M5](milestones/m5.md) | src/fusefs/ready_gate.rs |
| [internal/gitstore/gitstore_benchmark_test.go](files/internal-gitstore-gitstore_benchmark_test.go.md) | Git | [M3](milestones/m3.md) | benches/gitstore.rs |
| [internal/gitstore/gitstore_test.go](files/internal-gitstore-gitstore_test.go.md) | Git | [M3](milestones/m3.md) | Colocated tests in src/gitstore/mod.rs; src/gitstore/process_unix.rs; src/gitstore/process_windows.rs; benches/gitstore.rs (matching source subject) |
| [internal/gitstore/gitstore.go](files/internal-gitstore-gitstore.go.md) | Git | [M3](milestones/m3.md) | src/gitstore/mod.rs; src/gitstore/process_unix.rs; src/gitstore/process_windows.rs; benches/gitstore.rs |
| [internal/gitstore/process_unix_test.go](files/internal-gitstore-process_unix_test.go.md) | Git | [M3](milestones/m3.md) | Colocated tests in src/gitstore/mod.rs; src/gitstore/process_unix.rs; src/gitstore/process_windows.rs; benches/gitstore.rs (matching source subject) |
| [internal/gitstore/process_unix.go](files/internal-gitstore-process_unix.go.md) | Git | [M3](milestones/m3.md) | src/gitstore/process_unix.rs |
| [internal/gitstore/process_windows.go](files/internal-gitstore-process_windows.go.md) | Git | [M3](milestones/m3.md) | src/gitstore/process_windows.rs |
| [internal/hydrator/hydrator_benchmark_test.go](files/internal-hydrator-hydrator_benchmark_test.go.md) | Hydration | [M4](milestones/m4.md) | benches/hydrator.rs |
| [internal/hydrator/hydrator_test.go](files/internal-hydrator-hydrator_test.go.md) | Hydration | [M4](milestones/m4.md) | Colocated tests in src/hydrator/mod.rs; src/hydrator/inflight.rs; benches/hydrator.rs (matching source subject) |
| [internal/hydrator/hydrator.go](files/internal-hydrator-hydrator.go.md) | Hydration | [M4](milestones/m4.md) | src/hydrator/mod.rs; src/hydrator/inflight.rs; benches/hydrator.rs |
| [internal/hydrator/inflight.go](files/internal-hydrator-inflight.go.md) | Hydration | [M4](milestones/m4.md) | src/hydrator/inflight.rs |
| [internal/logging/logging_test.go](files/internal-logging-logging_test.go.md) | Contracts | [M1](milestones/m1.md) | Colocated tests in src/logging.rs (matching source subject) |
| [internal/logging/logging.go](files/internal-logging-logging.go.md) | Contracts | [M1](milestones/m1.md) | src/logging.rs |
| [internal/meta/sqlite_test.go](files/internal-meta-sqlite_test.go.md) | Persistence | [M2](milestones/m2.md) | Colocated tests in src/meta.rs (matching source subject) |
| [internal/meta/sqlite.go](files/internal-meta-sqlite.go.md) | Persistence | [M2](milestones/m2.md) | src/meta.rs |
| [internal/model/types.go](files/internal-model-types.go.md) | Contracts | [M1](milestones/m1.md) | src/model/mod.rs; src/model/context.rs; src/model/error.rs |
| [internal/overlay/store_test.go](files/internal-overlay-store_test.go.md) | Persistence | [M2](milestones/m2.md) | Colocated tests in src/overlay.rs (matching source subject) |
| [internal/overlay/store.go](files/internal-overlay-store.go.md) | Persistence | [M2](milestones/m2.md) | src/overlay.rs |
| [internal/registry/registry_test.go](files/internal-registry-registry_test.go.md) | Persistence | [M2](milestones/m2.md) | Colocated tests in src/registry.rs (matching source subject) |
| [internal/registry/registry.go](files/internal-registry-registry.go.md) | Persistence | [M2](milestones/m2.md) | src/registry.rs |
| [internal/snapshot/store_test.go](files/internal-snapshot-store_test.go.md) | Persistence | [M2](milestones/m2.md) | Colocated tests in src/snapshot.rs (matching source subject) |
| [internal/snapshot/store.go](files/internal-snapshot-store.go.md) | Persistence | [M2](milestones/m2.md) | src/snapshot.rs |
| [internal/watcher/watcher_test.go](files/internal-watcher-watcher_test.go.md) | Lifecycle | [M6](milestones/m6.md) | Colocated tests in src/watcher.rs (matching source subject) |
| [internal/watcher/watcher.go](files/internal-watcher-watcher.go.md) | Lifecycle | [M6](milestones/m6.md) | src/watcher.rs |

## Integration files outside the internal inventory

| Files | Owner | Milestone/use |
|---|---|---|
| `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `src/lib.rs`, `.gitignore` | Integration | M0 creates; owner accepts later subsystem dependency/module updates; ignore Cargo `/target/` output |
| `tests/probes/Cargo.toml`, `tests/probes/src/lib.rs`, `tests/probes/tests/compatibility.rs` | Integration | M0 isolated binding/persistence/process probes |
| `.dockerignore`, `tests/docker/Dockerfile.linux-fuse`, `tests/docker/run-linux.sh` | Integration | M0 baseline; root Go harness must enter Docker context; M7 parity runner |
| `src/main.rs` | Lifecycle | M6 single binary wiring; maps existing cmd/artifact-fs entrypoint |
| `e2e_test.go`, `e2e_async_test.go`, `e2e_git_test.go`, `e2e_setup_linux_test.go`, `e2e_setup_darwin_test.go` | Integration | M7 selectable executable and mounted parity |
| `e2e_bench_test.go`, `bench_test.go` | Integration | M7 opt-in workload adaptation only where needed |
| `.github/workflows/build-test.yml` | Integration | M7 checks, Docker Linux and native macOS evidence |
| `docs/migration/compatibility-results.md`, `docs/migration/acceptance.md` | Integration | M0 probe evidence and M7 executed test/benchmark mapping |
| `src/test_support/git_fixture.rs` | Git | M3 process fixtures reused by later private tests |
| `src/fusefs/mod.rs`, `src/daemon/mod.rs` and other nested declarations | Owning subsystem | Same milestone as subsystem; no separate scaffolding task |

## Handoffs and parallel work

Contracts freezes the model after M1. Persistence (M2) and Git (M3) can then work in parallel; Hydration (M4) follows Git and can overlap unfinished persistence work. Filesystem (M5) waits for both. Lifecycle (M6) follows assembled filesystem behavior; Integration (M7) owns parity certification, while defects discovered there return to the original owner.

An owner hands off a passing module, exact exported signatures, original-test-to-Rust-test map and remaining platform evidence. A stub or passing mock alone is not a completed dependency. No milestone requires simultaneous ownership of a file.

