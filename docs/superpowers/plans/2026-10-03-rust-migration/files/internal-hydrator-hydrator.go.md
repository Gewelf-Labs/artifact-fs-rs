# internal/hydrator/hydrator.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M4](../milestones/m4.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Port asynchronous, deduplicated blob hydration with cache verification, bounded blob reads, cancellation, and size/metadata notification.
**Architecture:** Provisional `src/hydrator/service.rs` implementing the canonical `model::Hydrator` contract. One service owns priority queue, queued/active maps, inflight fetch/verifier waiters, workers, verified file identities and stop lifecycle. Git operations remain behind `BlobFetcher`/canonical gitstore contract.
**Tech Stack:** Rust standard library files, locks, atomics/channels and timers; existing shared Git adapter; exact runtime/channel API awaits crate boundary review.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and `internal/hydrator/hydrator.go`.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

- Platform-neutral production source. Candidate `src/hydrator/service.rs`; cache/read tests and benchmark source are separate plan documents.
- Anchors: fetch/service/result state 17-56; construction/start/stop/queue/EnsureHydrated 58-232; verified open and bounded reads 234-334; cache validation and singleflight verification 336-473; queue depth/workers/step 475-600; key/path/task/priority/heap 602-689.

## Behavioral contract and source coverage

| Symbols | Responsibility mapping |
|---|---|
| `BlobFetcher`, `OnHydratedFunc`, `Service`, `ErrStopped`, `result`, `verifyResult` (17-56) | Existing fetch contract supplies stream-to-cache with size, bounded in-memory blob reads, and OID verification. Preserve canonical hydrator interface and callback `(RepoID, OID, size)`. Service records queued max-priority tasks; two inflight waiter maps; started/stopped state; single stop channel; bounded work-ready signal; verified file identity and active task map. |
| `New`, `SetOnHydrated`, `signalWork`, `Start`, `Stop` (58-115) | Initialize maps/channels. Callback replacement uses mutex. Signal is coalesced/nonblocking. Start once, no-op if stopped/already started, spawn requested workers. Stop exactly once: mark stopped, close stop signal, resolve fetch and verify waiters with `ErrStopped`, clear queued state, then join background workers/verifiers. |
| `Enqueue`, `EnqueueBatch`, `enqueueLocked` (117-168) | Ignore after stop; batch empty is no-op. Queue key is repo ID + object OID, so duplicate paths/OIDs share work. Active task is not requeued. Queued duplicate upgrades only when priority strictly increases, replaces task metadata, and fixes heap. New task added once and signals workers. |
| `EnsureHydrated`, `joinInflight`, `awaitHydration` (170-232) | Return stopped error after stop. Join active/pending request first; otherwise validate current cache. On miss register waiter under lock and ensure one explicit-read queued task at priority 1000. Cancellation removes only this waiter's channel and returns caller context error; result returns cache path/size or fetch error. Double-check under mutex closes race between cache check and concurrent task registration. |
| `OpenHydrated` (234-261) | Ensure then open cache file and stat that handle; only return a descriptor whose open-file identity matches verified cache record. Missing file clears record and retries; other open/stat errors return; changed/replaced unverified file closes descriptor and retries until context cancellation. Returned `os.File` pins that verified object even if cache path is replaced afterward. |
| `ReadBlob` (263-308) | Reject negative max; known size > max yields `ErrBlobTooLarge` without fetch. If cache file exceeds max, call bounded `BlobFetcher.ReadBlob` directly without verifying or modifying oversized cache. Otherwise validate cache, open/stat verified file and read no more than max+1, reject over-limit or size mismatch; fall back to bounded fetch when missing/invalid. Keep data as bytes. |
| `readCachedBlob`, `readCachedBlobFrom` (310-334) | Reject declared size above max, open file when needed, read at most max+1 bytes, return `ErrBlobTooLarge` beyond bound and a short/cache-size error unless exact expected size. Close owned path-opened file; caller-owned handle remains caller responsibility. |
| `validateCachedBlob` (336-379) | Missing cache is invalid, other stat errors propagate. Known expected size mismatch clears verification and requests refetch. Reuse verification only for same identity/size/mtime; otherwise singleflight `VerifyBlob`. Caller cancellation propagates, non-cancellation verify errors return cache miss while keeping file, false result clears record. Restat after verify and reject replacement during verification. Remember only same verified file. |
| `isVerified`, `sameFileInfo`, `rememberVerified`, `clearVerified` (381-409) | Guard verified map by service mutex; file identity is same underlying file plus exact size and mtime. Identity drift clears prior state. |
| `verifyBlobOnce`, `awaitVerification`, `runVerification` (411-473) | Reject after stop; singleflight per repo/OID and count background work only for leader. Leader verification uses a context canceled by stop; successful verify restats path and rejects replaced inode. Store verified identity on success; take waiters under mutex and notify after unlock. A follower cancellation removes only its own waiter; it does not cancel leader. |
| `QueueDepth`, `worker`, `step` (475-573) | Count queued items for repo (active excluded). Worker waits for stop or coalesced work signal and drains queue, re-signaling so peers can help. Step pops by priority/age, removes queued marker, skips duplicate active key, marks active, validates cache first; successful cache hit completes waiters and notifies callback. On miss create parent dir; fetch with 2-minute timeout and stop-linked cancellation. Fetch failure completes waiters with path-context error. If stopped after fetch, remove active without publishing. Otherwise remember resulting stat identity, complete waiters, and notify callback. |
| `taskBaseNode`, `notifyHydrated`, `finishHydration` (575-600) | Convert task metadata to base node; snapshot callback under mutex and invoke outside; take active waiters/remove active under lock, then notify. |
| `taskKey`, `cachePathFor`, `explicitReadTask` (602-621) | Key combines repo ID and OID; cache file is `BlobCacheDir/OID`; explicit read task copies path, OID, size state/bytes, priority 1000, reason and current enqueue timestamp. |
| Priority constants, `ClassifyPriority`, `isCodeExtension` (623-657) | Preserve exact tiers: explicit 1000, sibling 800, bootstrap 700, likely text 500, nearby code 400, binary 100. Basenames README/README.md/LICENSE/Makefile/.gitignore and listed ecosystem manifest files bootstrap; code extension set listed in source gets likely-text; image/archive/video extensions get binary; default nearby. Extension matching is case-sensitive as source. |
| `taskItem`, `priorityQueue`, `Len`, `Less`, `Swap`, `Push`, `Pop` (659-689) | Heap orders descending priority, then earlier enqueue timestamp; swaps maintain item index for `heap.Fix`; push assigns index; pop removes last heap element. Rust BinaryHeap adapter must provide upgrade-in-place or remove/reinsert preserving exactly one task per key. |

