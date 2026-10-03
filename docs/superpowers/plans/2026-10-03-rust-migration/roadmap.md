# Rust Migration Milestone Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Deliver a behavior-compatible Rust replacement through owned, testable milestones that preserve every internal source/test plan.

**Architecture:** One Rust library and one artifact-fs binary, synchronous canonical contracts, external Git and SQLite. Resolve compatibility risks first, then compose the stores, Git/hydration, filesystem and lifecycle layers. Keep Go as the reference until executable-level parity is demonstrated.

**Tech Stack:** Rust and pinned dependencies selected through probes; Git; SQLite; Linux FUSE in Docker; native macFUSE; retained Go assertions and ported Rust tests.

**Spec:** [Planning brief](brief.md), [phase-2 boundary review](phase-2-boundaries.md), [all file amendments](phase-2-files.md), [ownership register](ownership.md).

**Status:** Phase 3 planning deliverable. No implementation or runtime checks performed. Owner names are responsibilities for future workers, not agent assignments. The previously unavailable regular-speed Sol review is not claimed by this plan.

## Global Constraints

- `ARTIFACT_FS_ROOT` is the state root. `artifact-fs daemon --root` is the mount root. They are different things.
- `add-repo` is one-shot by default; async registration and daemon-owned preparation remain distinct.
- Keep `GIT_NO_LAZY_FETCH=1` on batch size checks, binary-safe blob streaming and environment-based Git credentials.
- Use canonical model interfaces and one path normalizer; preserve WAL, deletion rows and source transaction boundaries.
- Run Linux mounted tests in Docker with Linux-backed state. Native macOS validation is separate; Windows Git helpers do not imply Windows FUSE support.
- All 45 internal sources and all 286 Test / seven Benchmark declarations remain mapped through the per-file plans. Passing retained Go package tests does not certify Rust.
- Do not delete the Go reference, change persisted schema, or add a new framework as incidental migration work.

## Review Focus

- A blocked FUSE request must not starve cleanup or preparation: M0 dispatch probe and M5 adapter tests.
- Byte paths and SQLite TEXT must survive language boundaries: M0 compatibility and M2 store tests.
- A cancelled hydration caller must not cancel another caller's fetch: M4 inflight tests.
- Stale preparation and failed unmount must not corrupt the active runtime: M6 lifecycle tests.
- Selecting Rust must not silently exercise Go services or skip mounted assertions: M7 harness identity/count checks.

## Milestones and dependencies

| Milestone | Accountable owner | Depends on | Testable exit / handoff |
|---|---|---|---|
| [M0 — Compatibility probes and reference harness](milestones/m0.md) | Integration | None | Reproducible Go baseline, selected binding/toolchain evidence, passing compatibility probes and library build shell |
| [M1 — Canonical contracts and diagnostics](milestones/m1.md) | Contracts | M0 | Shared synchronous traits, byte paths, cancellation/error contracts and owned redacting logger |
| [M2 — Persistent stores](milestones/m2.md) | Persistence | M1 + M0 SQLite decision | Registry, snapshot and overlay work against real compatible DB/backing fixtures |
| [M3 — Git execution and acquisition](milestones/m3.md) | Git | M1 + M0 process decision | Real Git/process tests prove index, credentials, acquisition and binary blob behavior |
| [M4 — Hydration and verified cache](milestones/m4.md) | Hydration | M3 | Deduplication, cancellation, descriptor identity and callback behavior pass |
| [M5 — Merged filesystem and FUSE adapter](milestones/m5.md) | Filesystem | M2 + M4 + M0 binding decision | Domain/adapter tests and mounted fixture pass with exact readiness/handle behavior |
| [M6 — Repository lifecycle and CLI](milestones/m6.md) | Lifecycle | M5 (and its dependencies) | Replacement executable passes preparation, watcher, status, shutdown and CLI cases |
| [M7 — Cross-implementation acceptance](milestones/m7.md) | Integration | M6 | Same mounted assertions run against both binaries; persistence/platform/test mapping evidence complete |

