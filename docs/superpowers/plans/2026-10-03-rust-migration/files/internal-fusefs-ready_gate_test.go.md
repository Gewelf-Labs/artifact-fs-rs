# internal/fusefs/ready_gate_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M5](../milestones/m5.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Verify readiness blocking, retained preparation errors, and recovery across attempts.
**Architecture:** Provisional unit tests beside `src/fusefs/ready_gate.rs`; use deterministic synchronization for Rust tests where it can preserve source assertions.
**Tech Stack:** Rust test harness and synchronization primitives selected by the gate implementation.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

`internal/fusefs/ready_gate_test.go` (54 lines; SHA `6edb6998e2a3670d8138dddb35ac9eff8ef3ba2924c27d937498d0a344814274`), proposed `src/fusefs/ready_gate_tests.rs`. No OS restriction or external fixture.

## Source anchors

Inventory declaration anchors (source-relative line numbers): TestReadyGateWaitsUntilReady L10; TestReadyGateFailureFailsFastAndCanReset L32; TestReadyGateMarkReadyAfterFailureRecovers L47.

## Behavioral contract and source coverage

| Test | Assertions to port |
|---|---|
| `TestReadyGateWaitsUntilReady` | A waiter on pending gate does not return before readiness; after `MarkReady`, waiter returns success. Source uses a 20 ms negative window and 1 second timeout. Prefer barrier/channel coordination but still prove no early return. |
| `TestReadyGateFailureFailsFastAndCanReset` | `MarkFailed("clone failed")` causes an immediate wait error preserving that message; `Reset` followed by `MarkReady` yields success. |
| `TestReadyGateMarkReadyAfterFailureRecovers` | Calling `MarkReady` directly after failure clears the failed state and a subsequent wait succeeds. |

No helper functions are declared in this source. Tests exercise gate state only; FUSE errno translation belongs to `gated_fs_test.go`.

## Dependencies and interfaces

Tests need only `ReadyGate`, cancellation context/token, and error category/message inspection. Do not create a parallel fake interface for the gate.

## Ownership, concurrency, and errors

Ensure the waiting test joins its worker on all paths and cannot leak a blocked task. Avoid arbitrary sleeps when a two-party barrier can establish that `Wait` began; retain a bounded failure timeout to prevent a hung test. Failure message comparison is required by source; cancellation coverage is a justified addition only if it can be deterministic.

## Implementation steps

- [ ] Port pending-to-ready wait using an explicit start barrier; assert it remains pending before mark-ready, then returns success.
- [ ] Port failed fast path with exact `clone failed` message and reset-to-ready path.
- [ ] Port direct failed-to-ready recovery path.
- [ ] Run provisional `cargo test fusefs::ready_gate_tests` and confirm no waiter task survives a test.
- [ ] Pair with gated filesystem integration: failed gate blocks callback delegation; retry then ready allows delegation.

## Validation and acceptance

Go reference: `go test ./internal/fusefs -run TestReadyGate`; Rust command provisional. Review Focus: error replacement/recovery races and notification reset must not make these tests flaky or allow a previous attempt to report success for a later one. No tests are claimed as run.

## Boundary questions for phase 2

Agree cancellation behavior and the gate's synchronous/asynchronous wait surface with daemon and `gated_fs.rs` plans.
