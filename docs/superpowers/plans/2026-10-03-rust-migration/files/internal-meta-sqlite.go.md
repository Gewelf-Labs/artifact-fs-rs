# internal/meta/sqlite.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M2](../milestones/m2.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Centralize SQLite opening configuration and atomic migration execution.
**Architecture:** Provisional shared src/meta/sqlite.rs; snapshot, registry and overlay stores should reuse it rather than open SQLite independently.
**Tech Stack:** SQLite binding candidate with per-connection pragmas and transactions; select APIs after local verification.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source internal/meta/sqlite.go (1–45), production, no build tags. Proposed destination src/meta/sqlite.rs.

## Behavioral contract and source coverage

OpenDB (15) creates the parent directory with mode 0755; builds a file DSN with _pragma=busy_timeout(5000) and _pragma=foreign_keys(ON); opens SQLite and enables WAL via PRAGMA journal_mode=WAL. On WAL setup failure it closes the handle before returning the error. ExecMigrations (32) starts one context-bound transaction, executes each statement in order, rolls back on first failure (including commit failure paths via deferred rollback), and commits only after all succeed. Empty migration list commits an empty transaction.

## Dependencies and interfaces

Proposed interfaces: open_db(path: &Path) -> Result<ConnectionPool, DbError> and exec_migrations(conn: &mut Connection, statements: &[&str]) -> Result<(), DbError>. These names/signatures are candidates; actual consumers are registry, snapshot and overlay. Ensure busy timeout and foreign-key enforcement apply to every pooled connection, not just initial connection; retain WAL database-level setting. Do not add migrations framework solely to wrap this helper.

## Ownership, concurrency, and errors

Open returns an owned pool/connection handle; drop/close on setup error. Parent path creation errors retain context. Migration transaction is all-or-nothing; return first SQL error with statement context if this does not leak secret SQL values. Cancellation semantics depend on chosen DB API; preserve caller cancellation where supported, never partially commit.

## Implementation steps

- [ ] Open a temporary database and acquire two independent connections; assert busy_timeout == 5000 and foreign_keys == 1 on each.
- [ ] Implement parent creation, connection pragmas and WAL setup; assert reopen works and WAL mode is active.
- [ ] Implement ordered transactional statement execution; induce a later statement error and assert earlier DDL/data changes rolled back.
- [ ] Reference command: go test ./internal/meta; future command: cargo test meta::sqlite, pending crate layout.
- [ ] Integration: open registry, snapshot and overlay databases through this helper and assert each migrates on the configured connection pool.

## Validation and acceptance

Source reference: go test ./internal/meta; downstream source consumers are internal/registry, internal/snapshot and internal/overlay. **Review Focus:** per-connection pragma scope is essential under pooling; a one-time connection pragma does not meet source test. No tests have been executed for this plan.

## Boundary questions for phase 2

Pick a SQLite driver/pool model that can guarantee per-connection pragmas, WAL and transactional migrations; match registry/snapshot ownership requirements.