```mermaid
flowchart LR
  M0[Compatibility probes] --> M1[Contracts]
  M1 --> M2[Persistence]
  M1 --> M3[Git]
  M3 --> M4[Hydration]
  M2 --> M5[Filesystem]
  M4 --> M5
  M5 --> M6[Lifecycle and CLI]
  M6 --> M7[Acceptance]
```

M2 and M3 can run in parallel without competing file ownership. M4 can overlap M2. M5 and M6 are integration-heavy and should consume passing dependencies rather than speculative duplicate interfaces. The [ownership register](ownership.md) assigns every source and shared target file; each milestone links its exact participating per-file plans.

## Execution tasks

### Task 1: Establish compatibility and freeze contracts

**Files:** All M0/M1-owned files listed in their plans. **Interfaces:** M0 selected build/binding constraints; M1 canonical model traits and context/error/logger APIs.

- [ ] Complete M0's three tasks, recording actual platform and reference evidence.
- [ ] Resolve any failed probe by revising its phase-2 decision and affected per-file amendments before dependent work.
- [ ] Complete M1's three tasks and compile canonical trait-object consumers.
- [ ] Record the exact signatures and versions for downstream owners; preserve the source test map.

### Task 2: Build the independently testable subsystems

**Files:** M2–M4 ownership sets. **Interfaces:** Canonical store/Git/Hydrator traits, concrete constructors and lifecycle methods.

- [ ] Execute M2 and M3 against their real DB/Git fixtures, with each owner preserving other changes.
- [ ] Execute M4 after the Git contract passes; record caller/worker cancellation and cache identity results.
- [ ] Review cross-store, process and callback requirements before releasing these implementations to M5.

### Task 3: Assemble filesystem and lifecycle behavior

**Files:** M5/M6 ownership sets. **Interfaces:** Resolver, Engine, ReadyGate, MountedSession, concrete daemon Service and CLI runner.

- [ ] Execute M5, including gate reset, namespace handles and completion callback/transition regression tests.
- [ ] Execute M6, including placeholder worker timing, config fencing, unmount retry and final size flush.
- [ ] Build the single Rust executable and run CLI subprocess tests with isolated roots/environment.

### Task 4: Certify the replacement against retained behavior

**Files:** M7 root harness/CI/evidence files; defects return to their existing source owners. **Interfaces:** `AFS_TEST_BINARY` executable selection, Docker runner modes and traceability report.

- [ ] Execute M7 and prove the selected binary is actually exercised for every required scenario.
- [ ] Require Linux Docker mounted acceptance and native macOS evidence for both claimed platforms.
- [ ] Reconcile all 286 internal Test and seven Benchmark declarations against actual ported/adapted cases, retaining opt-in benchmark semantics.
- [ ] Record unresolved correctness/platform failures as blockers; do not promote a skipped or reference-only test to Rust evidence.

## Scope, difficulty and completion

The critical path runs through Git/hydration, filesystem concurrency and daemon lifecycle. M2 can progress independently once contracts are fixed. No calendar estimate is justified until M0 resolves binding/runtime constraints and the first test ports establish throughput. The file plans already enumerate behavior; these milestone plans organize ownership, implementation order and acceptance rather than duplicating every test body.

Completion means a usable Rust executable with equivalent observed behavior, preserved state, complete test mapping and actual platform results. It does not mean all first-pass helper names were transliterated. Removal of Go, packaging/release rollout, schema changes and new features are separate decisions.

## Planning self-review

Checked that every inventory source has exactly one primary owner/milestone, every milestone links its involved file plans, the dependency graph is acyclic, shared manifests have one owner, and the five review risks above are assigned to named tests. Phase-1 bodies are subordinate to phase 2; phase 3 fixes physical target paths and milestone ownership. Runtime evidence is still unexecuted.

For implementation, subagent-driven execution is the recommended Superpowers method because ownership is explicit and independent review is valuable at the Git/FUSE/lifecycle boundaries. This recommendation does not launch workers or authorize implementation; the current request is fulfilled by these planning artifacts.
