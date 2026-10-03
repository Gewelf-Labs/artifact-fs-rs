# internal/logging/logging_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M1](../milestones/m1.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Verify that each JSON logger string boundary is redacted without changing numeric fields.
**Architecture:** Tests in src/logging.rs module tests or tests/logging.rs, depending on visibility after phase 2.
**Tech Stack:** Rust test harness, JSON parser candidate only if selected for production; assertions may inspect parsed JSON.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source internal/logging/logging_test.go (1–47), no build tags. One test plus the test-only credentialStringer type and its String method (14). No benchmark.

## Behavioral contract and source coverage

| Inventoried symbol | Disposition |
|---|---|
| String (14) | Preserve a test-only string-convertible value returning the credential URL; Rust analogue should exercise the logging adapter's supported display/stringify path. |
| TestNewJSONLoggerRedactsEveryStringBoundary (16) | Log the secret as message, string field, error, and stringer fields plus numeric attempt=2; assert raw output contains neither username nor password; parse JSON and assert all four strings equal RedactString(secret) and attempt is numeric 2. |

The test also fixes the requested level to Info and checks valid JSON, so assert emitted record exists at that level and output decodes.

## Dependencies and interfaces

Calls NewJSONLogger and auth.RedactString; test writer is in-memory and secret is fixed. If the chosen Rust logging API cannot stringify custom values generically, test the supported display adapter explicitly and document the narrowed API for phase-2 approval.

## Ownership, concurrency, and errors

Captured output is owned by the test buffer. JSON parsing errors fail the test. No concurrency or external services are involved.

## Implementation steps

- [ ] Recreate message, string, error/display and numeric attributes in a memory-backed logger; retain the fixed secret and expected redacted form.
- [ ] Assert no username/password occurs in raw JSON, then decode and assert each text value and typed numeric value.
- [ ] Reference command: go test ./internal/logging; future command: cargo test logging, pending crate layout.

## Validation and acceptance

Source reference: go test ./internal/logging. **Review Focus:** test serialized raw bytes for leakage as well as parsed values; parsing alone can miss accidental extra fields. No tests have been run for this plan.

## Boundary questions for phase 2

Resolve how custom display values and error values enter the chosen logger API.
