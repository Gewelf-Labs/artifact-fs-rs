# internal/overlay/store_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M2](../milestones/m2.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Port persistent overlay behavior tests, including legacy SQLite migration, copy-on-write, rename provenance, directory replacement, reconciliation races, and backing-file persistence.
**Architecture:** Rust unit/integration tests against the actual SQLite overlay module using disposable DB/cache directories and real backing files; no FUSE mount.
**Tech Stack:** Rust test framework, temp filesystem fixtures, SQLite API chosen with shared meta plan.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and `internal/overlay/store_test.go`.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

- Source is platform-neutral and has no build tag. Candidate destination `src/overlay/store.rs` unit tests or `tests/overlay_store.rs` where private DB access is exposed through a narrow test-only hook.
- Every test uses a temp OverlayDir, SQLite path, and cache path; preserve reopen and multi-connection semantics. There are no benchmarks.
- Anchors: fixtures/create/mode/reconcile 16-320; writes/remove/file rename 322-521; dir/tree rename 523-908; tree cleanup/chained reconcile 909-1136; COW/mode/time/size/list 1138-1356; commit reconciliation/helpers 1357-1491.

## Behavioral contract and source coverage

| Test/helper | Rust mapping and concrete assertion |
|---|---|
| `testStore` (16-33) | Create isolated repo config, cache, DB, open store and guarantee close. |
| `cacheTestBlob` (35-40) | Write fixture bytes under exact object OID in blob cache. |
| `TestCreateAndGet` (42-61) | Create row is kind create/path hello.txt; Get returns it with a nonempty backing path. |
| `TestCreateSymlinkReconcilesAfterCommit` (63-96) | Inline target and symlink type/size/no backing; when base symlink blob OID matches target, reconcile removes overlay entry. |
| `TestSetModePreservesUncommittedModeAndReconcilesCommittedMode` (98-145) | chmod modifies Git mode and backing to 0100755; base 0100644 keeps pending change; base 0100755 removes it. |
| `TestReconcilePreservesUnstagedModeAfterContentCommit` (147-183) | Commit content OID while base mode remains 0100644; retain overlay mode 0100755 rebased to new OID and source mode 0100644. |
| `TestReconcileDoesNotDeleteConcurrentModeChange` (185-229) | Second DB connection chmods between reconcile scans; guarded SQL must preserve 0100755 row. |
| `TestRenameBaseSymlinkReconcilesAfterCommit` (231-286) | Promote base symlink, rename with source whiteout/destination symlink and cleared destination source OID; preserve rename until commit, then remove both rows when new base represents destination. |
| `TestNewBackfillsOverlayMetadata` (288-320) | Simulate missing source_mode and zero ctime; reopen, source_mode backfilled from mode and ctime becomes nonzero. |
| `TestWriteAndRead` (322-350) | Write exact `hello` bytes, report 5 bytes, update size and paired mtime/ctime without time moving backward. |
| `TestRemoveCreatesWhiteout` (352-366) | Remove stores visible delete-kind row rather than deleting metadata row. |
| `TestRenameDBFirst` (368-426) | File row moves to rename at destination, source whiteout exists; destination backing contains exact content and size; user mtime persists, rename ctime independently advances, whiteout time does not inherit mtime. |
| `TestRenameSamePathNoop` (428-445) | Existing source same-path rename leaves live create row and no whiteout. |
| `TestRenameThenRecreateSourceUsesDistinctBacking` (447-477) | After rename then recreate source, new source backing differs from destination and destination retains `renamed` bytes. |
| `TestRenameSameMissingPathReturnsNotExist` (479-486) | Missing source returns NotExist even when old/new paths match. |
| `TestRenameCreateRemainsCreateAcrossReconcile` (488-521) | Local create moved to kept path remains create, has no source row/whiteout, survives absent-base reconcile. |
| `TestRenamePreservesDirectoryKindAndRepairsMode` (523-558) | Rename malformed zero-permission Git tree directory; preserve mkdir kind/type and set row/backing permissions 0755. |
| `TestRenameMovesNonEmptyOverlayDirectory` (560-600) | Move all directory descendants and preserve nested file bytes; old overlay paths disappear and destination paths are live. |
| `TestRenameTreeWhiteoutsEveryTrackedSourcePath` (602-652) | Source tracked root/file/deleted/symlink paths become delete rows; tracked modified child becomes rename with original target; local created child stays create; moved tracked symlink retains target but clears source OID; deleted child is not recreated. |
| `TestRenameTreeReplacesEmptyOverlayDestination` (654-679) | Replace empty overlay dir; remove replaced directory backing and expose incoming child. |
| `TestRenameTreeRejectsNonEmptyOverlayDestinationWithoutMutation` (681-719) | Return Exists, preserve source/destination row sets and destination child bytes, do not create moved child. |
| `TestRenameTreeAllowsDeletedDestinationDescendants` (721-747) | Destination tombstone may be replaced; moved child exists and old destination tombstone is gone. |
| `TestRenameTreeKeepsReplacedBaseDescendantsHidden` (749-793) | Preserve tombstones for replaced base paths not overlapped by incoming tree; incoming overlapping directory and file win. |
| `TestRenameTreePersistsAcrossReopen` (795-861) | Close/reopen after moving; source whiteouts, moved subtree, replaced descendant tombstone, and local backing bytes all persist. |
| `TestRenameTreeReconcilesAcrossBaseChange` (863-907) | Destination dir now in base clears overlay root; tracked child remains rename to original source and rebases source OID/mode; source whiteout remains. |
| `TestRenameOverlayDirectoryIgnoresDeletedDescendants` (909-938) | Remove source child tombstone during dir rename; unrelated sibling-like `axb` tombstone remains, guarding component prefix/LIKE behavior. |
| `TestRenameOverlayDirectoryCleansUTF8DeletedDescendants` (940-961) | UTF-8 directory's deleted child tombstone is removed after rename. |
| `TestRenameOverlayDirectoryDoesNotDependOnDestinationBackingPath` (963-985) | Source deleted descendant cleanup and directory move succeed without a destination backing path. |
| `TestRenameChainPreservesOriginalSourceForReconcile` (987-1028) | a→b→c retains original target a; reconcile with a still present preserves final rename and original target. |
| `TestReconcilePreservesDivergentRenameAcrossBaseChange` (1030-1061) | If source OID changes but source remains, retain destination rename rebased to new OID and keep source whiteout. |
| `TestReconcileKeepsRenameWhenIdenticalSourceStillExists` (1063-1093) | Even byte-identical destination/source base rows do not clear rename while original source still exists. |
| `TestReconcilePreservesDivergentChainedRenameAndRemovesIntermediateWhiteout` (1095-1136) | For a→b→c with changed source and new base b, retain c rename rebased to a's new OID, retain a whiteout, remove intermediate b whiteout. |
| `TestEnsureCopyOnWritePreservesSize` (1138-1168) | COW copies cached `payload`; both returned and persisted size equal 7. |
| `TestMkdir` (1170-1181) | Directory row exists as mkdir kind. |
| `TestMkdirNormalizesGitTreeMode` (1183-1197) | Git tree mode 040000 becomes 0755. |
| `TestMkdirPreservesExplicitZeroMode` (1199-1213) | Explicit zero mode remains zero. |
| `TestSetMtimeRepairsGitTreeDirectoryMode` (1215-1248) | SetMtime repairs row/backing 0755 for malformed zero-permission Git tree mode. |
| `TestRenameRepairsDirectoryModeBeforeCommitting` (1250-1272) | Missing backing makes repair fail; source row remains and destination is not committed. |
| `TestTruncateUpdatesSizeAndTimes` (1274-1305) | Truncate to size 2 updates metadata and replaces caller-set mtime, with mtime=ctime. |
| `TestDirtyCount` (1307-1327) | Empty count 0, two live entries 2, deleting one leaves 1 because delete rows are excluded. |
| `TestListByPrefix` (1329-1355) | Include src/a.go and src/b.go, exclude srclib/c.go and root readme. |
| `TestReconcileAfterCommit` (1357-1402) | Remove changed-and-committed modify, committed create, and whiteout for absent base. |
| `testBlobOID` (1404-1409) | Compute SHA-1 Git blob OID from `blob {len}\0` plus bytes; use byte input. |
| `TestReconcileKeepsValidEntries` (1411-1452) | Keep uncommitted modify with same source OID, local-only create, and whiteout for still-present base. |
| `TestReconcileNilLookup` (1454-1466) | Nil lookup succeeds as no-op and preserves row. |
| `TestSetMtime` (1468-1491) | Persist caller mtime exactly; ctime remains nonzero and independently generated. |

