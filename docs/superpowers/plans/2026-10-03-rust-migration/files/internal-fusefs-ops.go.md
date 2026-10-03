# internal/fusefs/ops.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M5](../milestones/m5.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Port file and directory operations over the merged view, retaining binary-safe IO, snapshot generation behavior, hydration ordering, and overlay mutation rules.
**Architecture:** Provisional `src/fusefs/ops.rs` implements `Engine` methods and private tree/chunk helpers. It consumes shared `Resolver`, canonical model stores, and hydrator; it does not create local subset interfaces.
**Tech Stack:** Rust standard library files/IO, path handling, synchronization, time; existing selected hydrator and filesystem crates remain subject to phase 2.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

`internal/fusefs/ops.go` (452 lines; SHA `ab447c5dda7f6ae39479abb5bf9222034584ce19f49712968e1788db3f8b4016`), proposed `src/fusefs/ops.rs`. `Engine` is declared in this source; `ResolvedNode` and `Resolver` are declared in `merged.go`. No build tag. Tests are in `ops_test.go` and separately planned.

## Source anchors

Inventory declaration anchors (source-relative line numbers): ensureOverlay L29; Read L52; BaseCacheFile L75; Write L102; Sync L117; Create L121; Symlink L128; Unlink L135; Rename L141; resolvedNodeType L182; renameDirectory L189; mergedTree L250; snapshotTreePaths L279; Mkdir L309; Rmdir L315; SetMtime L331; SetMode L361; Truncate L391; PrefetchDir L402; readFileChunk L433; readFileChunkFrom L442.

## Behavioral contract and source coverage

| Symbol | Responsibility and contract |
|---|---|
| `maxPrefetchTasksPerDir` | Hard limit 256 after priority ordering. |
| `Engine` | Holds resolver, repo config, canonical overlay and hydrator interfaces. |
| `ensureOverlay` | No-op if overlay lookup already returns any entry; otherwise resolve base; hydrate and pass open source file to `EnsureCopyOnWriteFrom` when an object OID exists (always close it), otherwise call canonical `EnsureCopyOnWrite`. |
| `Read` | Shared transition lock; overlay wins, tombstone is not-found, otherwise resolve base, open hydrated cache, read requested byte chunk, close handle. Keep bytes binary-safe. |
| `BaseCacheFile` | Shared lock; canonical-clean path; overlay deletion returns not-found and any live overlay suppresses base-cache result; snapshot lookup uses captured generation; hydrate/open base and return file, generation, `true`; absent base returns not-found. |
| `Write` | Shared lock; promote existing base to overlay; if missing, create mode `0644`; write raw bytes at offset and return actual count/error. Propagate non-not-found promotion error. |
| `Sync` | Delegate `SyncFile` without taking transition lock, as source does. |
| `Create` | Shared lock then canonical `CreateFile(path, mode)`. |
| `Symlink` | Shared lock then canonical `CreateSymlink(path,target)`. |
| `Unlink` | Shared lock then canonical `Remove`; persisted tombstone semantics live in overlay store. |
| `Rename` | Shared lock; canonical-clean both paths; same path resolves and succeeds without mutation. Dispatch directories to `renameDirectory`. Overlay source over base destination dir is invalid; create/symlink over base file uses `RenameAndMarkModifiedFromBase` with destination OID/mode; otherwise overlay `Rename`. Base file cannot replace base dir, is promoted, then overlay-renamed. Preserve source behavior for other destination kinds. |
| `resolvedNodeType` | Return overlay-derived kind for overlay node, base type otherwise. |
| `renameDirectory` | Reject root endpoints and descendant destination. Existing destination must be empty directory; nonempty gives already-exists, non-directory invalid. Collect destination base paths, source base paths, and visible merged tree. Hydrate every visible base file before overlay mutation. Then create overlay dirs/promote base files and call `RenameTree` with both base path lists. This overlay operation rereads current destination overlay entries under its own mutex and rejects a newly added destination child before its SQL transaction; preserve that late validation. Any hydration error leaves overlay untouched. |
| `resolvedTreeNode` | Carries canonical path plus resolved node for merged traversal. |
| `mergedTree` | Depth-first walk visible merged namespace using resolver and typed directory listing; preserve sorted child traversal and canonical-clean joined paths. |
| `snapshotTreePaths` | Traverse only snapshot generation rooted at path; missing root returns empty paths without error; propagate child listing errors. |
| `Mkdir` | Shared lock and delegate mode unchanged. |
| `Rmdir` | Shared lock; require merged directory list to be empty or return already-exists; then remove through overlay. |
| `SetMtime` | Shared lock, canonical-clean, reject root. For absent overlay resolve base: promote dirs with base mode, files by `ensureOverlay`, reject symlink/other kinds. Then set requested mtime; overlay layer separately maintains ctime. |
| `SetMode` | Same root and promotion policy as `SetMtime`, then set mode. |
| `Truncate` | Shared lock, ensure overlay (missing path is an error, unlike `Write`), then truncate. |
| `PrefetchDir` | For entries that are file with nonempty OID, build canonical hydration tasks with joined clean path, repo ID, size metadata, classified priority, reason `prefetch`, and current enqueue time. If >256, stable-sort by descending priority then ascending path and retain first 256; batch enqueue (including empty slice). |
| `readFileChunk` | Open backing path, defer close, delegate chunk read. |
| `readFileChunkFrom` | Seek to offset; allocate requested-size byte buffer; read once; tolerate EOF and return only bytes read; propagate other seek/read errors. |

