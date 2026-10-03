# internal/gitstore/gitstore_benchmark_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M3](../milestones/m3.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Preserve the fixed-size, 4,096-object synthetic Git tree-index benchmark.
**Architecture:** Provisional Rust benchmark in `benches/gitstore_build_tree.rs` using real local Git repositories and the future GitStore implementation.
**Tech Stack:** Rust benchmark harness to be selected after local crate review; standard filesystem/process APIs plus installed Git.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source `internal/gitstore/gitstore_benchmark_test.go` (73 lines, inventory SHA-256 `388452b8c156e621bdd5d21fa6f294d5d23cfc0ee63d5b38ad522636efe3ff06`). Go benchmark-only source; proposed destination `benches/gitstore_build_tree.rs`. Run explicitly, never as part of ordinary test suite. Benchmark depends on external Git and local disk.

## Behavioral contract and source coverage

| Source symbol | Lines | Rust disposition and measurement |
|---|---:|---|
| `BenchmarkBuildTreeIndexSynthetic` | 15-39 | Port the fixed 4,096-object synthetic repository benchmark. Build fixture outside timed loop; repeatedly call `BuildTreeIndex`; fail on errors and report node count/op and allocations. |
| `createBuildTreeBenchmarkRepo` | 40-64 | Fixture helper creates a local repo, writes deterministic synthetic files, stages/commits them, then returns worktree and `.git` path. Keep setup cost out of timed section and clean temporary directory automatically. |
| `runBuildTreeBenchmarkGit` | 65-73 | Fixture helper runs Git in requested directory, fails benchmark setup on nonzero status, and includes command/output context. Never interpolate credentials into args. |

## Dependencies and interfaces

Uses `gitstore.New`, `ResolveHEAD`, and `BuildTreeIndex` with the canonical model repo config. Benchmark harness and crate conventions remain provisional. The synthetic fixtures should be local and deterministic; they must not use network remotes.

## Ownership, concurrency, and errors

Benchmark owns its temporary repository and Store and closes the Store after timing. Keep repo creation/commit outside measurement; reset benchmark timer after setup. No concurrent mutations to the source repo while measuring. Report node count and benchmark duration; avoid asserting absolute machine performance.

## Implementation steps

- [ ] Port `runBuildTreeBenchmarkGit` and `createBuildTreeBenchmarkRepo` with cleanup on setup failure.
- [ ] Port `BenchmarkBuildTreeIndexSynthetic` with 4,096 files distributed across 16 directories, using the source file names and payloads; verify the returned tree includes the files, directories, and root, and require every timed call to succeed. Additional sizes would be a new benchmark proposal, not existing coverage.
- [ ] Run only the benchmark command; compare relative scaling and ensure setup is excluded from measured time.

## Validation and acceptance

Exact source command: `go test ./internal/gitstore -run '^$' -bench '^BenchmarkBuildTreeIndexSynthetic$' -benchmem`. This local synthetic benchmark has no `AFS_RUN_BENCH` environment gate; that flag applies to the separate root repository suite. Future Rust command is provisionally `cargo bench --bench gitstore_build_tree` after selecting and defining the harness. **Review Focus:** fixture size/count and timing boundaries must remain comparable; benchmark failures must be surfaced rather than silently skipped. Keep timing/allocations from Rust directly distinguishable from Go's allocation metric; a duration-only Rust harness does not automatically reproduce allocation counts.

## Boundary questions for phase 2

Select a Rust benchmark harness only after crate bootstrap choices are reviewed; no requirement to preserve exact Go benchmark output formatting.
