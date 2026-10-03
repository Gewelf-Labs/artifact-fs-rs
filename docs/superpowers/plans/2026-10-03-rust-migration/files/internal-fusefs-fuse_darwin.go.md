# internal/fusefs/fuse_darwin.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M5](../milestones/m5.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Select macFUSE for the shared Unix FUSE mount adapter on macOS.
**Architecture:** Provisional `src/fusefs/platform/macos.rs` with one function that applies the macOS implementation to the common mount config.
**Tech Stack:** macOS target cfg plus the FUSE library selected in phase 2; no API/version claim is made here.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and `internal/fusefs/fuse_darwin.go`.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

- Go filename selects Darwin. Rust module is macOS-only and compiled alongside the common Unix adapter.
- Destination candidate: `src/fusefs/platform/macos.rs`; production-only shim, no tests or benchmarks are declared here.
- Source anchors: imports 1-5; `platformMountConfig` 7-9.

## Behavioral contract and source coverage

| Source symbol | Responsibility |
|---|---|
| `platformMountConfig` (7-9) | Set FUSE implementation to macFUSE. Keep all common mount options from `fuse_unix.go`, including disabled writeback caching and vectored reads. |

## Dependencies and interfaces

- Proposed private interface matches Linux platform shim: apply OS-specific implementation to common mount config; selected crate determines actual config type and name.
- This module must not absorb readiness gate, mount lifecycle, retry, common mount naming, `.git`, or operation behavior.
- Consumer is shared Unix `MountRepoWithGate`, with compile-time platform selection.

## Ownership, concurrency, and errors

- No runtime mutable state or handle ownership applies.
- Preserve mount errors for common wrapper path-context reporting.
- Keep macOS testing native with macFUSE installed/available. Linux Docker FUSE tests do not validate macFUSE selection or semantics.

## Implementation steps

- [ ] After FUSE crate selection, map its macOS/macFUSE implementation selector to this shim and verify target cfg is exclusive with Linux implementation.
- [ ] Add a macOS target compile check and config assertion that the platform selector is macFUSE while common writeback/vectored settings remain enabled as specified.
- [ ] Run mount integration natively on macOS with macFUSE: mount disposable fixture, list/read/write, and unmount; keep environment-dependent integration separate from Linux Docker tests.
- [ ] Narrow validation after crate exists: `cargo check --target <configured-macos-target>`; mount test runs only on prepared native macFUSE host.

## Validation and acceptance

- No direct Go unit test is declared for this helper. Reference package validation is `go test ./internal/fusefs` on macOS.
- Future Rust platform checks must prove macOS selects macFUSE. This is a separate native test environment from the Docker Linux FUSE harness.
- **Review Focus:** accidental Linux implementation selection on macOS, duplicate platform definitions, or changed common cache settings.

## Boundary questions for phase 2

- Confirm selected FUSE crate's exact macFUSE mode selector and target feature requirements.
- Confirm native macOS CI/host can provide macFUSE for integration validation.
