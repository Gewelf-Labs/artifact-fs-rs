# internal/fusefs/gated_fs_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M5](../milestones/m5.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Verify the gated FUSE adapter neither delegates before readiness nor hides preparation errors from the kernel, while delegating after success.
**Architecture:** Provisional platform-specific unit test `src/fusefs/gated_fs_tests.rs`, compiled only where the gated adapter exists. Use a recording implementation of the canonical FUSE filesystem contract.
**Tech Stack:** Rust test harness, atomic call counter and bounded synchronization.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

`internal/fusefs/gated_fs_test.go` (68 lines; SHA `0f0d94eb4486a1ee5c8194272ad89135c384911170c91a4c90b3943f5c4f2e73`), build tag `!windows`, proposed `src/fusefs/gated_fs_tests.rs` with matching cfg. No mount needed.

## Source anchors

Inventory declaration anchors (source-relative line numbers): LookUpInode L22; TestGatedFileSystemBlocksUntilReady L27; TestGatedFileSystemFailedGateReturnsEIO L55.

## Behavioral contract and source coverage

Helper `recordingFS` embeds the not-implemented default adapter and atomically counts `LookUpInode`; its `LookUpInode` method increments exactly once and succeeds. In Rust, provide a canonical test implementation that records equivalent invocation count.

| Test | Required assertions |
|---|---|
| `TestGatedFileSystemBlocksUntilReady` | Spawn lookup on pending gate; it does not return within 20 ms and inner lookup count remains 0; after `MarkReady`, it succeeds and count is exactly 1. Keep a bounded timeout for completion. |
| `TestGatedFileSystemFailedGateReturnsEIO` | Fail gate with `clone failed`; lookup returns EIO and inner lookup count remains 0. |

## Dependencies and interfaces

Use real `ReadyGate` and `NewGatedFileSystem` wrapper with only a recording canonical filesystem fake. Assert adapter errno category (EIO), not the internal gate error text. This file has no other test helper functions.

## Ownership, concurrency, and errors

Join the pending callback worker and ensure readiness always releases it. Rust test should coordinate entry into wait before checking no delegation; bounded wait prevents a deadlock from hanging the suite. Atomic counter is needed because callback runs on another thread. Tests are non-mounted and do not validate actual Linux/macOS kernel transport.

## Implementation steps

- [ ] Port recording filesystem counter for `LookUpInode`.
- [ ] Port pending-to-ready block/delegate assertions.
- [ ] Port failed-gate EIO/no-delegate assertions.
- [ ] Run provisional target-filtered `cargo test fusefs::gated_fs_tests` on Linux/macOS supported adapter target; ensure unsupported Windows cfg omits this module.
- [ ] Use [Linux FUSE Docker validation](../linux-fuse-docker.md) for later mounted integration; this test does not mount or execute Docker.

## Validation and acceptance

Go reference: `go test ./internal/fusefs -run TestGatedFileSystem`; Rust command provisional. Review Focus: prove the wrapped callback count remains zero until ready and on failure; EIO is returned before delegation. The source uses a 20 ms early-return window and 1 second completion timeout. No tests are claimed as run.

## Boundary questions for phase 2

Confirm FUSE test adapter can instantiate an in-process recording filesystem and that platform cfg matches production `gated_fs.rs`.