## Dependencies and interfaces

- Test the real Rust `Store`/SQLite schema. Keep test helpers internal or expose no production-only test API; SQL direct mutations in migration/concurrency cases should use the same test DB connection.
- The canonical model types and shared `meta` setup are required. Do not mock database mutations for transaction/reopen cases.
- Base lookups are deterministic fixtures returning `BaseNode` and presence. Use temp files whose paths correspond to OIDs exactly as the source does.

## Ownership, concurrency, and errors

- Each fixture owns and closes its store(s); backing files remain available across store reopen. A second store opened on the same DB is required to expose cross-connection reconcile conflict behavior.
- Use exact content bytes and OID computations, even where current tests print strings for diagnostics. Verify backing cleanup and persistence explicitly.
- Error checks should distinguish NotExist and Exists. Failed tree rename must leave source/destination metadata unchanged.

## Implementation steps

- [ ] Port every row above as an individually named test; preserve all multi-step base changes and before/after state assertions.
- [ ] Keep helper equivalents `testStore`, `cacheTestBlob`, `testBlobOID`; use deterministic fixture values, temp DB/cache, and guaranteed close.
- [ ] Add fault-injection only where available to assert SQL rollback leaves backing references valid; no additional abstraction solely for tests.
- [ ] Narrow validation: provisional `cargo test overlay::store --lib`; no mount or Docker required.
- [ ] Integration check with Engine/reconcile consumer verifies FUSE-visible overlay semantics after file and directory rename and base generation transition.

## Validation and acceptance

- Go reference command: `go test ./internal/overlay`. Rust acceptance requires every named case above, clean reopen behavior, durable rows and backing contents, and concurrency protection against losing mode update.
- No tests were run for this plan. Linux FUSE consumer acceptance follows [Linux FUSE Docker validation](../linux-fuse-docker.md); these storage tests need only temporary local filesystem/SQLite.
- **Review Focus:** mismatch between SQL rows and backing files on failure; rename chain provenance; directory tombstone semantics; reconcile races; explicit zero permission preservation.

## Boundary questions for phase 2

- Decide what minimal test visibility permits transaction rollback/fault injection without exposing DB internals in production API.
- Confirm same-path rename's existence-before-no-op behavior and wildcard-like path compatibility remain explicit.
