# internal/daemon/status_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M6](../milestones/m6.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Port source-status, persisted-status, hook protocol, and runtime shutdown assertions for daemon behavior.
**Architecture:** Colocated pure unit tests plus temp-store integration tests; mount lifecycle uses an injected fake mounted filesystem, not Go internals.
**Tech Stack:** Rust test framework, temp directories, local SQLite/Git where required, captured writers.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, `internal/daemon/status_test.go`.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source `internal/daemon/status_test.go` (293 lines). Proposed tests `src/daemon/status_tests.rs` and `tests/daemon_status.rs`. Retain semantics, not Go harness. Database-backed tests use temporary state paths; writer/runtime tests use local fakes.

## Behavioral contract and source coverage

| Inventory declaration | Required Rust test behavior |
|---|---|
| `TestVerifiedSourceStatusAndRefreshPolicy` (20) | `apply_source_status` reports configured source ref/required commit, verified acquisition, refresh-disabled; acquisition remains historical even if current HEAD differs. `FetchNow` rejects refresh with disabled message. |
| `TestRequiredCommitIgnoresHEADWatcher` (62) | On required-commit runtime, HEAD callback leaves fixed current OID and snapshot generation unchanged. |
| `TestPersistedVerifiedStatusDoesNotCountAcquisitionAsRefresh` (75) | A `FETCH_HEAD` timestamp older than acquisition receipt leaves fetch time zero/result never; a later timestamp counts as `ok` refresh. |
| `TestReadPersistedStatusIncludesHydrationStats` (115) | Count 40-hex and 64-hex regular cache files only (2 files, 8 bytes); ignore partial cache artifact; no fetch yields `never` and zero time. |
| `shortWriter.Write` (156) | Fake returns one byte short for nonempty input; used to test error conversion. |
| `TestWriteHookFieldRejectsShortWrite` (162) | `write_hook_field` returns `io::ErrorKind::WriteZero` equivalent / short-write error when token bytes are short. |
| `blockingMountedFS.Join` (175), `blockingMountedFS.Unmount` (184) | Fake join publishes its context then waits on release or cancellation; unmount returns configured error. |
| `TestJoinRuntimeMountIsNotCanceledWithWorkers` (186) | Start join with runtime context, cancel runtime; join context itself remains live, and join completes only after release. |
| `TestStopRuntimeKeepsWorkersAliveWhenUnmountFails` (207) | Unmount error is returned and runtime worker context remains uncanceled, allowing retry. |
| `TestFSMonitorDirtyPathsIncludesChangedPathsAndRenameEndpoints` (223) | Output exactly sorted/deduplicated paths: `new/name.go`, `old/name.go`, `readme-link`, `src/pkg/file.go`; omit root `.` and symlink target, include rename endpoints. |
| `TestFSMonitorHookOutputsDirtyOverlayPaths` (241) | Create file and delete record, run hook; NUL-delimited first token has `artifact-fs:repo:` prefix and fields include both `deleted.txt` and `new/file.txt`. |

## Dependencies and interfaces

Use shared `model::{RepoConfig, RepoRuntimeState, OverlayEntry}` and production daemon API. The mounted filesystem fake should implement the canonical `model`/FUSE interface used by runtime; do not add a subset trait solely for tests. Test persisted status with actual temporary snapshot/overlay stores and cache paths.

## Ownership, concurrency, and errors

Blocking fake uses channels and deterministic release; always release in cleanup to avoid hung tests. Use a short bounded wait only to assert cancellation does not propagate. Tests that use `FetchNow` need initialized registry, but disabled refresh should reject before invoking remote Git. Temporary cache files are owned by each case. Preserve NUL bytes exactly in hook output.

## Implementation steps

- [ ] Port source and persisted status assertions, including timestamp ordering and cache name/regular-file filtering.
- [ ] Port short writer and `blockingMountedFS`; test NUL field short-write and non-canceled mount join.
- [ ] Port stop-on-unmount-error case and assert cancellation state remains live.
- [ ] Port dirty path and actual hook integration cases, asserting order, rename endpoints, deletion row, and NUL protocol.
- [ ] Future narrow validation: run daemon status test target; Linux FUSE mount tests use shared [Linux Docker guide](../linux-fuse-docker.md), with native macFUSE run separately.

## Validation and acceptance

Go reference: `go test ./internal/daemon -run 'TestVerifiedSourceStatusAndRefreshPolicy|TestRequiredCommitIgnoresHEADWatcher|TestPersistedVerifiedStatusDoesNotCountAcquisitionAsRefresh|TestReadPersistedStatusIncludesHydrationStats|TestWriteHookFieldRejectsShortWrite|TestJoinRuntimeMountIsNotCanceledWithWorkers|TestStopRuntimeKeepsWorkersAliveWhenUnmountFails|TestFSMonitor'`. Rust acceptance is the eleven inventoried declarations, including helper behavior. Review focus: verified acquisition is not remote refresh; status only counts object-ID regular files; mount join is not tied to worker cancellation; stop failure leaves runtime live; fsmonitor excludes symlink target but includes rename source/destination. Future command: `cargo test daemon::status`.

## Boundary questions for phase 2

Clarify whether persisted status reconstruction belongs in daemon or status service, and whether test fake implements the concrete mounted filesystem contract or a shared canonical interface.
