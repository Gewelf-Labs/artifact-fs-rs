# internal/fusefs/fuse_linux.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M5](../milestones/m5.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Select the Linux FUSE implementation mode for the shared Unix mount adapter.
**Architecture:** Provisional `src/fusefs/platform/linux.rs` with a single function that applies Linux-specific options to the common mount config.
**Tech Stack:** Linux target cfg plus the FUSE library selected in phase 2; no API/version claim is made here.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and `internal/fusefs/fuse_linux.go`.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

- Source has no explicit build tag; Go filename selects Linux. Rust module must be Linux-only and participate in shared Unix `MountRepoWithGate` configuration.
- Destination candidate: `src/fusefs/platform/linux.rs`; production-only shim, no tests or benchmarks are declared in this source.
- Source anchors: import 1-5; `platformMountConfig` 7-10.

## Behavioral contract and source coverage

| Source symbol | Responsibility |
|---|---|
| `platformMountConfig` (7-10) | Assign Linux `FuseImpl` to the FUSE library's `FuseT` implementation. It adds no other platform options. Preserve common mount flags from `fuse_unix.go`: writeback caching disabled, vectored reads enabled, filesystem name/subtype and readiness gate intact. |

## Dependencies and interfaces

- Proposed private interface: `configure_mount(&mut CommonMountConfig)` or a compile-time platform function taking the selected library's mount options. Exact type/API awaits crate selection.
- Linux source responsibility is only implementation selection. Do not move common mount policy, `.git`, readiness gate, or retry handling into this file.
- Consumer: shared Unix `MountRepoWithGate` invokes exactly one platform implementation at compile time.

## Ownership, concurrency, and errors

- No mutable runtime state, paths, file handles, or lock behavior applies.
- Preserve mount-library errors to common mount wrapper so it can add mount path context.
- Do not infer Linux FUSE support solely from Windows helper files; this source is specifically Linux, while macOS uses macFUSE.

## Implementation steps

- [ ] After selecting the Rust FUSE crate, map its Linux FUSE-T mode to `platformMountConfig` behavior and confirm that it is the crate's default only if documentation/source confirms this.
- [ ] Add a target-gated compile check proving Linux selects the Linux implementation and the shared mount config remains `DisableWritebackCaching=true` and `UseVectoredRead=true`.
- [ ] Add/enable a Linux mount integration test in Docker following [Linux FUSE Docker validation](../linux-fuse-docker.md): preflight `/dev/fuse`, grant the documented `SYS_ADMIN` and mount permissions, then require mount, list, read, write, and unmount assertions to execute and pass. Fail environment preflight and reject required-test skips; do not count a skipped mount as success.
- [ ] Narrow validation after crate exists: `cargo check --target <configured-linux-target>`; run integration only in the prepared Docker FUSE environment.

## Validation and acceptance

- No direct Go unit test is declared for this helper. Reference package validation is `go test ./internal/fusefs` on Linux; future Rust compile validation must cover the Linux cfg.
- Linux FUSE testing follows [Linux FUSE Docker validation](../linux-fuse-docker.md), including hard preflight failure and rejection of required-test skips; no Docker execution is required for planning. Keep this separate from native macOS/macFUSE coverage.
- **Review Focus:** wrong implementation mode, wrong cfg causing no or duplicate platform function, or platform override accidentally changing common cache/read settings.

## Boundary questions for phase 2

- Confirm selected FUSE crate's exact Linux implementation selector and whether it requires a crate feature.
- Confirm Docker runner's required `/dev/fuse` permissions and capability set once CI/runtime environment is chosen.
