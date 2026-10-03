# internal/watcher/watcher_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M6](../milestones/m6.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Retain watcher regression coverage for initial reconcile, branch/ref movement, packed-ref startup and index exclusion.
**Architecture:** Rust unit tests create temporary Git-directory layouts and exercise `Poller` state directly or through its watch loop; no Git process or FUSE mount is needed.
**Tech Stack:** Rust test framework, temporary filesystem fixtures, synchronization channels and short polling intervals.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and `internal/watcher/watcher_test.go`.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

- Platform-neutral Go tests; candidate Rust unit tests beside `src/watcher.rs`.
- Source uses temporary files and 5 ms poll intervals. Replace sleeps with barriers or bounded polling helpers where possible while retaining exact transitions.
- Anchors: watch event tests 10-94; direct HEAD/ref tests 96-228; ignored index test 230-266.

## Behavioral contract and source coverage

| Test | Required assertions |
|---|---|
| `TestWatchTriggersOnHeadChange` (10-53) | Watch invokes initial callback, then symbolic HEAD change main→feature triggers another callback within bound. |
| `TestWatchTriggersOnCurrentBranchAdvance` (55-94) | Initial callback occurs; changing current main ref content from commit-1 to commit-2 triggers callback. |
| `TestHeadChangedPrimesNewBranchRef` (96-134) | Initial state primes without event; switching HEAD triggers; following feature ref tip change also triggers because HEAD switch primed the new branch ref. |
| `TestHeadChangedTreatsFirstLooseRefAppearanceAsChange` (136-171) | Prime with main; switch to absent feature and detect HEAD switch; first creation of feature loose ref is a further change. |
| `TestHeadChangedTreatsPackedStartupRefAppearanceAsChange` (173-196) | Start symbolic HEAD to missing main loose ref (packed-only startup shape); first loose `refs/heads/main` creation is reported as change. Test does not parse packed-refs. |
| `TestHeadChangedDetectsRefContentChangeWithSameMtime` (198-228) | Prime ref bytes, replace content, restore original mtime, still detect change from content comparison. |
| `TestWatchIgnoresIndexOnlyChanges` (230-266) | Initial callback occurs; index-only file update causes no additional callback during observed interval. |

## Dependencies and interfaces

- Fixture creates only HEAD, refs/heads files and optional index under temp directory. Preserve exact symbolic ref file text and content changes.
- For asynchronous Watch tests, own cancellation token and join watch task before tempdir teardown. Callback notification should be bounded and avoid blocking poller.
- Tests cover only currently selected ref, not other refs or packed-refs file changes.

## Ownership, concurrency, and errors

- Use one Poller per test; direct `head_changed` calls are sequential. Watch callback runs from watcher task and communicates by channel.
- No test should assume every rapid ref change produces a separate callback; assert the required transition was observed.
- Keep timeout bounds generous enough for loaded CI while retaining cancellation cleanup.

## Implementation steps

- [ ] Port each of the seven named tests individually, with exact initial/no-change/changed expectations from table.
- [ ] Add a local helper for bounded event wait and deterministic cancellation; preserve tests' temporary filesystem structure.
- [ ] Narrow validation after crate creation: `cargo test watcher --lib`; no Docker, SQLite, Git, or `/dev/fuse` needed.
- [ ] Daemon consumer check confirms initial reconcile and subsequent branch update callback; test index changes remain invisible.

## Validation and acceptance

- Go reference: `go test ./internal/watcher`; Rust coverage must independently exercise the Rust Poller.
- **Review Focus:** branch switch does not swallow first new-branch advance; missing loose ref becoming present is a change even if ref was represented through packed state at startup; unchanged mtime cannot hide new ref content.

## Boundary questions for phase 2

- Confirm direct private-state tests stay inline or use public watch behavior; retain all seven test names as traceability even if grouped in Rust modules.
- Confirm test timer and cancellation approach matches daemon runtime.
