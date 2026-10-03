# internal/fusefs/ready_gate.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M5](../milestones/m5.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Preserve the retryable readiness state machine used to keep async-prepared repositories unavailable until ready and to surface preparation failures.
**Architecture:** Provisional `src/fusefs/ready_gate.rs` contains `ReadyGate` and `ErrRepoNotReady`. Implement one mutex-protected state plus a replaceable notification primitive; choose the concrete async/sync primitive only after reconciling FUSE callback execution in phase 2.
**Tech Stack:** Rust standard library synchronization and cancellation-aware wait support selected by crate runtime, if any.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

`internal/fusefs/ready_gate.go` (115 lines; SHA `83938d7bc4d8424acfa5cfe0b92c9b6b73a19e53a7c9c9aa2635ff5a6bbebf84`). Proposed `src/fusefs/ready_gate.rs`; tests remain in their separate plan. No build condition, benchmarks, or OS-specific code.

## Source anchors

Inventory declaration anchors (source-relative line numbers): NewReadyGate L19; Wait L28; Reset L62; MarkReady L77; MarkFailed L94.

## Behavioral contract and source coverage

| Symbol | Responsibility |
|---|---|
| `ErrRepoNotReady` | Stable sentinel returned if a notification wakes without ready or failure state; failure stores normally return their original error. |
| `ReadyGate` | Mutex-protected `ready`, optional error, current completion signal, and closed flag. A nil Go receiver is treated as no gate (Rust can express optional reference at call boundary). |
| `NewReadyGate` | Start closed/ready when requested, otherwise waitable; ready construction signals current waiters. |
| `Wait` | Return immediately for ready or stored failure. Otherwise wait for notification or context cancellation, then re-check state under lock. Return cancellation error on context cancellation; on notification return success if ready, stored error if failed, else not-ready sentinel. |
| `Reset` | No-op for pending state; otherwise clear ready/error and replace notification with a fresh open signal so prior waiters cannot consume a later attempt's signal. |
| `MarkReady` | Idempotent if already ready; set ready, clear prior failure, and notify once. This can recover from failure without an explicit reset. |
| `MarkFailed` | Nil error maps to not-ready sentinel. Existing error is replaceable by a later failure; ready state ignores failure; otherwise store error and notify once. |

The Go `closed` bit prevents double-closing a channel. In Rust, encode notification generation/state so repeated `MarkReady` / `MarkFailed` cannot panic and `Reset` wakes no stale waiter incorrectly. Failure errors are preserved for callers, while the Unix adapter translates any gate error to EIO.

## Dependencies and interfaces

Concrete local API proposal: `ReadyGate::new(ready: bool) -> ReadyGate`; `wait(&self, ctx: &crate::context::OperationContext) -> Result<(), crate::error::FsError>`; `reset(&self)`; `mark_ready(&self)`; `mark_failed(&self, err: crate::error::FsError)`. `OperationContext` and `FsError` are proposed shared crate types owned by common context/error modules, not existing canonical model contracts; phase 2 must reconcile them with daemon lifecycle. The gate owns a mutex-protected state and generation-scoped notification. No new trait is required. Consumer `gated_fs.rs` waits on this state before selected FUSE operations; daemon prepare retry code resets/marks the gate (inspect those callers during implementation).

## Ownership, concurrency, and errors

Store failure as an owned error value suitable for repeated waits; keep state transitions atomic under one mutex. Wait must not hold the mutex while blocking. On wake, reacquire and inspect current state because reset and a subsequent attempt may race. Cancellation is returned only when cancellation wins before a state notification; match the source select semantics as closely as the chosen primitive allows. Do not poison or permanently consume the signal on wait. Nil-gate no-op behavior is a constructor/wrapper concern in Rust.

## Implementation steps

- [ ] Define state and generation-scoped notification; implement ready/pending construction and wait with cancellation.
- [ ] Implement reset, ready, and failure transitions; ensure notification happens at most once per attempt and reset creates a new attempt.
- [ ] Port all cases in `internal-fusefs-ready_gate_test.go.md`, including failure recovery through both reset and direct mark-ready.
- [ ] Validate with provisional `cargo test fusefs::ready_gate`; include repeated concurrent waiters and cancellation-before-ready assertion.
- [ ] Integration-check gated callback behavior: a failed gate remains retryable and a later successful preparation allows callbacks through.

## Validation and acceptance

Go reference: `go test ./internal/fusefs -run TestReadyGate`; Rust command provisional. Review Focus: failure then direct `MarkReady` must clear failure; reset must reopen notification without double-close; canceled wait must not alter gate state. Existing tests are timing-based (20 ms and 1 second), so Rust tests should use barriers/channels for deterministic state assertions where possible.

## Boundary questions for phase 2

Choose sync versus async waiting based on FUSE callback runtime and daemon prepare integration; choose a cancellation token shape shared with daemon. Confirm retained gate errors carry source details internally while the FUSE adapter deliberately maps them to EIO.
