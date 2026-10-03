# internal/logging/logging.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M1](../milestones/m1.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Provide structured JSON logging that redacts string-valued fields and stringifiable errors.
**Architecture:** Provisional src/logging.rs, using a Rust logging/JSON adapter selected during boundary review and the canonical auth redaction function.
**Tech Stack:** Structured logging and JSON writer candidates; no crate/version is approved here.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source internal/logging/logging.go (1–31), unconditional all-platform production code. Proposed destination src/logging.rs. NewJSONLogger is the only inventoried function; proposed signature is new_json_logger(writer: &mut dyn Write, level: Level) -> Logger, subject to logger writer lifetime requirements. Actual consumers include internal/cli command setup and daemon construction.

## Behavioral contract and source coverage

NewJSONLogger(w, level) builds a JSON logger with the requested threshold. Its attribute replacer redacts every string value through auth.RedactString. For “any” values, errors are converted to their error text and fmt.Stringer values to their string text, then replaced with a redacted string. Other non-string values remain typed and unchanged. The function maps log event message and fields through the same replacer; do not limit redaction to message or known field names.

## Dependencies and interfaces

Auth dependency is the canonical redactor from internal/auth/redact.go; preserve one call for each text boundary. Ensure serialization escapes text as JSON and numeric/bool attributes retain types.

## Ownership, concurrency, and errors

Writer ownership/lifetime must match chosen logging crate; do not buffer unboundedly or stringify every value. Error and stringifier conversion happens before JSON serialization, and returned write/serialization errors must follow the logging crate's contract. Logger may be shared across threads; adapter/replacer must be thread-safe.

## Implementation steps

- [ ] Implement a captured-writer test logger and assert the message, string field, error field and stringer field all equal auth::redact_string(secret); assert numeric attempt remains numeric.
- [ ] Implement level filtering and JSON record serialization while applying redaction to every string boundary, including errors and stringifiers.
- [ ] Reference command: go test ./internal/logging; future command: cargo test logging, pending crate layout.
- [ ] Integration: route a credential-bearing Git error through the logger and assert user/token substrings are absent from serialized output while non-string metadata survives.

## Validation and acceptance

Source reference: go test ./internal/logging. **Review Focus:** verify message strings and typed error/stringer fields all pass through auth redaction; non-string values remain typed. No tests have been executed for this plan.

## Boundary questions for phase 2

Select structured logging API/writer ownership with CLI and daemon consumers; keep the auth dependency canonical.
