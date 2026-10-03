# internal/hydrator/hydrator_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M4](../milestones/m4.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Preserve hydrator scheduling, cache verification, singleflight, cancellation, descriptor pinning, and bounded-read regression coverage.
**Architecture:** Unit tests beside the Rust service, using temporary cache files and a synchronized fake fetcher implementing the canonical boundary. No real FUSE or remote repository.
**Tech Stack:** Rust unit-test framework, temp files, barriers/channels, standard library byte vectors and filesystem identities.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and `internal/hydrator/hydrator_test.go`.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

- Platform-neutral source, candidate tests inside `src/hydrator/service.rs` private module or `tests/hydrator.rs` with test-only inspection hooks.
- Source fixtures use temp cache, fake fetcher and barriers; several cases currently run in parallel. Rust tests should avoid shared temp state.
- Anchors: priority/basic cache cases 17-202; inflight/dedupe/worker and verification timeout 204-385; verify/replacement/pin/short-read/stop 387-584; bounded `ReadBlob` 586-654; helpers/fake 656-774.

## Behavioral contract and source coverage

| Test/helper | Rust mapping and assertions |
|---|---|
| `TestClassifyPriority` (17-27) | README.md priority >= bootstrap; src/main.go >= likely text; assets/logo.png <= binary tier. |
| `TestEnsureHydratedRefetchesTruncatedKnownBlob` (29-66) | Known 7-byte node with 3-byte cache refetches once; exact cache path, returned size and replacement bytes `content`. |
| `TestEnsureHydratedUsesValidKnownBlobCacheHit` (68-97) | Exact known-size cache hit returns path/size and performs zero fetches. |
| `TestEnsureHydratedUsesValidUnknownSizeCacheHit` (99-128) | Unknown-size cache is verified once, returns actual size/path, no fetch. |
| `TestEnsureHydratedRefetchesUnknownSizeCacheHit` (130-157) | Invalid unknown-size cache is refetched once and returns fetched size. |
| `TestEnsureHydratedVerifiesUnknownCacheHitOnce` (159-202) | Eight concurrent callers share one blocked verification, all succeed, verifier count 1, fetch count 0. |
| `TestEnsureHydratedJoinsActiveFetch` (204-242) | One blocked leader plus eight followers all succeed after release; only one fetch. |
| `TestEnqueueDedupesAndUpgradesPriority` (244-265) | Duplicate low enqueue and batch do not increase depth above 1; higher bootstrap replaces queued path/priority despite later timestamp. |
| `TestQueuedHydrationUsesValidCacheHit` (267-314) | Queued known valid cache not fetched, verified once, callback fires, exact cache bytes remain unchanged. |
| `TestQueuedHydrationWakesWorkersForBacklog` (316-339) | Four queued unique OIDs wake four workers/fetches while blocked; after release service becomes idle. |
| `TestEnsureHydratedVerificationIgnoresLeaderTimeout` (341-385) | Leader caller times out while shared verifier blocks; follower with longer deadline still succeeds after release; exactly one verification. |
| `TestValidateCachedBlobKeepsFileOnVerifyError` (387-429) | Verify error returns miss/size 0 but leaves file; subsequent successful verification accepts same file and exact size. |
| `TestEnsureHydratedRevalidatesChangedCacheFile` (431-467) | First known cache hit verifies; after same-path contents/mtime change, verification runs again and invalid result triggers one refetch. Exact verify count 3, fetch count 1. |
| `TestValidateCachedBlobRejectsReplacementDuringVerification` (469-507) | Atomically replace path while verification is blocked; result must be non-error cache miss, never trust the replacement. |
| `TestOpenHydratedPinsVerifiedCacheFile` (509-537) | Open verified descriptor, replace pathname atomically, descriptor still reads original `content`. |
| `TestReadCachedBlobRejectsShortRead` (539-547) | Expected size 10 with file `short` returns error. |
| `TestStopWaitsForWorkerAndRejectsLaterWork` (549-584) | Stop remains blocked while fetcher is blocked, returns after fetch released, later ensure returns `ErrStopped`, enqueue depth remains zero. |
| `TestReadBlobRejectsKnownOversizedWithoutFetch` (586-604) | Known size 6 over max 5 gives `ErrBlobTooLarge`, no stream fetch and no bounded-read call. |
| `TestReadBlobUsesBoundedFetcherForUnknownSize` (606-624) | Unknown-size target over max uses one bounded read, no stream-to-cache fetch, returns `ErrBlobTooLarge`. |
| `TestReadBlobSkipsVerificationForOversizedCache` (626-654) | Oversized cached path remains on disk; bounded fetch returns `ok`; no VerifyBlob, one ReadBlob. |
| `waitForFetchCalls` (656-666) | Test-only bounded wait until call count reaches minimum or fail at two-second timeout. Prefer channel barrier if fake supports it. |
| `waitForHydratorIdle` (668-687) | Test-only wait until repo queue and active work both empty; fail bounded. |
| `fakeBlobFetcher` (689-705) | Configurable payload, counters, errors, start/release barriers and fetch delay. |
| `BlobToCache` (707-727) | Count calls; signal/wait as configured; create parent and write exact payload to destination; return byte size. |
| `ReadBlob` (729-740) | Count calls; configured error wins; otherwise reject payload above max with `ErrBlobTooLarge` or return exact bytes. |
| `VerifyBlob` (742-756) | Count, optionally barrier, then return configured error or bool. |
| `Calls`, `ReadBlobCalls`, `VerifyCalls` (758-774) | Return each counter under fake lock. |

