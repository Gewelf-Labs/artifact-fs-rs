# internal/cli/cli_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M6](../milestones/m6.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Port CLI status, async registration, validation, and queued prepare assertions as Rust tests against the replacement CLI.
**Architecture:** CLI unit tests for pure formatting and process-level/service-backed tests for command behavior; exact harness remains provisional.
**Tech Stack:** Rust test framework in standard toolchain; temp directories and captured writers.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, `internal/cli/cli_test.go`.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source `internal/cli/cli_test.go` (198 lines). Proposed colocated `src/cli/tests.rs` for formatter cases and integration tests under `tests/cli.rs` for `Run`; tests must target the Rust executable/service rather than retain Go internals. Fixtures set `ARTIFACT_FS_ROOT` to a fresh temp directory.

## Behavioral contract and source coverage

| Inventory test | Required assertions |
|---|---|
| `TestFormatStatusLineUsesNeverForUnsetFetch` (13) | Given mounted repo with unset required commit/acquisition and zero last-fetch time, line includes `head=abc123`, `ref=main`, `last_fetch=never`, `result=never`, `required_commit=none`, `acquisition=not_required`, `base_commit=abc123`, `remote_refresh=enabled`, `prepare_error=none`, hydration 3/42; no Go zero timestamp. |
| `TestFormatStatusLineFormatsFetchTimestamp` (47) | UTC 2026-03-31 12:34:56 formats exactly `last_fetch=2026-03-31T12:34:56Z`. |
| `TestFormatStatusLineKeepsPrepareErrorSingleLine` (57) | Newline/tab in persisted prepare error are replaced through whitespace collapse; output has no raw newline/tab and includes `prepare_error=fatal:_clone_failed_try_again_later`. |
| `TestFormatStatusLineRedactsPrepareError` (69) | URL username/token and query secret do not appear; status contains `REDACTED`. |
| `TestAddRepoAsyncCLIRegistersWithoutClone` (81) | Run add-repo async with remote/ref/required commit/depth/refresh never; exit 0 and exact `queued repo\n`; subsequent list exits 0 and starts `repo\tmain\t`, proving legacy short-branch column. One-shot async CLI does not clone. |
| `TestAddRepoAsyncCLIFlagValidation` (113) | Table of eight named invalid cases: prepared-gitdir without async→`--prepared-gitdir requires --async`; prepared-gitdir without git-dir→`--git-dir is required with --prepared-gitdir`; async clone without remote→`--remote is required`; inline credential async→ambient-credentials error; required commit without explicit ref→explicit-ref error; malformed OID→full OID error; negative depth→must not be negative; simultaneous ref/branch→cannot be used together. Each exits nonzero and stderr contains expected diagnostic. |
| `TestPrepareCLIReportsQueuedPrepare` (175) | Register async repo successfully, then `prepare --name repo`; exit 0 and exact `preparing repo\n`. |

## Dependencies and interfaces

Call the public Rust CLI `run` interface or launch built executable with isolated `ARTIFACT_FS_ROOT`. Status tests may call private `format_status_line` only if colocated, matching source package tests; process harness must not rely on Go package internals. Preserve temp root and byte-exact writer capture.

## Ownership, concurrency, and errors

Restore environment variables after each case; tests should not run concurrently if environment mutation is process-global. Every invocation captures separate stdout/stderr and checks code. Isolate persistent registry/database per test. No FUSE mount or network required: async registration and prepare command queue are exercised without starting the long-running daemon.

## Implementation steps

- [ ] Port the four formatter tests as unit tests with exact timestamp, default fields, redaction, and one-line checks.
- [ ] Port async registration and prepare CLI command tests with fresh state roots; assert exact output and list branch formatting.
- [ ] Port `TestAddRepoAsyncCLIFlagValidation` table one-for-one, preserving each case name and expected message substring.
- [ ] Future narrow validation: run CLI test module and CLI integration test target; require all seven named cases and eight validation subcases to pass.

## Validation and acceptance

Go reference: `go test ./internal/cli`. Rust tests are the acceptance criteria; Rust cannot be covered by running the Go source tests. Review focus: default `--ref` does not mask whether explicitly supplied when `--require-commit` is used; exact error text; no remote clone in CLI async registration; list output remains tab-separated and strips only heads prefix. Future command: `cargo test cli` (target provisional).

## Boundary questions for phase 2

Determine whether command tests invoke a library entrypoint or subprocess and how environment isolation works on each platform. Keep output assertions independent of parser-specific usage formatting.
