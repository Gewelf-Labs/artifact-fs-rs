# internal/fusefs/merged_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M5](../milestones/m5.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Port resolver, metadata, rename dispatch, directory merge, and child extraction tests with explicit assertions for merged-view contracts.
**Architecture:** Provisional `src/fusefs/merged_tests.rs` as unit tests beside `merged.rs`; use canonical model interfaces and small fakes mirroring this file. Tests are distinct from implementation in `internal-fusefs-merged.go.md`.
**Tech Stack:** Rust test harness and standard-library temporary data; no external fixture requirement.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source `internal/fusefs/merged_test.go` (691 lines; SHA `b90028ed9fa4e6ae04669eadd1424066fd4bdb3f9c858865636253bb4e3a0aa5`). Proposed destination `src/fusefs/merged_tests.rs`; no OS tags, benchmarks, or disk fixture. In-memory canonical-store fakes suffice for most cases.

## Source anchors

Inventory declaration anchors (source-relative line numbers): PublishGeneration L21; GetNode L25; LookupNode L29; ListChildren L34; Get L49; Lookup L53; ListByPrefix L57; EnsureCopyOnWrite L70; EnsureCopyOnWriteFrom L79; CreateFile L82; CreateSymlink L85; WriteFile L93; SyncFile L98; Truncate L99; Remove L100; Rename L101; RenameAndMarkModifiedFromBase L110; RenameTree L123; Mkdir L154; SetMtime L162; SetMode L169; Reconcile L175; ReconcileChecked L178; DirtyCount L181; newResolver L183; TestResolvePrefersWhiteout L189; TestResolveOverlayTakesPrecedence L200; TestGetattrReturnsMtime L214; TestGetattrBaseFileUsesCommitTime L235; TestGetattrBaseFileFallsBackToGeneration L257; TestSetMtimePromotesBaseFileWithSeparateCtime L276; TestSetMtimeRejectsRootAndBaseSymlink L300; TestRenameMovesBaseDirectoryTree L323; TestRenameMovesNonEmptyOverlayDirectoryTree L362; TestRenameDirectoryRejectsDescendantDestination L382; TestRenameDirectoryRejectsNonEmptyDestination L394; TestRenameBaseFileRejectsBaseDirectoryDestination L408; TestRenameAllowsOverlayFileShadowingBaseDirectory L427; TestRenameCreateOverBaseBecomesModify L442; TestRenameModifyRejectsBaseDirectoryDestination L464; TestRenameAllowsPromotedBaseDirectory L479; TestRenameAllowsOverlayDirectoryReplacingBaseFileAtSource L500; TestRenameOverlayMkdirRejectsBaseFileDestination L518; TestRenameSameBasePathNoop L533; TestReaddirMergesSnapshotAndOverlay L555; TestReaddirSkipsOverlayEntryForListedDirectory L583; TestReaddirWhiteoutRemovesEntry L603; TestReaddirTypedReturnsTypes L635; TestChildName L670.

## Behavioral contract and source coverage

Helper responsibility mapping: `fakeSnapshot` / `PublishGeneration` / `GetNode` / `LookupNode` / `ListChildren` provide canonical snapshot-store behavior with node and child maps; `fakeOverlay` / `Get` / `Lookup` / `ListByPrefix` implement lookup plus explicit prefix fixture override; `EnsureCopyOnWrite` and `EnsureCopyOnWriteFrom` synthesize modify entries; `CreateFile`, `CreateSymlink`, `WriteFile`, `SyncFile`, `Truncate`, `Remove`, `Rename`, `RenameAndMarkModifiedFromBase`, `RenameTree`, `Mkdir`, `SetMtime`, `SetMode`, `Reconcile`, `ReconcileChecked`, and `DirtyCount` provide the full canonical overlay-store surface. Preserve meaningful fake side effects: writes count/copy bytes; rename updates paths; rename-tree moves visible entries and records base deletes; mode updates permission bits. `newResolver` wires fakes and sets generation 1. Keep these helpers in one test-support module only if other modules can reuse them without cycles; otherwise localize them.