## Dependencies and interfaces

Use canonical `model::SnapshotStore`, `OverlayStore`, `Hydrator`, `RepoConfig`, `BaseNode`, `OverlayEntry`, `HydrationTask`, `CleanPath`; use shared resolver implementation from `merged.go`. Hydrator interfaces remain canonical. The Rust equivalent of `EnsureCopyOnWriteFrom` may take an owned/borrowed file handle as chosen by the overlay implementation; preserve the ability to copy from the exact hydrated file without materializing bytes. `ReaddirEntry` is shared with the FUSE adapter and includes OID/size metadata. Proposed method sketches are `read(ctx,path,offset,len)->Result<Vec<u8>>`, `write(..., &[u8])->Result<usize>`, `base_cache_file(...)->Result<Option<(File,Generation)>>`; exact signatures are provisional.

Concrete signature candidates (all provisional): define `crate::context::OperationContext` for cancellation/deadline and `crate::error::FsError` / `FsResult<T>` for shared IO, model, and cancellation errors; these are proposed common crate types, not present source interfaces. `Engine` is owned by this module and contains canonical model stores. Use `&str` below as a source-shaped path boundary pending a shared byte-safe path decision.

```rust
pub struct Engine { resolver: Arc<Resolver>, repo: model::RepoConfig,
    overlay: Arc<dyn model::OverlayStore>, hydrator: Arc<dyn model::Hydrator> }
impl Engine {
    pub fn read(&self, ctx: &OperationContext, path: &str, off: i64, size: usize) -> FsResult<Vec<u8>>;
    pub fn base_cache_file(&self, ctx: &OperationContext, path: &str)
        -> FsResult<Option<(std::fs::File, i64)>>; // Some(file,generation) means base cache eligible
    pub fn write(&self, ctx: &OperationContext, path: &str, off: i64, data: &[u8]) -> FsResult<usize>;
    pub fn sync(&self, ctx: &OperationContext, path: &str) -> FsResult<()>;
    pub fn create(&self, ctx: &OperationContext, path: &str, mode: u32) -> FsResult<()>;
    pub fn symlink(&self, ctx: &OperationContext, path: &str, target: &str) -> FsResult<()>;
    pub fn unlink(&self, ctx: &OperationContext, path: &str) -> FsResult<()>;
    pub fn rename(&self, ctx: &OperationContext, old: &str, new: &str) -> FsResult<()>;
    pub fn mkdir(&self, ctx: &OperationContext, path: &str, mode: u32) -> FsResult<()>;
    pub fn rmdir(&self, ctx: &OperationContext, path: &str) -> FsResult<()>;
    pub fn set_mtime(&self, ctx: &OperationContext, path: &str, time: SystemTime) -> FsResult<()>;
    pub fn set_mode(&self, ctx: &OperationContext, path: &str, mode: u32) -> FsResult<()>;
    pub fn truncate(&self, ctx: &OperationContext, path: &str, size: i64) -> FsResult<()>;
    pub fn prefetch_dir(&self, dir: &str, entries: &[ReaddirEntry]);
}
```

