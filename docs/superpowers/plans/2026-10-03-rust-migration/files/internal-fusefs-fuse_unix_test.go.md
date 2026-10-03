# internal/fusefs/fuse_unix_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M5](../milestones/m5.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Preserve the Unix adapter's metadata, inode, open-handle, mutation, hydration, concurrency, and readdir-plus unit coverage in Rust.
**Architecture:** Port as Rust unit tests beside `fusefs::unix`, using existing canonical model fixtures and focused fake hydrator/snapshot/overlay implementations. Real kernel mount behavior is separate.
**Tech Stack:** Rust unit-test framework and std filesystem/tempdir support; FUSE request records from the crate selected after review.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and `internal/fusefs/fuse_unix_test.go`.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

- Source build constraint `!windows`; move tests to provisional `src/fusefs/unix.rs` test module or `tests/fusefs_unix.rs` with necessary internal visibility. Run on Linux/macOS only.
- No production changes or kernel mounts are made by this source test file. It uses temporary regular files and in-memory fakes.
- Source anchors: metadata/handle basics 18-189; inode move and rename errors 191-334; namespace gate 336-384; root and hydration attrs 386-567; readdir-plus 569-683; `fakeLookupHydrator` fixture 685-723.

## Behavioral contract and source coverage

| Test/helper | Required Rust disposition and assertions |
|---|---|
| `TestInodeAttrsPreservesSeparateTimes` (18-32) | Unit test: atime and mtime equal supplied mtime; ctime equals independently supplied ctime. |
| `TestInodeAttrsPreservesExplicitZeroDirMode` (34-44) | Unit test: explicit permission mode zero stays zero; directory type bit remains set. |
| `TestGitFileAttrsUsesOneTimestamp` (46-56) | Synthetic `.git` attrs have nonzero atime/mtime/ctime and all use the same timestamp. |
| `TestRootInodeAttributesDoNotRequireResolver` (58-71) | Construct adapter with no resolver/engine; root getattr succeeds, mode is directory, size is nonzero placeholder. |
| `TestDetachedFileHandleRemainsReadableWritableAndSyncable` (73-105) | Open temporary file read/write, unlink pathname, mark handle detached, write `after!`, read exact six bytes, sync, then release successfully. Also assert descriptor remains owned until release. |
| `TestWriteThroughOpenedBaseHandlePromotesAndWrites` (107-134) | Lookup/open base `file.txt`, write `local`, assert overlay receives exactly one write and exact bytes. |
| `TestSetInodeAttributesAppliesExecutableBit` (136-163) | Set mode 0755; returned attrs expose 0755 and overlay entry mode is Git regular executable 0100755. |
| `TestCreateAndReadOverlaySymlink` (165-189) | Create relative symlink `README.md`, returned mode has symlink type, readlink returns identical target. |
| `TestMoveInodePathPreservesSourceIdentityAndStalesReplacement` (191-220) | Rename inode path collision: source ID owns destination, source remains non-stale at new path, replaced inode returns ESTALE; forgetting replaced ID does not remove source mapping. |
| `TestMoveInodePathRewritesDirectoryDescendants` (222-271) | Move directory and nested child paths, keep prefix sibling `source-other` stable; stale destination directory and child; path mapping resolves to source child; forgetting replaced child does not erase it; open directory and file handle paths are rewritten. |
| `TestRenameReturnsNativeErrorsBeforeMutatingOverlay` (273-334) | Table cases directory over file→ENOTDIR, file over dir→EISDIR, missing same path→ENOENT; moving a directory under its own child→EINVAL; every rejected rename leaves overlay empty. |
| `TestInodeAndHandleCreationWaitForNamespaceMutation` (336-384) | For lookup, opendir, readdirplus, open, setattr, mkdir, and rmdir, hold exclusive namespace gate; operation cannot finish until release and then completes within bound. Use deterministic synchronization in Rust. |
| `TestRootInodeAttributesUseStableResolverAttrsWhenReady` (386-414) | Root attrs with ready resolver use commit timestamp on repeated calls; ctime remains stable across calls. |
| `TestLookUpInodeHydratesUnknownSizeBaseFileAttributes` (416-443) | Unknown base file lookup reports hydrator's size (12) and invokes ensure exactly once. |
| `TestGetInodeAttributesHydratesUnknownSizeBaseFileAttributes` (445-477) | After lookup, reset fake counter; getattr reports size 12 and hydrates exactly once. |
| `TestGetInodeAttributesHydrationFailureReturnsEIO` (479-505) | Hydration error during getattr maps exactly to EIO. |
| `TestLookUpInodeResolvesUnknownBaseAttributeSizes` (507-567) | Retain subtests: known zero-size file returns 0/no hydration; overlay file returns overlay size 3/no hydration; base directory gets 4096/no hydration; unknown base symlink size is target byte length and calls `ReadBlob` once/no `EnsureHydrated`. |
| `TestReadDirPlusUsesReaddirMetadataWithoutHydration` (569-598) | Read-plus emits bytes, does not hydrate known-size child, and allocates its inode from supplied directory metadata. |
| `TestReadDirPlusDoesNotHydrateUnknownSizeBaseFile` (600-627) | Unknown-size entry is emitted without triggering hydration; preserve size state rather than forcing resolution. |
| `TestReadDirPlusUsesOpenDirGeneration` (629-656) | Open at generation 1, advance resolver to 2, readdir-plus lists `old.txt`, does not allocate `new.txt`. |
| `TestReadDirPlusDropsLookupWhenEntryDoesNotFit` (658-683) | One-byte destination emits zero bytes; child lookup ref allocated during encoding is rolled back, including no leaked `.git` inode lookup in this fixture. |
| `fakeLookupHydrator` (685-723), methods `Enqueue` (694), `EnqueueBatch` (696), `EnsureHydrated` (698), `OpenHydrated` (706), `ReadBlob` (715), `QueueDepth` (723) | Rebuild an in-memory hydrator implementing the canonical `model::Hydrator` contract. Track ensure/read calls, return configurable size/path/data/error, open file for `OpenHydrated`, queue depth zero. No-op enqueue methods remain observable as no-op fixture behavior. |