| Test | Required assertion |
|---|---|
| `TestResolvePrefersWhiteout` | Snapshot file plus delete overlay resolves as not found. |
| `TestResolveOverlayTakesPrecedence` | Modify overlay wins over base and `FromOverlay` is true. |
| `TestGetattrReturnsMtime` | Overlay mtime and ctime retain separate exact nanosecond values. |
| `TestGetattrBaseFileUsesCommitTime` | Both base timestamps equal configured HEAD commit seconds. |
| `TestGetattrBaseFileFallsBackToGeneration` | With unset commit time, both base timestamps equal generation seconds. |
| `TestSetMtimePromotesBaseFileWithSeparateCtime` | Base file becomes overlay; requested mtime is exact and ctime is nonzero and independently assigned. |
| `TestSetMtimeRejectsRootAndBaseSymlink` | Root and base symlink return invalid; root produces no overlay mutation. |
| `TestRenameMovesBaseDirectoryTree` | Rename base tree writes source tombstones for root and descendants and exposes each destination descendant. |
| `TestRenameMovesNonEmptyOverlayDirectoryTree` | Overlay-only directory tree has all entries at destination after rename. |
| `TestRenameDirectoryRejectsDescendantDestination` | Moving a directory below itself returns invalid. |
| `TestRenameDirectoryRejectsNonEmptyDestination` | Existing nonempty merged destination returns already-exists. |
| `TestRenameBaseFileRejectsBaseDirectoryDestination` | Reject file-to-base-directory rename before promoting source. |
| `TestRenameAllowsOverlayFileShadowingBaseDirectory` | Overlay file at a path over base directory is treated as file source and can rename. |
| `TestRenameCreateOverBaseBecomesModify` | Overlay-created source moved over base file becomes modify and records destination OID. |
| `TestRenameModifyRejectsBaseDirectoryDestination` | Modified overlay file cannot replace base directory. |
| `TestRenameAllowsPromotedBaseDirectory` | Promoted directory rename creates source whiteout and preserves destination mkdir. |
| `TestRenameAllowsOverlayDirectoryReplacingBaseFileAtSource` | Overlay mkdir shadows base file, can move, and source is whiteouted. |
| `TestRenameOverlayMkdirRejectsBaseFileDestination` | Directory source over base file returns invalid. |
| `TestRenameSameBasePathNoop` | Same file and directory path succeed without overlay mutation. |
| `TestReaddirMergesSnapshotAndOverlay` | Snapshot a/b and overlay c all appear. |
| `TestReaddirSkipsOverlayEntryForListedDirectory` | Overlay entry for the directory itself is not emitted as child `.`. |
| `TestReaddirWhiteoutRemovesEntry` | Delete tombstone removes `del.txt` while `keep.txt` remains. |
| `TestReaddirTypedReturnsTypes` | Directory/file/symlink types survive; file OID and known size metadata survive. |
| `TestChildName` | Table cases cover root and nested immediate child, deeper child truncation, prefix collision, exact parent, empty path. |

The inventory includes every fake method above; keep them mapped to the canonical full interfaces rather than introducing test-only subset traits that production does not use.

## Dependencies and interfaces

Use `BaseNode`, `OverlayEntry`, `SnapshotStore`, `OverlayStore`, `OverlayKind`, and `CleanPath` from shared model. Fakes should satisfy full canonical traits. Filesystem errors map to Rust equivalents with assertions on error category, not display strings, except where source contract explicitly checks the sentinel. The rename tests construct `Engine` without a hydrator for paths that do not require base-file hydration; do not accidentally add unrelated fixture requirements.

## Ownership, concurrency, and errors

Each test owns isolated in-memory fake state; deterministic assertions should avoid comparing wall-clock values except nonzero ctime. Preserve timestamp precision. Source fakes use current time for metadata creation and explicitly capture writes, so tests must not assert a fixed generated timestamp. Keep rename rejection side-effect assertions where present.

## Implementation steps

- [ ] Port fake snapshot and overlay methods, explicitly implementing the full canonical interfaces and the existing rename/tombstone semantics.
- [ ] Port resolution, getattr, timestamp, mtime promotion, and invalid-root/symlink cases.
- [ ] Port rename source/destination kind matrix and no-op cases; assert mutation state after both accepted and rejected operations.
- [ ] Port merged readdir, type/size metadata, and child-name table cases with sorted expected names where order is part of the source behavior.
- [ ] Run provisional `cargo test fusefs::merged_tests`; all named tests should pass independently.
- [ ] Consumer integration test through `Engine` and Unix FUSE adapter should preserve generated dirent type and metadata fields.

## Validation and acceptance

Go reference: `go test ./internal/fusefs -run 'Test(Resolve|Getattr|SetMtime|Rename|Readdir|ChildName)'`; Rust target provisional. Review Focus: subtle rename overlay/base type shadowing, source-not-promoted failure behavior, synthetic directory type, tombstone removal, and lexical output order. No test execution is claimed.

## Boundary questions for phase 2

Reconcile reusable fake-store placement and whether `Engine` rename behavior remains validated in this test module or moves to the ops test module; do not drop any named case when consolidating.