## Dependencies and interfaces

- These are Rust behavior tests for `New`, canonical hydrator methods, cache validator and worker state. Tests may inspect private state only where the Go test does (queue priority and idle helpers); prefer behavioral counters for the rest.
- Fake must satisfy selected canonical model/gitstore boundary without production subset trait. Returned payloads stay `Vec<u8>` and cache writes remain exact bytes.
- Use atomic file replacement for identity tests; metadata-only mtime differences can be filesystem-granularity-sensitive, so tests should explicitly set a future timestamp as Go does.

## Ownership, concurrency, and errors

- Test threads own cloned result receivers; barrier release must happen even on assertion failure via scoped cleanup/RAII guard to avoid hangs.
- Distinguish `ErrStopped`, `ErrBlobTooLarge`, caller timeout, verify false/error, short-read error and I/O error. Unknown-size validation errors are cache misses except cancellation.
- Descriptor pin test must retain open handle across rename replacement, not reopen by path.

## Implementation steps

- [ ] Port each test/helper row as an individually named test or helper; keep count assertions and all expected bytes/paths.
- [ ] Build fake fetcher with thread-safe counters and deterministic start/release channels; avoid using sleep for concurrency synchronization.
- [ ] Port cache identity replacement and stop tests before stress tests; verify all spawned tasks are joined.
- [ ] Narrow validation after crate creation: `cargo test hydrator --lib`; all deterministic tests pass under repeated run.
- [ ] Consumer assertion: `fusefs` unknown-size lookup gets returned actual size, and symlink bounded read receives `ErrBlobTooLarge` without full cache write.

## Validation and acceptance

- Go reference: `go test ./internal/hydrator`. Rust pass must come from the Rust test suite; Go tests do not cover Rust internals.
- Unit tests need only local temp files. Git-backed benchmark requirements are documented separately in benchmark plan.
- **Review Focus:** no duplicate fetch/verification; canceled leader doesn't poison live follower; replacement during verify is rejected; verified open file survives path replacement; stop drains waiters/work; oversize never reads an unbounded object.

## Boundary questions for phase 2

- Decide whether private cache-validator tests stay inline or use narrow internal module visibility; do not add public API for tests.
- Reconcile fake fetcher reuse with canonical Git adapter test fixtures.
