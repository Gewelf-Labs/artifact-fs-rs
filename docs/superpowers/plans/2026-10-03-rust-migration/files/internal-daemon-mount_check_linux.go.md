# internal/daemon/mount_check_linux.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M6](../milestones/m6.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Determine whether a repository mount path is active on Linux using procfs first and `mount` output only as fallback.
**Architecture:** Provisional Linux-only daemon mount adapter; called by persisted one-shot status reconstruction.
**Tech Stack:** Linux procfs and `mount` executable; no FUSE-specific library requirement for the check.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, `internal/daemon/mount_check_linux.go`.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source `internal/daemon/mount_check_linux.go` (44 lines), compiled only on Linux by its `_linux.go` suffix. Proposed destination `src/daemon/mount_check/linux.rs` or Linux-gated module in `daemon::mount_check`. This is an OS mount-state helper, not a promise of Windows filesystem support. Inventory has no tests in this source; add direct parser tests as meaningful Rust coverage, and validate actual FUSE state through [shared Linux FUSE Docker guide](../linux-fuse-docker.md) when available. Do not run Docker during planning.

## Behavioral contract and source coverage

| Inventory symbol | Responsibility |
|---|---|
| `isMounted` (11) | Read `/proc/mounts`; on read error execute `mount` and return false if command fails; otherwise parse proc data. |
| `matchProcMounts` (25) | Split lines into whitespace fields; return true only when field 2 exactly equals requested path; ignore short/blank lines. |
| `matchMountOutput` (37) | Parse fallback `mount` lines by exact delimiter pattern ` on {path} type `; reject substring/path-prefix collisions. |

The proc source is preferred (no subprocess). Preserve the source’s literal matching behavior; do not add escape decoding or canonicalization without phase-2 approval.

## Dependencies and interfaces

Candidate internal signature: `is_mounted(path: &Path) -> bool`, plus pure parser helpers accepting `&str`. The implementation needs a procfs read and a bounded subprocess invocation of `mount`; no custom interface is needed. Linux mount path comparison should use the rendered path form that matches procfs fields.

## Ownership, concurrency, and errors

No shared mutable state. Treat proc read/process spawn/exit failures as `false`, as Go does. Decode output lossily only if required to inspect UTF-8 mount paths; define this as a platform text boundary. Process output is not logged. Do not retain process handles after collecting output.

## Implementation steps

- [ ] Add pure parser tests: exact proc mount field match succeeds; wrong field, prefix-only path, and malformed short line fail.
- [ ] Add fallback parser tests: exact ` on PATH type ` succeeds; neighboring path and absent delimiter fail.
- [ ] Implement procfs-first check with command fallback only after proc read failure; command failure returns false.
- [ ] Future Linux integration: use `linux-fuse-docker.md` to mount and unmount a test repo, then assert status changes across actual mount lifecycle.

## Validation and acceptance

Go reference has no direct package test for these helpers. Review focus: `/mnt/repo` must not match `/mnt/repo2`; fallback is used only when `/proc/mounts` cannot be read, not when readable data lacks the path; process failures remain nonfatal. Linux FUSE mounted integration requires Docker guide and Linux FUSE capability; native macOS is covered by its own helper. Future command: `cargo test daemon::mount_check` (module name provisional).

## Boundary questions for phase 2

Choose shared mount-check module layout and whether runtime mount-state checks should accept a testable proc/mount provider. Preserve the current simple pure parsing behavior unless a cross-platform design requires otherwise.
