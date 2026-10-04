# Rust Rewrite Gap Remediation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Close the observed Rust defects, explicitly resolve shared/reference failures, and complete the evidence needed for a faithful replacement of Go.

**Architecture:** Four plans separate namespace semantics, FUSE request/session lifecycle, recoverable Git installation, and reference/acceptance evidence. Preserve shared state formats and existing canonical interfaces. Native filesystem contracts resolve confirmed shared defects; the Go implementation remains an independently identified reference whose changes are reviewed separately.

**Tech Stack:** Existing Rust crate/fuser 0.18/SQLite/external Git; Go reference and shared E2E harness; PowerShell 7 plus Docker Linux; GitHub Actions and later native macFUSE execution.

**Spec:** User request for a faithful Rust rewrite and plans to fix gaps; [audited failure map](../../../migration/failure-map.md), [acceptance](../../../migration/acceptance.md), [local/CI test guide](../../../migration/testing.md), repository `AGENTS.md`. These plans supplement the earlier migration milestone plans using current implemented APIs and audited failures.

## Global Constraints

- Planning deliverable only: this request does not implement fixes, commit source, push, deploy, or declare failed gates accepted.
- Execute from `C:\Users\cable\.codex\worktrees\rust-migration\artifact-fs-rs` on `agent/rust-migration`; preserve its existing uncommitted changes. The primary checkout is separate. Recheck the current state before execution; do not reset/copy it to match this plan.
- `ARTIFACT_FS_ROOT` is the state root; `daemon --root` is the mount root.
- Preserve staged Git state; avoid adding redundant index resets after clone or during watcher updates.
- Stream blob bytes without converting them to text. Keep `GIT_NO_LAZY_FETCH=1` on batch size checks and preserve unknown-size behavior.
- Keep credentials out of Git argv and unredacted logs. Preserve environment/helper credential handling and redaction.
- Preserve SQLite deletion records (`kind='delete'`), WAL, per-connection settings, transaction boundaries, snapshot generations, overlay reconciliation, and backing file behavior.
- Use canonical `model` traits/interfaces and the existing canonical path normalization; no parallel subset interfaces. Preserve raw-byte paths and targets.
- Retain branch-switch/packed-ref watcher behavior and the distinction between sync one-shot preparation, async gating, and daemon lifecycle.
- Docker-mounted state, fixtures and native-directory oracles stay on Linux-owned storage. Docker Desktop is not native-host Linux evidence; neither is macFUSE evidence.
- Keep required failures red: no weakened assertions, automatic success after cleanup, hidden skips, or `continue-on-error` for known production bugs. A test-only hook must not ship as a production CLI/environment override.
- Runtime observations and source-based attribution are different. Go race testing does not instrument Rust. SIGKILL testing does not prove power-loss durability.
- Do not simultaneously modify shared files. Each execution task has one owner; preserve other owners' changes and hand off shared files explicitly.

## Review Focus

- Cancellation followed by failed unmount must leave a serviceable mount with a fresh request epoch; old work cannot re-enter — FUSE lifecycle plan.
- Crashes between Git rename, snapshot publication and receipt acknowledgement must not discard staged state or let recovery delete unrelated paths — Git recovery plan.
- Namespace reuse and kernel RELEASE/FORGET ordering must not bind an old handle to a replacement file — filesystem plan.
- A test's first failure can mask later gaps; independent probes, strict inventories and negative controls must expose missing execution — filesystem and acceptance plans.
- Platform or benchmark incomparability must remain explicit instead of being converted into a pass — acceptance plan.

## Current Baseline

The retained source image is `sha256:25f73bfe67415e499990987175fa4a85b27b46f009822bf30d953582dc7fffcc` with 116 matching source hashes. Counts are historical checkpoints, not permanent assertions about future inventories:

- `checks` passes: 207 ordinary Rust library tests, 2 binary tests, bidirectional/current-and-historical SQLite integration, 4 probes, Go build/vet/package/modernize/race checks, formatting and strict Linux all-target Clippy.
- Reliability executes 13 parent gates: 6 pass, 7 fail (F1–F5 and G1–G2). Fifteen ordinary ignored entries include those 13 parents plus two subprocess helpers.
- Selected tests execute 27 top-level cases per binary: Rust 26 pass/1 fail; Go 24 pass/3 fail. Both real daemon handoff directions pass.
- Benchmarks and 20 restart cycles per backend pass; stress fails on its sequence discrepancies. Generated sequences stopped early, so 1,000 configured operations are not 1,000 successful operations.
- Independent probes establish P1 open-unlink ENOENT in both implementations. P2 symlink permissions are also shared. P3 overwrite lifetime is already fixed in Rust.
- The strict crosswalk has 279 incomplete rows (30 partial, 249 unresolved), not 279 demonstrated runtime defects.

