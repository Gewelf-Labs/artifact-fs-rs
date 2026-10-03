# internal/fusefs/gated_fs.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M5](../milestones/m5.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Keep an async-registered repository's mounted placeholder safe by blocking data and mutation callbacks until preparation is ready, translating failures to EIO, and allowing lifecycle/cleanup calls through.
**Architecture:** Provisional `src/fusefs/gated_fs.rs` is the non-Windows adapter wrapper around the actual filesystem and shared `ReadyGate`. Preserve operation-by-operation delegation rules. Exact FUSE crate adapter API and generated dispatch traits are phase 2 decisions.
**Tech Stack:** Existing Rust FUSE adapter candidate, OS errno support; do not choose versions here.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source `internal/fusefs/gated_fs.go` (232 lines; SHA `a7240e13d67e25498877416ff0d0aaff4153d03cccf60c8e28f52471f56278a5`), build tag `!windows`, proposed `src/fusefs/gated_fs.rs` under Linux/macOS FUSE cfg. Keep Windows Git-helper support separate; this file is not evidence for Windows FUSE support. No production test or benchmark in this file.

## Source anchors

Inventory declaration anchors (source-relative line numbers): NewGatedFileSystem L18; wait L25; StatFS L32; LookUpInode L36; GetInodeAttributes L43; SetInodeAttributes L52; ForgetInode L59; BatchForget L63; MkDir L67; MkNode L74; CreateFile L81; CreateLink L88; CreateSymlink L95; Rename L102; RmDir L109; Unlink L116; OpenDir L123; ReadDir L130; ReadDirPlus L137; ReleaseDirHandle L144; OpenFile L148; ReadFile L155; WriteFile L162; SyncFile L169; FlushFile L173; ReleaseFileHandle L177; ReadSymlink L181; RemoveXattr L188; GetXattr L195; ListXattr L202; SetXattr L209; Fallocate L216; SyncFS L223; Destroy L230.

## Behavioral contract and source coverage

| Symbol | Gate/delegation responsibility |
|---|---|
| `gatedFileSystem` | Own/share `next` filesystem and readiness gate. |
| `NewGatedFileSystem` | If gate is nil, return exact underlying filesystem unwrapped; otherwise create wrapper. Rust equivalent may use `Option<Arc<ReadyGate>>`. |
| `wait` | Wait for gate; map any gate failure/cancellation to `EIO` before delegation. |
| `StatFS` | Always delegate without gate. |
| `LookUpInode` | Gate then delegate. |
| `GetInodeAttributes` | Gate only for non-root inode; root placeholder attributes pass during preparation. |
| `SetInodeAttributes` | Gate then delegate. |
| `ForgetInode`, `BatchForget` | Always delegate; allow inode accounting during blocked preparation. |
| `MkDir`, `MkNode`, `CreateFile`, `CreateLink`, `CreateSymlink` | Gate then delegate each mutation. |
| `Rename`, `RmDir`, `Unlink` | Gate then delegate. |
| `OpenDir`, `ReadDir`, `ReadDirPlus` | Gate then delegate. |
| `ReleaseDirHandle` | Always delegate so existing resources can be released. |
| `OpenFile`, `ReadFile`, `WriteFile` | Gate then delegate. |
| `SyncFile`, `FlushFile`, `ReleaseFileHandle` | Always delegate as lifecycle/cleanup operations. |
| `ReadSymlink` | Gate then delegate. |
| `RemoveXattr`, `GetXattr`, `ListXattr`, `SetXattr` | Gate then delegate. |
| `Fallocate`, `SyncFS` | Gate then delegate. |
| `Destroy` | Always call underlying `Destroy` exactly once as FUSE lifecycle ends. |

Every callback directly forwards the original context and operation record unchanged after any gate check. No callback fabricates results. The ungated set is intentional: filesystem statistics, root attributes, inode forgets, sync/flush, release, and destroy must remain available while repository preparation is pending or failed.

## Dependencies and interfaces

Consumes `ReadyGate` from `ready_gate.go` and wraps the common FUSE filesystem contract implemented by `ArtifactFuse` in `fuse_unix.go`. Proposed shape: `GatedFileSystem { next: Arc<dyn FileSystem>, gate: Arc<ReadyGate> }`; callback methods accept mutable operation records plus cancellation context and return adapter-native errors. Avoid a parallel trait if the selected FUSE crate's canonical trait is available. Errno conversion must represent `EIO` exactly. `NewGatedFileSystem`'s nil pass-through is an observable optimization and behavior.

## Ownership, concurrency, and errors

Share gate and inner filesystem safely across concurrent callbacks. The wait operation must not hold a wrapper lock while blocked. Once gate wait fails, do not call the wrapped operation. The source erases the reason and returns `syscall.EIO`, including context cancellation; preserve this mapping at the FUSE boundary. Ungated cleanup must proceed even after failure, preventing stuck handles and destruction. Build cfg only for supported FUSE adapter targets.

## Implementation steps

- [ ] Define callback wrapper and nil-gate identity pass-through.
- [ ] Implement one shared gate-to-EIO adapter helper and use it for each gated callback.
- [ ] Encode the gated and ungated method matrix above explicitly; avoid a generic interceptor that accidentally gates cleanup callbacks.
- [ ] Port `internal-fusefs-gated_fs_test.go.md` cases, including zero delegation while pending/failed and one successful delegation after ready.
- [ ] Validate the platform adapter with provisional `cargo test fusefs::gated_fs_tests` and target cfg compilation. For mounted Linux behavior, follow [Linux FUSE Docker validation](../linux-fuse-docker.md); native macFUSE separately. Planning only: do not run Docker in this phase.
- [ ] Integration-check daemon async preparation creates a gated placeholder, exposes root/statfs as allowed, and opens the gate only after snapshot publication.

## Validation and acceptance

Go reference: `go test ./internal/fusefs -run TestGatedFileSystem`; Rust command provisional. Review Focus: list every ungated callback exactly; EIO occurs before inner callback invocation; root attributes bypass wait but non-root attributes do not; nil gate returns underlying object unchanged. Linux mounted validation: [Linux FUSE Docker validation](../linux-fuse-docker.md); macOS native macFUSE. No tests or Docker execution are claimed.

## Boundary questions for phase 2

Reconcile FUSE crate callback trait shape and supported target cfg with `fuse_unix.rs`; agree whether cancellation while gated should continue mapping to EIO as source does. Confirm root/statfs placeholder metadata contract with daemon mount code.
