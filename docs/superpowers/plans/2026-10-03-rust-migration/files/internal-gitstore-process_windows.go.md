# internal/gitstore/process_windows.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M3](../milestones/m3.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Preserve the existing Windows Git process helper behavior as a scoped platform adapter.
**Architecture:** Provisional `gitstore/process/windows.rs`, paired with the shared process runner and Unix adapter.
**Tech Stack:** Rust standard process APIs; exact Windows termination API remains unverified and for phase 2.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source `internal/gitstore/process_windows.go` (17 lines, inventory SHA-256 `18e73e3f0d309c502c69907911e6ce986738abf6eec6127595ec71c3cc55e5f7`). Go build-tag `windows`; proposed destination `src/gitstore/process/windows.rs`, compiled only for Windows. This helper does not imply Windows filesystem/FUSE support.

## Behavioral contract and source coverage

| Source symbol | Lines | Responsibility |
|---|---:|---|
| `configureCommandProcessGroup` | 10-11 | Deliberate no-op: do not set a process group on Windows. |
| `killCommandProcessGroup` | 12-16 | Nil/unstarted child returns `os.ErrProcessDone`; otherwise call `Process.Kill`, preserving its result/error. This kills the direct process only in this source. |

## Dependencies and interfaces

Satisfy the common process helper signatures proposed in `internal-gitstore-process_unix.go.md`; use only the platform-specific behavior actually available. Consumer is the Git command runner/cat-file lifecycle in `gitstore.go`. Do not promise descendant process-tree termination beyond the current Go behavior.

## Ownership, concurrency, and errors

Call setup before spawning. The caller owns wait/reap and cancellation policy. Propagate kill errors, including the platform's already-exited result; do not invent Unix process-group semantics.

## Implementation steps

- [ ] Port the Windows no-op setup and direct-child kill, guarded by Windows cfg.
- [ ] Add a Windows-target compile check for both helper signatures and common runner wiring.
- [ ] Validate cancellation of a direct Git child and confirm a nil/unstarted child is harmless.
- [ ] Document the bounded contract in the shared runner: direct child termination on this target; separate from any Windows filesystem support claim.

## Validation and acceptance

Source reference: `go test ./internal/gitstore` on Windows for build coverage; Unix-only process tests do not apply. Future Rust: `cargo check --target x86_64-pc-windows-msvc` after target/toolchain availability is established. **Review Focus:** implementation must not imply it kills descendants when source only kills the direct process.

## Boundary questions for phase 2

Reconcile helper signature and Windows behavior with the Unix process module and shared cancellation contract.
