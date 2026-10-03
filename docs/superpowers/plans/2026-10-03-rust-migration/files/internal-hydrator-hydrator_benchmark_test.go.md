# internal/hydrator/hydrator_benchmark_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M4](../milestones/m4.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Preserve opt-in performance measurements for async hydration, duplicate coalescing, cached prefetch, worker ramp-up, and the real Git store path.
**Architecture:** Port to Rust `benches/hydrator.rs` or ignored benchmark tests after crate/benchmark tooling choice. Keep synthetic and Git-backed benchmarks separate; collect allocations and fetch/verify metrics.
**Tech Stack:** Rust benchmark harness selected in phase 2, standard thread pool, local `git` executable for Git-store benchmark only.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and `internal/hydrator/hydrator_benchmark_test.go`.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

- Source has six `Benchmark*` declarations, three benchmark helpers and uses fake fetcher for five cases plus real `gitstore` for one. No benchmarks run by default in Go unless explicit benchmark invocation.
- Candidate destination `benches/hydrator.rs`; provisionally mark opt-in. Anchors: async 17-63; duplicate reads 65-97; queued duplicate 99-135; cached queued 137-179; worker ramp 181-213; Git-backed 215-260; helpers 262-337.

## Behavioral contract and source coverage

| Benchmark/helper | Rust disposition |
|---|---|
| `BenchmarkAsyncHydration` (17-63) | 4096 unique known-size nodes, 8 hydrator workers, 32 callers, small fake payload; report allocations and elapsed throughput, ensure/stop each iteration. |
| `BenchmarkAsyncHydrationDuplicateReads` (65-97) | 512 OIDs × 8 paths, 8 service workers, 32 callers, 100 µs fake fetch delay; measure singleflight/dedup scaling. |
| `BenchmarkQueuedDuplicatePrefetch` (99-135) | Queue 512 OIDs × 8 duplicate tasks at likely-text priority; start 8 workers, wait idle, stop; report fetches/op to show OID deduplication. |
| `BenchmarkQueuedCachedPrefetch` (137-179) | Seed 512 valid cache files; queue tasks and run 8 workers; report fetches/op and verifies/op, measuring cache verification path. |
| `BenchmarkQueuedPrefetchWorkerRamp` (181-213) | Eight unique delayed tasks with eight workers and 10 ms fetch delay; report fetches/op and worker ramp scheduling cost. |
| `BenchmarkAsyncHydrationGitStore` (215-260) | Create local Git repo with 2048 blobs, resolve HEAD/build tree index, assert exactly 2048 file targets, configure batch pool 8, run eight hydrator workers and 32 callers per iteration using fresh cache; close git store and remove worktree. No remote. |
| `hydrateBenchmarkNodes` (262-281) | Spawn callerWorkers consuming node jobs, call EnsureHydrated for each, report errors and join all callers. |
| `waitBenchmarkHydratorIdle` (283-302) | Poll queue entries for target repo and active map until both empty or 10-second failure. |
| `createBenchmarkGitRepo` (304-327) | Create temp repo, init/config local identity, write deterministic directories/files, `git add .`, commit, return workdir and `.git` path. |
| `runBenchmarkGit` (329-337) | Run Git with repo as cwd; fail benchmark including command/output on nonzero. Do not put credentials or remote URLs in args. |

## Dependencies and interfaces

- Requires service and canonical GitStore interface. Fake fetcher writes deterministic bytes; cache benchmark seeds exact bytes matching task size and verifier fixture returns true.
- Real repo benchmark's commits/OIDs must be generated from local Git, since it exercises ResolveHEAD/BuildTreeIndex and BlobToCache through gitstore. No external network or `AFS_E2E_REPO`.
- Preserve 8/32 concurrency shape and object counts unless phase-2 performance owner explicitly revises baselines.

## Ownership, concurrency, and errors

- Each iteration owns and stops a fresh service; Git store is shared read-only across benchmark iterations while cache path is refreshed. Worker/caller joins happen before Stop.
- Metrics must distinguish benchmark elapsed time/allocations from fetch and verification counts. Do not use correctness benchmark values as thresholds.
- Missing Git binary, failed repo setup, wrong target count or hydration error should fail the benchmark setup/run.

## Implementation steps

- [ ] Port all six named benchmark cases with same object/path cardinality, worker counts, payloads and delays.
- [ ] Port helpers and guarantee worker joining, service stopping, Git store close and temporary repo cleanup.
- [ ] Keep cached prefetch data byte-exact and report fetches/op plus verifies/op.
- [ ] Narrow validation after crate creation: `cargo bench --bench hydrator --no-run`; run benchmark only by explicit opt-in on a stable local machine.
- [ ] Compare output shape and metric names to source cases; use trend comparison, no brittle pass/fail timing threshold.

## Validation and acceptance

- Go benchmark baseline is opt-in and source benchmarks are not tests. Rust benchmark build validation is separate from unit tests.
- Git-backed case requires Git installed but not remote access. No Linux FUSE, Docker or SQLite mount required beyond local cache/storage.
- **Review Focus:** duplicate OIDs do not inflate fetch count, valid cached prefetch skips fetches, worker counts and object cardinality remain fixed, benchmark cleanup leaves no processes/files.

## Boundary questions for phase 2

- Select Rust benchmark framework and decide how to expose private service idle/fetch metrics without public diagnostics API.
- Decide whether the local GitStore benchmark belongs in `benches` (long-running) or opt-in integration benchmark target.
