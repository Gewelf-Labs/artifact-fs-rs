# internal/gitstore/process_unix.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M3](../milestones/m3.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Keep cancellable Git commands and their descendants within a process group on Unix.
**Architecture:** Provisional `gitstore/process_unix.rs` platform adapter called by the shared Git process runner.
**Tech Stack:** Rust standard process APIs plus a locally verified Unix process-group adapter; exact crate/API remains for phase 2.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source `internal/gitstore/process_unix.go` (25 lines, inventory SHA-256 `97cda01dbc7c715816a4131e01c877a02223f0e70c323bfa5145fda701625e8c`). Build-tagged `!windows`; proposed destination `src/gitstore/process/unix.rs`. This is a production helper, not FUSE support.

## Behavioral contract and source coverage

| Source symbol | Lines | Responsibility |
|---|---:|---|
| `configureCommandProcessGroup` | 11-14 | Set `SysProcAttr.Setpgid=true` before start so the command leads its own group. |
| `killCommandProcessGroup` | 15-24 | Nil/unstarted process returns `os.ErrProcessDone`; otherwise call direct `Process.Kill`, then also signal negative PID with SIGKILL when PID is positive. Return the direct kill result and ignore the group-signal result, matching current code. |

## Dependencies and interfaces

The shared process adapter in `gitstore.go` calls these functions through a platform-neutral interface, provisionally `configure_command(&mut Command)` and `kill_process_group(&mut Child) -> io::Result<()>`. Avoid a Unix-only public trait. The Unix implementation needs OS process-group support; verify the chosen standard/library API before implementation. Consumers are `configureCancelableCommand` and persistent batch-process shutdown.

## Ownership, concurrency, and errors

Configure only before spawn. Cancellation first kills the direct process and then attempts SIGKILL on its group, including descendants holding inherited stdout/stderr pipes. The process owner remains responsible for wait/reap. Unix-only concern; do not conflate this with mount support.

## Implementation steps

- [ ] Port unit-level process setup/kill behavior: spawned child gets a distinct group; cancellation reaches child and grandchild; killing after exit yields process-done semantics.
- [ ] Implement both named functions behind Unix cfg and wire the common Git runner and cat-file worker shutdown.
- [ ] Run the Unix-target gitstore process tests and assert descendant termination and bounded completion.
- [ ] Integration-check `runGit`, `streamTreeRecords`, and batch size resolution cancellation paths; all return promptly without escaped descriptor pipes.

## Validation and acceptance

Source Go reference: `go test ./internal/gitstore` (Unix portions run where supported). Future Rust: `cargo test gitstore::process -- --nocapture` (provisional). **Review Focus:** escaped grandchildren retaining pipe descriptors must not make cancellation hang. The helper is not native Windows FUSE support.

## Boundary questions for phase 2

Confirm process abstraction owner and whether Unix process-group operations can use an already-approved dependency or require a small platform adapter.