`ReaddirEntry` is proposed as the shared type currently declared by `fuse_unix.go`; `Resolver` and `ResolvedNode` belong to `merged.rs`; `OperationContext` and `FsError` ownership/signatures require shared-crate review. Private helpers (`ensureOverlay`, `resolvedNodeType`, tree traversal and chunk reads) remain private and need no new traits.

## Ownership, concurrency, and errors

The resolver transition read guard excludes an exclusive resolver transition (such as generation publication) for the duration of each guarded Engine operation. Multiple Engine operations may hold the read lock concurrently, so it does not serialize overlay mutations. In particular, `TestRenameDirectoryRejectsDestinationChildCreatedDuringHydration` intentionally creates `dst/concurrent` with `Mkdir` while directory rename is blocked in hydration; both operations hold compatible resolver read guards. After hydration and overlay preparation, `Overlay.RenameTree` takes its own overlay mutex, rereads current destination overlay entries, returns already-exists for the new child before starting its SQL transaction, and preserves both trees. Keep this final store-level validation and do not claim blanket mutation atomicity from the resolver lock. Close hydrated files on every exit. Never convert blobs/file contents through UTF-8. Preserve partial read/write counts and filesystem error categories. Note source `ensureOverlay` calls `resolvePath` under an already-held read lock; Rust should expose a lock-aware internal helper, not recursively acquire a non-reentrant lock. Do not move source's unlocked `Sync` into a transition section without boundary review.

## Implementation steps

- [ ] Port chunk reads and `ensureOverlay`, with cleanup-on-error and binary byte assertions.
- [ ] Port read, base cache lookup, create/write/sync/symlink/unlink, metadata mutations, mkdir/rmdir/truncate and exact lock scope.
- [ ] Port file rename kind dispatch and same-path behavior.
- [ ] Port merged and snapshot tree traversal and directory rename two-phase behavior: validate/collect/hydrate first, then materialize overlay, then atomically `RenameTree`.
- [ ] Port prefetch task filtering, ranking, deterministic cap, metadata, and batched enqueue.
- [ ] Validate named tests in `internal-fusefs-ops_test.go.md` with provisional `cargo test fusefs::ops_tests`.
- [ ] Consumer integration-check `fuse_unix.rs` read/write/rename/open-directory paths; ensure stable handles observe generation and writes invalidate cache as existing handle logic expects.

## Validation and acceptance

Go reference: `go test ./internal/fusefs`; Rust command provisional. Review Focus: no overlay changes before all base files hydrate; rejected directory rename after a concurrent destination child preserves both trees through `RenameTree`'s final destination check; path normalization only via model; read bytes are unmodified; task cap retains high-priority README. Linux mounted integration: [Linux FUSE Docker validation](../linux-fuse-docker.md); macOS uses native macFUSE. Planning only; no Docker or FUSE execution.

## Boundary questions for phase 2

Reconcile lock-guard passing to resolver internals, async hydration while holding transition read lock, `ReaddirEntry` ownership, and whether path representation supports non-UTF-8 OS names. Confirm `Sync` lock behavior with file-handle state and daemon transition callers.
