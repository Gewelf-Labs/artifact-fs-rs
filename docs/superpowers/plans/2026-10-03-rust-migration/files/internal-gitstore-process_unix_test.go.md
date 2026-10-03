# internal/gitstore/process_unix_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M3](../milestones/m3.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Verify Unix Git cancellation closes inherited pipes held by escaped descendants within a bounded time.
**Architecture:** Unix-only integration tests in `src/gitstore/process/unix_tests.rs` or equivalent test module.
**Tech Stack:** Rust test harness, shell fixture, and Unix process APIs; test adapter details remain provisional.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source `internal/gitstore/process_unix_test.go` (128 lines, inventory SHA-256 `578ebbd017296670dfec6d6c9f4026c55eb33ab560e7e867e0c8d1fd00ff6c0a`). Unix build constraint; proposed destination `src/gitstore/process/unix_tests.rs`. Shell/process integration fixture; run only on Unix.

## Behavioral contract and source coverage

| Source symbol | Lines | Rust disposition and concrete assertion |
|---|---:|---|
| `TestRunGitCancellationClosesEscapedDescriptorPipes` | 20-25 | Port: cancel a Git shell process whose escaped child retains descriptors; runner returns within the fixture bound with cancellation. |
| `TestStreamTreeRecordsCancellationClosesEscapedDescriptorPipes` | 27-31 | Port: tree-stream callback path cancels and returns boundedly despite inherited descriptors. |
| `TestBatchResolveSizesCancellationClosesEscapedDescriptorPipes` | 33-43 | Port: batch-check cancellation closes pipe and returns boundedly. |
| `assertEscapedGitCancellationIsBounded` | 45-107 | Test helper: replace Git with a shell that starts this test binary in a new session, wait up to one second for its PID marker, cancel, assert `context.Canceled`, total cancellation under two seconds and measured wait under one second, then kill fixture on cleanup. |
| `TestRunGitEscapedDescriptorHelper` | 109-127 | Helper mode only when environment flag is set: call `setsid`, atomically publish PID marker, then sleep ten seconds while holding inherited descriptors; preserve subprocess-only behavior. |

## Dependencies and interfaces

Exercises `runGitWithEnvCapture`, `streamTreeRecords`, and `batchResolveSizes` in `gitstore.go`, plus Unix process-group helper. Preserve the test helper's subprocess isolation and environment marker contract. Harness implementation is provisional; do not unit-test a mock instead of real OS pipe behavior.

## Ownership, concurrency, and errors

Test owns spawned fixture processes and must reap/terminate them even on assertion failure. Use a strict timeout so regressions cannot hang CI. Unix only. Expected public outcome is canceled/deadline error, with bounded wall time; platform-specific process exit details should not be overspecified.

## Implementation steps

- [ ] Port `TestRunGitEscapedDescriptorHelper` fixture mode and `assertEscapedGitCancellationIsBounded` cleanup/timeout helper.
- [ ] Port `TestRunGitCancellationClosesEscapedDescriptorPipes`; assert bounded return and cancellation classification.
- [ ] Port `TestStreamTreeRecordsCancellationClosesEscapedDescriptorPipes`; assert same for streaming tree reader.
- [ ] Port `TestBatchResolveSizesCancellationClosesEscapedDescriptorPipes`; assert same for batch-check runner.
- [ ] Run the Unix-only test target; verify all subprocesses terminate after success, failure, and timeout.

## Validation and acceptance

Source: `go test ./internal/gitstore -run 'Test(RunGit|StreamTreeRecords|BatchResolveSizes).*'` on Unix. Future Rust command is provisional. These process-only tests may run inside the same Linux test image used for FUSE work; they do not require a mount. **Review Focus:** a child that inherits pipe descriptors must not keep any of the three operations blocked past cancellation.

## Boundary questions for phase 2

Choose a maintainable Rust subprocess-fixture mechanism compatible with the eventual Unix process adapter.
