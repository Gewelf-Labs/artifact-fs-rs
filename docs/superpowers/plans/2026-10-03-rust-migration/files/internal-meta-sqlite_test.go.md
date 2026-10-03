# internal/meta/sqlite_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M2](../milestones/m2.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Preserve the invariant that all pooled SQLite connections receive required connection-local settings.
**Architecture:** Add unit test beside the shared meta DB helper.
**Tech Stack:** Rust test harness and selected SQLite API.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source internal/meta/sqlite_test.go (1–46), no build tags. Proposed test in src/meta/sqlite.rs or tests/meta_sqlite.rs. No benchmark.

## Behavioral contract and source coverage

| Inventoried symbol | Rust disposition |
|---|---|
| TestOpenDBConfiguresEveryConnection (11) | Create a temp DB, cap pool at two connections, hold both simultaneously, query each connection's PRAGMA busy_timeout and PRAGMA foreign_keys, assert 5000 and 1 respectively. |

## Dependencies and interfaces

Uses OpenDB, temporary directory and two pinned connections; context is background. Rust test should keep both connections checked out concurrently so it cannot accidentally inspect one recycled connection twice.

## Ownership, concurrency, and errors

Close both checked-out connections before pool shutdown, including failure paths. No network or platform dependency; SQLite temp path.

## Implementation steps

- [ ] Open temp DB, set maximum open connections to two, acquire and retain two connections.
- [ ] For each connection assert the exact timeout and foreign-key pragma values; fail if second acquisition blocks or settings differ.
- [ ] Reference command: go test ./internal/meta; future command: cargo test meta::sqlite, pending crate layout.

## Validation and acceptance

Source reference: go test ./internal/meta. **Review Focus:** holding both handles concurrently is what proves per-connection configuration. No tests have been run for this plan.

## Boundary questions for phase 2

Use the same connection-pool strategy agreed for internal/meta/sqlite.go.