## Dependencies and interfaces

- `BlobFetcher` is the local Go interface; Rust should instead implement the existing canonical `model::Hydrator` and call canonical gitstore APIs, without adding a competing subset trait. Proposed `ensure_hydrated(ctx: &Context, repo: &RepoConfig, node: &BaseNode) -> Result<(CachePath, i64), Error>`, `open_hydrated(...) -> Result<(File, i64), Error>`, `read_blob(..., max_bytes: i64) -> Result<Vec<u8>, Error>`, `enqueue(task: HydrationTask)`, `enqueue_batch(Vec<HydrationTask>)`, `queue_depth(RepoId)->usize`.
- Internal fetch boundary should stream to the cache for `BlobToCache`; never convert blob bytes to text. `ReadBlob` intentionally owns a bounded `Vec<u8>` only for symlink-sized/bounded reads.
- Context/cancellation must reach foreground cache verification and waiter registration. Background fetch itself is bounded to two minutes and canceled by service stop. Callback is daemon/snapshot consumer and executes outside lock.
- Cache verification identity uses file identity, length, and modification timestamp. Open descriptor pinning is needed so callers retain the verified file if a later fetch replaces path.

## Ownership, concurrency, and errors

- Mutex protects all queue maps, active/inflight states, callback and verified cache records. Do not do Git, filesystem streaming, callbacks, or blocking sends while holding it. Waiter lists move out under lock and complete after unlock.
- Distinguish caller cancellation from stop (`ErrStopped`), fetch errors (wrapped with task path), verify errors (foreground validate treats non-cancel errors as cache miss), short read, oversized blob, and cache I/O errors.
- Dedup key includes repository ID plus OID. Same OID in different repos is separate work and cache verification state.
- Stop cancels verifier and fetch work and waits for registered workers/verifiers. Rust worker task ownership must prevent a late result from being published after stop.
- Priority queue uses enqueue timestamp tie-break. `EnqueueBatch` may signal multiple times, but bounded/coalesced channel limits wakeup buildup.

## Implementation steps

- [ ] Port state and priority ordering; add deterministic queue tests for priority upgrade and FIFO among equal priorities.
- [ ] Implement singleflight fetch/cache verification and per-waiter cancellation. Establish with `TestEnsureHydratedJoinsActiveFetch`, `TestEnsureHydratedVerifiesUnknownCacheHitOnce`, `TestEnsureHydratedVerificationIgnoresLeaderTimeout` and `TestStopWaitsForWorkerAndRejectsLaterWork` from test plan.
- [ ] Implement cache verification file identity and pinning; assert known-size mismatch refetch, unknown-size verify hit, changed inode/mtime invalidation, replacement-during-verify rejection and pinned descriptor.
- [ ] Implement bounded `ReadBlob` and exact-size cache reads, preserving oversized-cache fast path without verification/deletion.
- [ ] Implement worker start/stop, backlog wakeups, cache-hit callback, 2-minute stop-aware fetch, and callback outside lock.
- [ ] Narrow validation after crate creation: `cargo test hydrator --lib`; use stress repetitions for singleflight/stop only after deterministic barrier-based tests pass.
- [ ] Consumer integration: FUSE attr lookup of unknown-size file invokes hydration then gets exact size; symlink read uses bounded blob read; daemon stop returns only after worker exit.

## Validation and acceptance

- Go reference: `go test ./internal/hydrator`; tests and benchmark in Go are not Rust coverage. Rust unit acceptance follows named cases in both adjacent plans.
- Preserve test env independence: ordinary unit tests use fake fetcher and temp files; Git-backed benchmark creates a local repo and requires `git` executable. No live remote.
- **Review Focus:** stale cache verification across atomic replacement, exact one fetch/verifier under concurrency, canceled followers not canceling leader, Stop waiter completion/no later queue, known/unknown size bound behavior, and binary-safe streaming to disk.

## Boundary questions for phase 2

- Confirm which shared canonical gitstore interface owns streaming, bounded `ReadBlob`, and `VerifyBlob`; do not retain `BlobFetcher` as a second production interface unless it's established as canonical.
- Decide thread-per-worker versus async runtime based on daemon architecture while preserving stop/join and cancellation semantics.
- Agree path identity representation across model, cache and OS-native paths; OID remains text key.
