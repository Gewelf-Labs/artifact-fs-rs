# internal/daemon/mount_check_darwin.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M6](../milestones/m6.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Detect active macOS mount points from `mount(8)` output using exact mount delimiters and the `/private` alias.
**Architecture:** Provisional macOS-only daemon mount adapter called by persisted status reconstruction.
**Tech Stack:** macOS `mount` executable and standard process capture.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, `internal/daemon/mount_check_darwin.go`.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source `internal/daemon/mount_check_darwin.go` (23 lines), selected only for Darwin by `_darwin.go`. Proposed destination `src/daemon/mount_check/macos.rs` behind macOS cfg. This is a mount detector, not native Windows support. No source test file inventories this helper; add pure parser tests. Actual mount behavior is validated on native macFUSE separately from Linux Docker validation.

## Behavioral contract and source coverage

| Inventory symbol | Responsibility |
|---|---|
| `isMounted` (12) | Run `mount`; return false on command failure. Split output into lines and accept a line containing exact ` on {path} (` or exact ` on /private{path} (`. The alias supports macOS reporting `/private/tmp` for `/tmp`; delimiter avoids prefix-only matches. |

## Dependencies and interfaces

Candidate internal signature `is_mounted(path: &Path) -> bool`; a pure `match_mount_output(output: &str, path: &str) -> bool` makes path matching directly testable. Keep this target-specific adapter separate from Linux procfs behavior until phase 2 aligns the module boundary.

## Ownership, concurrency, and errors

No mutable state; collect child output and release process resources immediately. Spawn/exit failure means false, without logging. Compare paths as supplied, with the explicit `/private` compatibility form; do not silently canonicalize arbitrary symlinks or normalize user paths.

## Implementation steps

- [ ] Add parser cases for exact ordinary mount line, exact `/private` alias, and path-prefix false positives.
- [ ] Implement one `mount` invocation and false-on-error behavior under macOS cfg.
- [ ] Future native macFUSE integration: mount a test repo, assert true for mount path, unmount, then assert false.

## Validation and acceptance

No direct Go unit test is inventoried. Review focus: `/tmp/repo` must not match `/tmp/repository`; `/private/tmp/repo` must match `/tmp/repo`; exact line syntax must require ` on ` and ` (`. macFUSE is required for mounted integration; Linux Docker guide applies only to Linux.

## Boundary questions for phase 2

Decide whether Linux and macOS implementations share only the public `is_mounted` contract or whether pure parsers move into a common testable module. Preserve per-OS source mechanisms.
