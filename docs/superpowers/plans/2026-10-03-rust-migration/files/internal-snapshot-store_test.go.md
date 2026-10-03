# internal/snapshot/store_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M2](../milestones/m2.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Verify generation publication, lookup, child indexing, pruning, size indexing and legacy schema cleanup.
**Architecture:** Tests beside snapshot store using isolated temporary SQLite databases; share a test-store constructor.
**Tech Stack:** Rust test harness and SQLite EXPLAIN QUERY PLAN support.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source internal/snapshot/store_test.go (1–240), no build tags. Seven inventoried functions include helper testStore and six tests; no benchmarks.

## Behavioral contract and source coverage

| Inventoried symbol | Rust disposition |
|---|---|
| testStore (14) | Test-only helper creates temp directory and snapshot DB and arranges Store close at test end. |
| TestPublishAndGetNode (25) | Publish root, README, src and src/main nodes; assert first generation 1, README OID/size correct, missing path reports absent. |
| TestListChildren (57) | Assert root lists a.txt, b.txt, sub but excludes nested sub/c.txt; querying sub returns only sub/c.txt. |
| TestGenerationCleanup (99) | Publish generations 1/2/3; prune below g2; assert gen1 row absent and gen2 remains. |
| TestCurrentGeneration (130) | Empty store returns 0; after publish returns 1. |
| TestUpdateSizeUsesGenerationObjectOIDIndex (154) | EXPLAIN UPDATE must mention idx_base_nodes_gen_oid; then batch-update two object IDs and assert each node becomes known with exact size. |
| TestNewDropsLegacyTables (197) | Create legacy tables, close DB, construct Store, query sqlite_master and assert both named tables are absent; only sql.ErrNoRows counts as expected missing. |

## Dependencies and interfaces

Test fixtures use canonical model.BaseNode and meta.OpenDB for legacy setup. The query plan assertion depends on SQLite and index name, not a specific numeric planner node ID. Preserve testStore cleanup/close behavior.

## Ownership, concurrency, and errors

Tests are deterministic and local. Close raw DB before reopening through New. Every setup/query error fails with context. Do not silently ignore PublishGeneration errors in a Rust port even where Go test currently discards an error; strengthening fixture correctness is acceptable if observable assertions stay the same.

## Implementation steps

- [ ] Port shared temp-store helper and each named test separately.
- [ ] Assert exact root/nested child membership and absent paths, generation numbering and prune cutoff.
- [ ] Assert query plan uses generation/OID index and both OID updates set state and byte count.
- [ ] Assert legacy table drops by querying schema catalog and treating only no-row as success.
- [ ] Reference command: go test ./internal/snapshot; future command: cargo test snapshot, pending crate layout.

## Validation and acceptance

Source reference: go test ./internal/snapshot. **Review Focus:** query the actual UPDATE plan; checking index creation alone does not prove the target update uses it. No tests have been run for this plan.

## Boundary questions for phase 2

Use shared meta test fixtures and SQLite setup selected for the production snapshot plan.
