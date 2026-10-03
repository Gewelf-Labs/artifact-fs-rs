# internal/hydrator/inflight.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M4](../milestones/m4.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Preserve per-key singleflight waiter registration and completion for hydration fetches and cache verification.
**Architecture:** Keep this as a private helper within provisional `src/hydrator/inflight.rs` or inline in hydrator if phase-2 review finds the extra module unnecessary. It is synchronized by the service mutex; the helper itself owns no lock.
**Tech Stack:** Rust standard library channels/oneshot sender handles and generic waiter values; exact channel API awaits crate selection only if async runtime is chosen.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and `internal/hydrator/inflight.go`.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

- Platform-neutral private helper; candidate `src/hydrator/inflight.rs`. No tests/benchmarks are declared in this file. Callers are `Service.wait` and `Service.verifying`.
- Source anchors: generic map/type 3; create/add/remove/take 5-37; broadcast completion 39-50.

## Behavioral contract and source coverage

| Source function | Responsibility |
|---|---|
| `inflight[T]` (3) | Map string task key to an ordered list of one-shot result channels. All access is under owning `Service.mu`. |
| `newInflight` (5-7) | Create empty key-to-waiters map. |
| `add` (9-12) | Append waiter and return true only when it becomes first waiter for key. |
| `remove` (14-31) | Remove the identical waiter channel if present; erase key if list becomes empty; leave state unchanged when key/channel is absent. |
| `take` (33-37) | Remove and return entire waiter list for key; absent key yields empty/nil list. |
| `closeAll` (39-43) | For every key, take waiters and notify all with copied result value. Go channels are each sent to and closed; Rust should fulfill each one-shot sender exactly once. |
| `notifyWaiters` (45-50) | Deliver same completion value to all registered waiters and close channels. No callbacks under map lock when caller can move waiters out first. |

## Dependencies and interfaces

- Proposed generic `Inflight<T>`: `add(key: Key, waiter: Sender<T>) -> bool`, `remove(&Key, &Sender<T>)`, `take(&Key) -> Vec<Sender<T>>`, `close_all(value: T)` where T is Clone or completion value is shared behind `Arc`.
- Current call sites hold `Service.mu` across map operations and send only after unlocking in worker completion; align with hydrator plan. Don't introduce a second lock or async abstraction without need.
- Used for `result` fetch waiters and `verifyResult` validation waiters; their exact records are owned by `hydrator.go`.

## Ownership, concurrency, and errors

- Sender ownership transfers into the map, then out through `take`; each receiver can cancel and caller removes its sender. Completion must tolerate a receiver being dropped after cancellation.
- `closeAll` in Go actually sends a terminal value then closes; Rust oneshot sends the value and completes once. No waiter should be notified twice.
- Keep service mutex as the sole synchronization owner; do not invoke blocking send while holding it if the Rust channel can block.

## Implementation steps

- [ ] Port generic map operations with ordered waiters and exact first-waiter result.
- [ ] Add direct unit tests for first versus subsequent add, removing absent/one/last waiter, take clears map, and completion resolves all waiters once; these are new targeted helper checks because no Go tests are declared here.
- [ ] Integrate with hydration and verification joining/cancellation tests in `hydrator_test.go`.
- [ ] Narrow validation after crate creation: `cargo test hydrator::inflight --lib`; all helper waiters complete once without deadlock.
- [ ] Consumer check: call Stop during active fetch and confirm every joined waiter gets stopped completion.

## Validation and acceptance

- No Go test file directly exercises this helper; use `go test ./internal/hydrator` as reference through service-level tests.
- **Review Focus:** cancellation removes only the caller's waiter; Stop drains all waiters; completion doesn't block while service state is locked.

## Boundary questions for phase 2

- Decide whether native std channels suffice or an async channel is already chosen for the service. Keep behavior singleflight and avoid an extra helper module if inline code is simpler.
