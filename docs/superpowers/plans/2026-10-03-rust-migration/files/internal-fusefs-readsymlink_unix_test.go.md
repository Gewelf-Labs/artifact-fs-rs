# internal/fusefs/readsymlink_unix_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M5](../milestones/m5.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Preserve symlink target size validation and bounded-read behavior without hydrating whole blobs.
**Architecture:** Rust unit tests colocated with Unix `ReadSymlink`; use a fake implementing the canonical model hydrator contract.
**Tech Stack:** Rust unit-test framework and std-owned byte vectors; no kernel mount required.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and `internal/fusefs/readsymlink_unix_test.go`.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

- Build constraint `!windows`; Rust tests are Unix-only and belong beside `ReadSymlink` or in a private unit test module.
- Source anchors: `fakeSymlinkHydrator` and its methods 16-44; tests 46-198. No production code, benchmark, or real mount is present.

## Behavioral contract and source coverage

| Source helper/test | Rust disposition |
|---|---|
| `fakeSymlinkHydrator` (16-24) | Test fake stores ensure/read call counts, cache path, size, configured ensure/read errors, and returned blob bytes. |
| `Enqueue` (26), `EnqueueBatch` (28) | Implement canonical hydrator no-op enqueue methods, preserving no-op fixture behavior. |
| `EnsureHydrated` (30-33) | Count calls and return configured cache path, size, and error. These cases must prove it is never called by the tested `ReadSymlink` paths. |
| `OpenHydrated` (35-37) | Return no file/zero size plus configured ensure error, matching fake's unused fallback behavior. |
| `ReadBlob` (39-42) | Increment read count and return configured bytes or configured read error. |
| `QueueDepth` (44) | Return zero. |
| `TestReadSymlinkRejectsKnownOversizedBlobBeforeHydration` (46-83) | Known size max+1 returns ENAMETOOLONG before either ensure or read blob; target remains empty. |
| `TestReadSymlinkRejectsNegativeKnownBlobBeforeHydration` (85-122) | Negative known size returns EIO before either hydrator method; target remains empty. |
| `TestReadSymlinkRejectsUnknownOversizedBlobWithoutHydration` (124-160) | Unknown size makes exactly one bounded `ReadBlob`; `ErrBlobTooLarge` maps ENAMETOOLONG, ensure count stays zero, target empty. |
| `TestReadSymlinkReadsUnknownBlobThroughBoundedRead` (162-198) | Unknown-size symlink makes one bounded blob read, no hydration, returns exact target `../target`. |

## Dependencies and interfaces

- Test subject is `ArtifactFuse::ReadSymlink` plus `validateKnownSymlinkTargetSize` from `fuse_unix.go` and canonical `model::MaxSymlinkTargetBytes`/`ErrBlobTooLarge` contracts.
- Reuse a shared hydrator fake with `fuse_unix_test.go` only if both can satisfy the canonical model interface without adding a subset trait; otherwise keep two small fakes.
- Go `string` can carry arbitrary bytes; preserve target bytes through bounded blob read and the selected FUSE OS-byte interface unless the actual API imposes a specific conversion. Do not add UTF-8 validation without source/API evidence.

## Ownership, concurrency, and errors

- Test fixture owns returned `Vec<u8>`; target output is set only after successful complete validation/read.
- Assert source errno distinctions exactly: negative known length is EIO; too-large known or unknown content is ENAMETOOLONG; no path lookup is not covered in this file.
- No concurrency or descriptor ownership is tested here.

## Implementation steps

- [ ] Port the fake with configurable counters and errors, satisfying the canonical hydrator contract.
- [ ] Port all four named tests and assert both result and call counts; test limit at max+1 as source does and retain target-empty negative assertions.
- [ ] Add boundary-length test at exactly `MaxSymlinkTargetBytes` only if the production max contract supports a meaningful non-large fixture; assert accepted without introducing full blob hydration.
- [ ] Narrow validation: provisional `cargo test fusefs::readsymlink --lib` on Linux/macOS without `/dev/fuse`.
- [ ] Integration check following [Linux FUSE Docker validation](../linux-fuse-docker.md) requires Linux preflight and executed `/dev/fuse` assertions for an in-range link and over-limit errno; required-test skips fail acceptance. Native macOS/macFUSE harness is separate; the unit suite remains the primary deterministic limit check.

## Validation and acceptance

- Go reference: `go test ./internal/fusefs -run 'TestReadSymlink'` on Unix. It is a behavioral baseline, not Rust validation.
- Rust acceptance: the four tests pass with exact call counts and empty target on all rejected cases; no `EnsureHydrated` call occurs.
- Real Linux FUSE tests follow [Linux FUSE Docker validation](../linux-fuse-docker.md), requiring `/dev/fuse` and mount capability/permissions and rejecting required-test skips; macOS FUSE runs natively with macFUSE. No Docker execution is required in planning.
- **Review Focus:** negative known sizes do not become huge unsigned lengths, unknown oversized blobs are bounded and map to ENAMETOOLONG, and symlink handling never hydrates a full cache file.

## Boundary questions for phase 2

- Confirm whether the shared fake from `fuse_unix_test.go` can replace this fake cleanly while preserving explicit `ReadBlob` error control.
- Confirm the selected FUSE API's exact OS-byte representation for symlink targets; source Go strings can carry arbitrary bytes and should not be presumed UTF-8.
