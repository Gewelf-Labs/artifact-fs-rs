# internal/snapshot/store.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M2](../milestones/m2.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Persist immutable base-tree generations and current HEAD metadata, with efficient node, child and blob-size lookups.
**Architecture:** Provisional src/snapshot/store.rs using shared meta SQLite helpers and canonical model.SnapshotStore.
**Tech Stack:** SQLite binding selected with meta; no version/API claims.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source internal/snapshot/store.go (1–250), production, no build tags. Proposed src/snapshot/store.rs. The migration drops obsolete learned_path_stats and blob_cache_index tables and keeps repo_state/base_nodes plus generation-parent and generation-OID indexes.

## Behavioral contract and source coverage

| Inventoried symbol | Responsibility |
|---|---|
| New (44), Close (56) | Open through meta, run migrations, close on migration failure; close owned DB. |
| PublishGeneration (58) | One transaction: determine next generation, clear any rows at that generation, insert all nodes and computed parent paths, update current_generation/head_oid/head_ref, then commit; any failure leaves old current state intact. First generation is 1. |
| PruneGenerations (98) | No-op for keepFrom <= 1; otherwise delete base rows below threshold. |
| CurrentGeneration (106), ReadState (119), UpdateHEADRef (129) | Missing generation => 0; read state yields OID/ref plus generation, ignoring missing head keys; HEAD ref upsert is independent and does not advance generation. |
| GetNode (134), LookupNode (139) | GetNode is compatibility wrapper ignoring lookup error; LookupNode returns (empty,false,nil) on no row, otherwise node/true or DB error. |
| ListChildren (153) | Normalize only through model.CleanPath; query exact parent_path for direct children ordered by path. |
| UpdateSize (174), UpdateSizes (178) | Convenience single OID wrapper ignores error; batch no-ops on empty, transactionally updates every matching OID within the specified generation to known size. |
| nextGenerationTx (200) | Read current_generation inside same transaction; absent => 1, else +1. |
| stateValue (211), stateInt64 (223), upsertState (235) | State key reads distinguish absent from error; parse decimal i64; upsert key/value transactionally. |
| parentDir (241) | Empty/dot/root => empty parent; direct root-level child parent becomes dot; otherwise use host filepath.Dir semantics. |

Stored BaseNode projection intentionally omits RepoID because the DB is per-repository; retrieval leaves it zero/empty as in source. Migration removes legacy tables even when they existed before opening.

## Dependencies and interfaces

Use canonical model.BaseNode and model.CleanPath; implement model.SnapshotStore methods. Proposed extra concrete methods include prune, state reads, ref update and size batch update. Avoid a second snapshot trait. Source API has both context and context-free convenience methods; preserving this distinction is provisional pending consumer review.

Concrete method shapes (Store receiver omitted): New(ctx, path: &Path) -> Result<Store, StoreError>; Close(&mut self) -> Result<(), StoreError>; PublishGeneration(ctx, head_oid: &str, ref_name: &str, nodes: &[BaseNode]) -> Result<i64, StoreError>; PruneGenerations(ctx, keep_from: i64) -> Result<(), StoreError>; CurrentGeneration(ctx) -> Result<i64, StoreError>; ReadState(ctx) -> Result<(String, String, i64), StoreError>; UpdateHEADRef(ctx, ref_name: &str) -> Result<(), StoreError>; GetNode(generation: i64, path: &str) -> Option<BaseNode>; LookupNode(ctx, generation: i64, path: &str) -> Result<Option<BaseNode>, StoreError>; ListChildren(generation: i64, parent_path: &str) -> Result<Vec<BaseNode>, StoreError>; UpdateSize(generation: i64, oid: &str, size: i64); UpdateSizes(ctx, generation: i64, sizes: &HashMap<String, i64>) -> Result<(), StoreError>. Keep concrete private helpers: next_generation_tx(ctx, tx) -> Result<i64, StoreError>; state_value(ctx, queryer, key: &str) -> Result<Option<String>, StoreError>; state_i64(ctx, queryer, key: &str) -> Result<Option<i64>, StoreError>; upsert_state(ctx, tx, key: &str, value: &str) -> Result<(), StoreError>; parent_dir(path: &str) -> String.

## Ownership, concurrency, and errors

Transactions serialize generation publication and batch size writes. Never publish metadata outside node transaction. SQLite DB is shared among daemon readers/writers; rely on configured WAL and busy timeout. Do not ignore errors in context-aware APIs; retain source's intentionally error-ignoring convenience wrappers only for compatibility. Paths are repository-relative text keys.

## Implementation steps

- [ ] Create schema/indexes and legacy table removal; assert indexes exist and obsolete tables do not.
- [ ] Implement state helpers and generation allocation; assert absent state => generation 0/current and first publication => 1.
- [ ] Implement atomic publish and lookup/list; induce a failed insertion and assert previous generation and HEAD metadata remain current.
- [ ] Implement pruning threshold and size update by generation/OID; assert duplicate OID rows in same generation update, other generations do not, and empty batch succeeds.
- [ ] Reference command: go test ./internal/snapshot; future command: cargo test snapshot, pending crate layout.
- [ ] Integration: daemon publishes a Git-built BaseNode set and FUSE lookup sees exact node paths, modes, OIDs and sizes for the returned generation.

## Validation and acceptance

Source reference: go test ./internal/snapshot. **Review Focus:** generation rows and all current HEAD metadata are one atomic publication; preserve parent-path index and generation+OID index, since size hydration and direct readdir depend on them. No tests have been executed for this plan.

## Boundary questions for phase 2

Review explicit/context-free API mapping and whether state operations belong on canonical SnapshotStore; decide node RepoID reconstruction at consumer boundary while retaining source persistence.
