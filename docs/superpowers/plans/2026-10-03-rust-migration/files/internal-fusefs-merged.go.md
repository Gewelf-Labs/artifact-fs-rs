# internal/fusefs/merged.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M5](../milestones/m5.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Port merged snapshot/overlay resolution and metadata enumeration with the same precedence, error, timestamp, generation, and lock behavior.
**Architecture:** Provisional `src/fusefs/merged.rs` owns `Resolver`, `ResolvedNode`, and `ReaddirEntry` (the latter's current Go declaration is in `fuse_unix.go` and boundary ownership is pending phase 2). Keep only canonical shared model store contracts. `Resolver` owns a read/write transition lock and atomically observed generation/time state.
**Tech Stack:** Rust standard library synchronization, `std::time::SystemTime`; shared crate model contracts.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source `internal/fusefs/merged.go` (244 lines; inventory baseline SHA `bb82cead1a7b4f526544d9b222b617adf2bca315856146e6a6bdf90c238f6a08`), particularly `childName` 19-43, `Resolver` and transition/accessors 45-59, lookup 62-101, getattr 103-138, and readdir 140-243. Proposed destination `src/fusefs/merged.rs`; tests in `merged_test.rs` are separate. No OS build condition. Production code only; no benchmark.

## Source anchors

Inventory declaration anchors (source-relative line numbers): childName L19; SetGeneration L45; Generation L46; SetCommitTime L47; CommitTime L48; Transition L50; ResolvePath L62; ResolvePathState L68; resolvePath L75; Lookup L93; Getattr L103; normalizeMode L129; Readdir L140; ReaddirTyped L154; ReaddirSnapshot L160; ReaddirTypedAt L168; readdirTypedAt L174.

## Behavioral contract and source coverage

| Source symbol | Rust responsibility |
|---|---|
| `childName` | Private immediate-child extraction. Require a segment boundary, reject equality/empty, and return first relative segment; don't replace with a local path normalizer. |
| `Resolver` | Holds canonical `model::SnapshotStore` / `OverlayStore` equivalents, generation, commit seconds, and transition `RwLock`. |
| `SetGeneration`, `Generation`, `SetCommitTime`, `CommitTime` | Read/write the respective atomic state; commit time is Unix seconds. |
| `Transition` | Acquire exclusive transition lock for supplied fallible closure and return its error unchanged. |
| `ResolvedNode` | Owned enum/record distinguishing overlay from base node; retain the underlying canonical model values. |
| `ResolvePath`, `ResolvePathState` | Hold shared transition lock; state form returns resolved item and matching generation/commit-time snapshot. |
| `resolvePath` | Normalize exclusively via `model::CleanPath`; lookup overlay first; delete kind is not found; then snapshot at current generation; propagate store errors and return not-found if neither exists. Current Go uses `context.Background()` for these context-free APIs. |
| `Lookup` | Default empty parent to `.`, join name, canonical-clean, and resolve while under one shared lock. |
| `Getattr` | Overlay attributes use stored mode/size/type and nanosecond mtime/ctime. Base attributes use `normalizeMode`, base size/type, and HEAD commit timestamp for both times; if commit timestamp is zero, use generation seconds. |
| `normalizeMode` | Keep supplied mode except zero permission bits: directory gets `0755`; file/symlink gets `0644`. |
| `Readdir` | Thin projection from typed entry list to names; preserve order. |
| `ReaddirTyped` | Shared-lock wrapper using current generation. |
| `ReaddirSnapshot` | Under one shared lock, return typed entries plus the same observed generation and commit timestamp. |
| `ReaddirTypedAt` | Shared-lock wrapper for explicit generation. |
| `readdirTypedAt` | Canonical-clean path, list snapshot children (ignore only not-found), merge direct overlay children, skip parent self-entry and unrelated prefix entries, honor delete tombstones, resolve each direct child overlay so tombstones suppress base nodes, synthesize parent directories for nested overlay-only paths, then sort names lexically. Preserve complete base metadata (mode/OID/size state/size) and overlay metadata (mode/size/overlay flag/times). |

Important nuance: snapshot `ListChildren` may return not-found for a missing path; the merge still permits overlay-created children. `ListByPrefix` semantics are supplied by the canonical overlay store. Tombstones are persisted overlay entries, not filesystem whiteout files. `Readdir()` must stay thin; merged logic belongs in `ReaddirTyped()`.

## Dependencies and interfaces

Use canonical shared model definitions `BaseNode`, `OverlayEntry`, `SnapshotStore`, `OverlayStore`, and `CleanPath` (`internal/model/types.go:90-169,207-235`). Do not introduce subset traits. Concrete local API proposal follows; `crate::context::OperationContext`, `crate::error::FsError`/`FsResult<T>`, and `ReaddirEntry` are proposed shared types, with `ReaddirEntry` currently declared by the FUSE adapter source and its ownership pending phase 2. Use `&str` at this source-shaped boundary and canonical `model::CleanPath`; phase 2 must decide a shared path representation that preserves supported non-UTF-8 OS names without adding a fusefs-local normalizer.

```rust
pub struct ResolvedNode { pub from_overlay: bool, pub base: model::BaseNode,
    pub overlay: model::OverlayEntry }
pub struct ReaddirEntry { pub name: String, pub node_type: String, pub mode: u32,
    pub object_oid: String, pub size_state: String, pub size_bytes: i64,
    pub from_overlay: bool, pub mtime_unix_ns: i64, pub ctime_unix_ns: i64 }
impl Resolver {
    pub fn set_generation(&self, generation: i64);
    pub fn generation(&self) -> i64;
    pub fn set_commit_time(&self, unix_seconds: i64);
    pub fn commit_time(&self) -> i64;
    pub fn transition(&self, f: impl FnOnce() -> FsResult<()>) -> FsResult<()>;
    pub fn resolve_path(&self, path: &str) -> FsResult<ResolvedNode>;
    pub fn resolve_path_state(&self, path: &str) -> FsResult<(ResolvedNode, i64, i64)>;
    pub fn lookup(&self, parent: &str, name: &str) -> FsResult<ResolvedNode>;
    pub fn getattr(&self, path: &str)
        -> FsResult<(u32, i64, String, SystemTime, SystemTime)>;
    pub fn readdir(&self, ctx: &OperationContext, path: &str) -> FsResult<Vec<String>>;
    pub fn readdir_typed(&self, ctx: &OperationContext, path: &str)
        -> FsResult<Vec<ReaddirEntry>>;
    pub fn readdir_snapshot(&self, ctx: &OperationContext, path: &str)
        -> FsResult<(Vec<ReaddirEntry>, i64, i64)>;
    pub fn readdir_typed_at(&self, ctx: &OperationContext, path: &str, generation: i64)
        -> FsResult<Vec<ReaddirEntry>>;
}
```

`Resolver` owns the canonical stores and transition lock in this proposed module. Private `resolve_path_unlocked` and `readdir_typed_at_unlocked` take the already-held guard as an implementation detail to avoid recursive locking from `ops.rs`.

Known consumers: `ops.go` directly uses `resolvePath`, `readdirTypedAt`, and `transition`; `fuse_unix.go` uses public resolve/getattr/readdir snapshot APIs and typed entry metadata. Keep helpers crate-visible only where actual sibling modules require access.

## Ownership, concurrency, and errors

Store calls return owned model records; the resolver need not retain DB borrows. Hold shared transition lock across resolution and enumeration, and exclusive lock for generation/overlay reconciliation transitions. Atomic generation/time reads are not enough by themselves: `ResolvePathState` and `ReaddirSnapshot` promise values observed under the same transition guard as the data. Preserve filesystem not-found and invalid distinctions for adapter errno mapping. Context-free lookup APIs currently use background context, while directory enumeration propagates caller cancellation. Do not hold resolver lock around callbacks that themselves attempt a transition.

## Implementation steps

- [ ] Port `childName` and `normalizeMode`; add named tests for boundary collision, root parent, and mode defaults before wiring the resolver.
- [ ] Implement `Resolver` state/accessors and `Transition`; add a concurrency check proving exclusive transition blocks readers and snapshot state reads are paired.
- [ ] Port `resolvePath`, `ResolvePath`, `ResolvePathState`, and `Lookup` with overlay-first lookup and canonical path cleaning.
- [ ] Port `Getattr` preserving overlay nanosecond times and base commit/generation seconds.
- [ ] Port typed directory merge and thin name projection; preserve synthetic nested directories, tombstones, types, complete metadata, and lexical ordering.
- [ ] Validate with `cargo test fusefs::merged` (provisional until crate exists); assert errors and ordered results against the named source tests.
- [ ] Integration-check `Engine::Rename` and Unix FUSE directory snapshot consumers against the same resolver; confirm transition lock spans coherent snapshots.

## Validation and acceptance

Reference: `go test ./internal/fusefs`; Rust target command is provisional. Port each test named in `internal-fusefs-merged_test.go.md`. Review Focus: concurrent `Transition` versus `ResolvePathState`/`ReaddirSnapshot` must not mix generations; delete entries must suppress snapshot entries even when prefix enumeration includes descendants; ordering must be deterministic. No tests are claimed as run.

## Boundary questions for phase 2

Decide shared path key representation and visibility of `ReaddirEntry`, resolver internal methods, and transition guard API with `ops.rs` and `fuse_unix.rs`. Decide whether to retain atomics alongside the transition lock or put generation/time wholly behind the lock while preserving paired-read behavior.
