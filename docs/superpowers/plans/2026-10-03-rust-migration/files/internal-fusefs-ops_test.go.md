# internal/fusefs/ops_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M5](../milestones/m5.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Cover speculative prefetch, cached file handles, and safe merged-directory rename against hydration failures and races.
**Architecture:** Provisional `src/fusefs/ops_tests.rs`; use canonical model fakes and real temporary overlay SQLite store for persistent tree-move cases, as the Go tests do. Keep file-handle adapter tests aligned with the separate FUSE plan.
**Tech Stack:** Rust test harness, temporary directories, production SQLite overlay store; versions/crates remain pending.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

`internal/fusefs/ops_test.go` (581 lines; SHA `d862e2619a0640c58b3412edb4f3091ccab4a3ea0b9d4b3b2bc5fa50074ca17d`), proposed `src/fusefs/ops_tests.rs`. No build condition; temporary filesystem and SQLite required for four directory rename cases. No benchmark.

## Source anchors

Inventory declaration anchors (source-relative line numbers): Enqueue L43; EnqueueBatch L47; EnsureHydrated L51; OpenHydrated L62; ReadBlob L71; QueueDepth L75; OpenHydrated L77; PublishGeneration L87; GetNode L91; LookupNode L96; ListChildren L101; EnsureCopyOnWrite L105; EnsureCopyOnWriteFrom L114; WriteFile L118; TestPrefetchDirBatchesReaddirMetadata L135; TestPrefetchDirCapsAndPrioritizesTasks L157; TestFileHandleCachesHydratedBaseFile L185; TestFileHandleRehydratesAfterGenerationChange L218; TestFileHandleInvalidatesCacheAfterOverlappingWrite L259; TestRenameBaseDirectoryHydratesAndMovesContents L320; TestRenameBaseDirectoryHydratesBeforeMutatingOverlay L370; TestRenameBaseDirectoryDoesNotResurrectReplacedDestinationDescendants L447; TestRenameDirectoryRejectsDestinationChildCreatedDuringHydration L507.

## Behavioral contract and source coverage

Helper map: `fakeBatchHydrator`, `Enqueue`, `EnqueueBatch`, `EnsureHydrated`, `OpenHydrated`, `ReadBlob`, and `QueueDepth` capture task order, hydration call count, per-OID cache paths/errors, and opened files while satisfying canonical `Hydrator`; `generationSnapshot`, `PublishGeneration`, `GetNode`, `LookupNode`, and `ListChildren` model versioned snapshots; `blockingCopyOverlay`, `EnsureCopyOnWrite`, `EnsureCopyOnWriteFrom`, and `WriteFile` expose a barrier during copy and write to a backing file; `blockingRenameHydrator` and its `OpenHydrated` expose hydration start/proceed barriers. All helper functions remain test-only and implement full canonical traits.

| Test | Required assertions |
|---|---|
| `TestPrefetchDirBatchesReaddirMetadata` | Only file entries with OIDs enqueue (not directory or overlay-like missing-OID file); two tasks preserve paths, OIDs, and known/unknown size metadata. |
| `TestPrefetchDirCapsAndPrioritizesTasks` | Input of 257 image files plus README yields exactly 256 tasks and retains README with at least bootstrap priority. |
| `TestFileHandleCachesHydratedBaseFile` | Two offset reads return `cont` and `ent`; one hydration call serves both. |
| `TestFileHandleRehydratesAfterGenerationChange` | Generation 1 reads old OID/cache, generation 2 reads new; exactly two hydrations. |
| `TestFileHandleInvalidatesCacheAfterOverlappingWrite` | Start from cached `old`; block copy-on-write; overlapping read still sees old; after write completion next read sees `new`. Use synchronization barriers, preserving intended invalidation sequence. |
| `TestRenameBaseDirectoryHydratesAndMovesContents` | Real overlay store rename makes `dst/a.txt` readable as original tracked bytes and source child resolves not-found. |
| `TestRenameBaseDirectoryHydratesBeforeMutatingOverlay` | A second-blob hydration error leaves overlay empty, source root/children intact, destination absent; clearing error allows retry and both exact contents appear under destination. |
| `TestRenameBaseDirectoryDoesNotResurrectReplacedDestinationDescendants` | Replacing previously whiteouted base destination tree exposes incoming overlapping dir but keeps destination-only and stale overlapping descendants deleted. |
| `TestRenameDirectoryRejectsDestinationChildCreatedDuringHydration` | While source-file hydration blocks, `Mkdir("dst/concurrent")` succeeds concurrently with rename because both hold compatible resolver read guards. After hydration, `Overlay.RenameTree` locks the overlay, observes the new destination child, and returns already-exists; source and concurrent destination remain, while `dst/a.txt` stays absent. |

## Dependencies and interfaces

Use production `overlay::Store` for persistent move semantics (SQLite, delete entries) in rename cases; fake stores only for focused task/hydration behavior. Use temporary cache files to assert byte content. The generation-aware snapshot fake must satisfy the entire canonical `SnapshotStore`; hydration fake must satisfy `Hydrator`. `FileHandle` invalidation is a consumer contract with `fuse_unix.rs`; if plan ownership shifts, preserve the test at the adapter boundary rather than dropping it.

## Ownership, concurrency, and errors

Tests own all temp files and close overlay/database/file handles. Synchronization uses channels/barriers with bounded timeouts to fail instead of deadlock. Hydration failure must precede any persistent overlay mutation. SQLite state assertions inspect all entries, including absence. Tests use ASCII fixture contents for readability but do not imply text conversion is allowed in production.

## Implementation steps

- [ ] Port fake canonical hydrator/snapshot/overlay helpers and barriers.
- [ ] Port prefetch filtering, metadata, priority cap and stable selection assertions.
- [ ] Port file-handle cache reuse, generation invalidation, and overlapping write behavior.
- [ ] Port real-store directory move, hydrate-before-mutate failure/retry, replacement tombstone, and concurrent destination child cases.
- [ ] Run provisional `cargo test fusefs::ops_tests`; provision a Linux-FUSE mounted integration separately using [Linux FUSE Docker validation](../linux-fuse-docker.md), and native macFUSE on macOS. These source tests themselves do not mount FUSE.
- [ ] Acceptance requires exact source/destination contents and absence assertions after both successful and failed rename.

## Validation and acceptance

Go reference: `go test ./internal/fusefs -run 'Test(PrefetchDir|FileHandle|RenameBaseDirectory|RenameDirectory)'`; Rust command provisional. Review Focus: the copy barrier permits a read during promotion; failed hydration leaves zero overlay entries; concurrent destination creation succeeds during hydration and is rejected by `RenameTree`'s locked final destination check; replaced destination descendants stay masked. No tests are claimed as run.

## Boundary questions for phase 2

Decide home for file-handle cache behavior test with adapter tests. Confirm real overlay test support and async/cancellation strategy for blocking fake hydration in the Rust harness.
