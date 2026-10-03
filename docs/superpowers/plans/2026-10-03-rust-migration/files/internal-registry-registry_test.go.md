# internal/registry/registry_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M2](../milestones/m2.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Preserve registry field round-trips and stale preparation update protection.
**Architecture:** Rust tests next to or under tests/registry.rs using a fresh SQLite file per test.
**Tech Stack:** Rust test harness and selected SQLite adapter.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source internal/registry/registry_test.go (1–165), no build tags. Four tests, no benchmarks.

## Behavioral contract and source coverage

| Inventoried test | Required independent case and assertions |
|---|---|
| TestRepoPrepareFieldsRoundTrip (12) | Insert prepared repo; update state to failed with clone error; read and assert prepared-gitdir, fetch ref, state/error, required commit, history depth and disabled refresh policy. Record acquisition and assert ref/commit/nonzero time and stable config version. |
| TestPrepareStateUpdateRejectsOlderConfigVersion (84) | Add v1 then upsert v2 in preparing state; attempt state update through stale v1 config; require ErrRepoChanged and assert current version/state/error unchanged. |
| TestBeginPrepareChangesVersionWithCompareAndSwap (114) | Begin from v1 to v2 sync-preparing; second attempt using stale v1 must return ErrRepoChanged; stored v2/state and empty error remain. |
| TestSubsecondRefreshRoundTripsWithoutChangingPrepareState (141) | Store preparing repo, update interval to 250 ms, read exact 250 ms value and assert prepare state stays preparing. |

## Dependencies and interfaces

Each case uses background context, temporary SQLite path and canonical model config/source types. Test the public store API, not SQL helper internals. Ensure test fixtures include required config values exactly as source.

## Ownership, concurrency, and errors

Tests are independent, deterministic, local SQLite only. Close each store before its temp directory is removed. Stale update error should be the dedicated sentinel, not merely any failure.

## Implementation steps

- [ ] Port each of the four tests as a separate named test with isolated temp DB.
- [ ] Keep all field-by-field assertions, including acquisition timestamp and unchanged state after stale compare-and-swap.
- [ ] Reference command: go test ./internal/registry; future command: cargo test registry, pending crate layout.

## Validation and acceptance

Source reference: go test ./internal/registry. **Review Focus:** test stale writes by rereading and proving current row is unchanged, not only by checking returned error. No tests have been run for this plan.

## Boundary questions for phase 2

Use method placement and error type approved for registry implementation plan.
