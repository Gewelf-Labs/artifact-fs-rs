# internal/watcher/watcher.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M6](../milestones/m6.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Preserve polling-based repository reconciliation triggers for HEAD switches and current branch ref content changes.
**Architecture:** Provisional `src/watcher.rs` with a single-owner `Poller` state. Daemon owns the polling task and callback; watcher observes HEAD plus the loose ref selected by symbolic HEAD.
**Tech Stack:** Rust standard library filesystem reads, string parsing, timer and cancellation mechanism selected by daemon runtime; no filesystem notification dependency is assumed.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and `internal/watcher/watcher.go`.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

- Platform-neutral helper, used by daemon lifecycle. Candidate `src/watcher.rs`; tests in `watcher_test.go` move to Rust unit tests.
- No tests or benchmarks are declared in production file.
- Anchors: state/constructor 11-22; Watch loop 24-42; HEAD/ref state transitions 44-70; symbolic ref path 72-87; content comparison 89-106.

## Behavioral contract and source coverage

| Source function/type | Responsibility |
|---|---|
| `Poller` (11-15) | Hold interval, previous file-content value by path, and `firstSeenChange` set. It is single-owner state in current source; do not concurrently call its methods unless synchronized. |
| `New` (17-22) | Nonpositive interval defaults to 500 ms; initialize maps. |
| `Watch` (24-42) | Build `{gitDir}/HEAD`; prime first HEAD state, immediately call reconciliation callback once, then poll on interval. Invoke callback only when HEAD or selected current ref changes. Stop on context cancellation; do not invoke callback for index-only changes. A change during startup reconcile is observed on next poll. |
| `headChanged` (44-58) | If HEAD content changes, resolve and immediately prime its newly selected ref, then return true. Otherwise resolve current symbolic ref and check its content. Detached HEAD/malformed/unreadable HEAD returns false for ref tracking. |
| `primeCurrentRef` (60-62) | Call current-ref change check and ignore the result to establish branch baseline/first-seen marker. |
| `currentRefChanged` (64-70) | If loose ref cannot be statted, record first-seen marker and return false. Existing loose ref delegates content comparison. This makes a previously absent symbolic ref trigger when it first appears. |
| `headRefPath` (72-87) | Read HEAD; trim whitespace; accept only `ref: ` symbolic format with nonempty ref; join ref relative to Git directory using slash conversion. Detached OID is not watched as a ref. Source does not parse `packed-refs`; when no loose branch ref exists it records absence then triggers on a later loose ref appearance. |
| `changed` (89-106) | Read entire file content and compare exact text bytes, not mtime. Unreadable/missing returns false without updating previous content. First observation normally only primes; if path was marked first-seen absent, its first successful observation returns true. Clear first-seen marker after observing. |

## Dependencies and interfaces

- Proposed `Poller::new(interval: Duration) -> Poller`; `watch(&mut self, cancel: CancellationToken, git_dir: &Path, callback: impl FnMut())`. Argument and callback shape is provisional to daemon task runtime.
- Filesystem paths should remain OS-native. HEAD/ref file contents are Git textual protocol and can be decoded as bytes/ASCII-compatible text; do not assume repository file contents are UTF-8.
- Consumer is `daemon.Service` watcher startup; callback performs repository reconcile/refresh work. Keep watcher unaware of registry/snapshot/overlay internals.
- Source does not inspect index, packed-refs content, file mtimes, or arbitrary refs beyond the current symbolic HEAD target.

## Ownership, concurrency, and errors

- `Poller` state is owned by the one watch loop; callback runs on that loop synchronously, so a slow callback delays subsequent polls. Preserve this until daemon lifecycle design decides otherwise.
- File read/stat failures are nonfatal and return no change. Cancellation exits timer loop promptly. Timer is dropped on exit.
- This watcher identifies bytes as a change signal; it is not a durable event queue and can coalesce multiple changes during a slow reconciliation.

## Implementation steps

- [ ] Port state and constructor with default 500 ms interval and byte-content snapshots.
- [ ] Port HEAD parsing and ref path logic; add direct cases for symbolic HEAD, detached OID, blank/malformed HEAD, missing file and path conversion.
- [ ] Port watch loop with initial callback exactly once, then change-triggered callbacks and cancellation.
- [ ] Narrow validation after crate creation: `cargo test watcher --lib`; confirm content change triggers even with unchanged mtime and index-only changes do not.
- [ ] Consumer check: daemon callback performs initial reconcile and then a branch switch or tip update causes exactly one subsequent reconcile.

## Validation and acceptance

- Go reference: `go test ./internal/watcher`. Preserve deterministic temp Git-dir fixtures and callback time bounds in Rust.
- **Review Focus:** startup baseline window; first loose ref appearance when symbolic HEAD is already established (including packed-ref startup case); branch switch primes the new ref; content-based change independent of mtime; ignore index-only writes.

## Boundary questions for phase 2

- Confirm cancellation/timer primitive consistent with daemon runtime and whether callback may block by design.
- Decide whether explicit packed-refs parsing is required. Current source does not read it; tests guard detection when a loose ref appears after a packed-only startup state.