## Dependencies and interfaces

- Tests exercise proposed `ArtifactFuse` operation methods, `inodeAttrs`, `gitFileAttrs`, `allocInode`, `moveInodePath`, `moveOpenHandles`, and the canonical resolver/engine/model contracts. Avoid shadow subset traits.
- Fake snapshot and overlay are shared fixtures from neighboring tests; coordinate fixture ownership rather than duplicating or changing their signatures without phase-2 review.
- Temporary file tests require local filesystem semantics for open descriptors surviving unlink. This is available on supported Unix targets and is not equivalent to testing the FUSE kernel mount.
- Include assertions for native errno identity and overlay side effects, not only error messages.

## Ownership, concurrency, and errors

- Fakes are test-owned and may use interior mutability for call counters; tests must not introduce concurrent access unless exercising the namespace gate.
- Detached descriptor test must keep the descriptor alive after pathname unlink and release it once. Never replace this with reopening by path.
- Preserve errno expectations exactly: ENOTDIR, EISDIR, ENOENT, EINVAL, ESTALE, and EIO in named cases. Distinguish no-hydration from a hydration returning zero.
- Use barriers/channels to assert gate ordering; avoid a flaky race that only infers blocking from short sleep.

## Implementation steps

- [ ] Port tests in the table, retaining all cases and subcases individually; include explicit assertions around descriptor lifetime and inode map after forgotten replacement.
- [ ] Port `fakeLookupHydrator` as a canonical hydrator fake and reuse snapshot/overlay fixtures already owned by fusefs test modules.
- [ ] Add no-mount tests for base handle cache generation invalidation and cache descriptor close on `ReleaseFileHandle` if the existing Rust cache API makes those testable without mirroring implementation.
- [ ] Narrow validation: provisional `cargo test fusefs::unix --lib` on Linux and macOS; all unit tests pass without `/dev/fuse`.
- [ ] Real-consumer integration uses the core adapter plan and [Linux FUSE Docker validation](../linux-fuse-docker.md): require Linux mount preflight and actual mount assertions, rejecting required-test skips; macOS uses a native macFUSE run.

## Validation and acceptance

- Go reference: `go test ./internal/fusefs` on Unix. Do not count Go pass as Rust pass.
- Rust acceptance: every test/helper row has a named test or explicit shared fixture disposition, all errno and side-effect assertions pass, and temporary file descriptors close cleanly.
- Linux kernel tests require Docker `/dev/fuse` passthrough and mount permission/capability; fail the environment preflight and reject required-test skips per the shared guide. macOS mount tests require native macFUSE. This source file's unit cases need neither environment.
- **Review Focus:** exact open file object after unlink/overwrite; rename collision lookup counts; operation gate deterministic behavior; unknown-size hydration counts and readdir-plus not hydrating.

## Boundary questions for phase 2

- Decide whether these unit tests live inline or in an integration test module while retaining access to private inode/handle helpers.
- Reconcile fake hydrator reuse with `readsymlink_unix_test.go` and the canonical hydrator signature.