## Plans and Recommended Order

| Order | Plan | Deliverable / exit condition | Dependencies |
| --- | --- | --- | --- |
| 1 | [Filesystem semantics](filesystem.md) | Independent unlink coverage; Rust P1/P2/P3 pass with unchanged on-disk compatibility | Existing harness and detached-inode implementation |
| 2 | [FUSE lifecycle](fuse-lifecycle.md) | F1–F5 pass under real pending-request load; bounded cancellation and genuine EBUSY retry | Adapter handoff after filesystem work |
| 2, parallel | [Git recovery](git-recovery.md) | G1/G2 recover offline, preserving staged/local state across every recovery checkpoint | Independent gitstore owner; coordinate shared daemon edits with FUSE owner |
| 3 | [Reference and acceptance](acceptance.md) | Paired fault attribution; repaired Go baseline where required; semantic mappings, comparable benchmark reports and actual CI/platform evidence | Investigation/crosswalk work starts immediately; final acceptance follows production fixes |

The Git and FUSE owners may work concurrently in disjoint modules. Serialize `src/daemon/service.rs` edits. Serialize shared harness/runner/manifest updates through the integration owner. All adapter modifications are sequential; increasing dispatch concurrency before auditing namespace locks would compound the current lifecycle defects.

## Scope Decisions

- **Rust first:** shared bugs remain Rust correctness obligations. Passing by reproducing a Go bug is not a faithful implementation of the native filesystem contract.
- **Go reference work stays identifiable:** add equivalent fault probes before claiming Go inherited a fault-tested failure. Isolate Go production fixes in dedicated commits; retain before/after reports and the same assertions. A changed reference must never silently redefine the compatibility baseline.
- **No guessed fix for undiagnosed EIO:** the acceptance plan first produces a minimal deterministic reproduction and error origin. Its repair gate requires that evidence before selecting the production change.
- **Compatibility is an execution gate:** every persistent-state or Git-install change reruns SQLite exchange and full Go→Rust→Go / Rust→Go→Rust daemon handoffs. New Rust recovery metadata must be optional/versioned and must not corrupt clean handoff to Go.
- **No arbitrary performance promise:** match the seven workload contracts and measurement boundaries first. Report variability and correctness failures; a numerical regression threshold is a separate product acceptance decision.
- **External evidence stays open:** author native Linux/macFUSE jobs and procedures now; only an actual successful run can close those platform gates. Power-loss testing requires a disposable storage/VM environment and cannot be replaced by SIGKILL.

## Final Integration Checklist

- [ ] Before editing, record current revision/dirty state and reproduce the targeted failures with image/source hashes. Do not rerun every expensive suite before each small change.
- [ ] Complete each task's failing regression, implementation, focused pass and review; commit only its owned changes during execution. The planning request itself creates no commits.
- [ ] Rebuild the common image and run `./tests/docker/run-local.ps1 -Suite checks`.
- [ ] Run `./tests/docker/run-local.ps1 -Suite selected -NoBuild` and `./tests/docker/run-local.ps1 -Suite reliability -NoBuild`; every dynamically required test and every declared parent gate must run, with no nested skips/timeouts/leftover mounts.
- [ ] Run opt-in `stress` and `benchmark` sequentially on release binaries; require all configured sequence operations to finish, byte correctness, and repeated restart success. Keep failed/intermittent runs alongside successful runs.
- [ ] Run the completed crosswalk in strict mode and retain its report; mappings must be assertion/workload reviewed, not merely name matches.
- [ ] Run the hosted required jobs on the intended source revision, then native-host Linux and macFUSE gates on suitable runners; retain runner/kernel/toolchain/image/source identities.
- [ ] Update the failure map and acceptance documents from actual evidence, including unresolved environment/durability/performance limits. Never change historical failing reports into passing reports.

## Definition of Done

**Rust repair complete:** P1/P2/P3 and F1–F5/G1–G2 pass; existing core, persistence, restart, branch/index and shared mounted contracts remain green for Rust.

**Migration acceptance complete:** strict semantic coverage is resolved; required Go/Rust selected and reliability results are green with auditable reference changes; supported schema/platform gates have actual passing evidence; seven comparable benchmark contracts have valid reports. Any declared power-loss/performance guarantee must also have its dedicated evidence. Do not collapse this broader milestone into a Rust unit-test pass.

Recommended execution is task-sized implementation with independent review for the FUSE and Git state machines. These files are ready for implementation planning handoff; no fixes were made in this planning turn.
