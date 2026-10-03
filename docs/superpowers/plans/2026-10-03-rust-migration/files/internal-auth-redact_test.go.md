# internal/auth/redact_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M1](../milestones/m1.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Port the behavioral regression suite that defines redaction and credential-detection compatibility.
**Architecture:** Provisional `src/auth/redact_tests.rs` or inline Rust module tests next to `src/auth/redact.rs`; keep test case data and assertions explicit.
**Tech Stack:** Rust test harness and standard string assertions; no extra test dependency required by this file.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source `internal/auth/redact_test.go` (1–613), no build tags. Proposed tests alongside auth implementation under `src/auth/`. No benchmark declarations. Preserve case-level coverage rather than merely translating helper code.

## Behavioral contract and source coverage

| Inventoried symbol | Rust disposition and assertions |
|---|---|
| `TestRedactRemoteURL` (8) | Port all sequential input assertions: normal userinfo/query/fragment masking; malformed percent-encoding and separators; missing scheme delimiters; SSH and SCP query masking; path-split and token-like credentials; commas/semicolons; preserve `@` in benign file and real-host paths. Assert exact identity for benign inputs and no listed secret for unsafe inputs. |
| `TestHasInlineCredentials` (319) | Port every named table row/subtest (normal, malformed, URL typo, SSH/SCP, token username, arbitrary query/fragment, and benign path `@`) and assert the boolean exactly. |
| `TestRedactLogStringRemovesRemoteReferences` (561) | Three remote forms become `REDACTED_REMOTE`; assert host, private path and credentials vanish. For caller-supplied filesystem/host remotes assert exact and truncated suffix references are replaced, preserving `[git stderr truncated]`. |
| `TestRedactLogStringBoundsDiagnostics` (590) | Input twice `maxLogStringBytes`; output stays within cap + marker/newline and contains marker. |
| `containsAny` (597) | Test-only assertion helper; either retain under `#[cfg(test)]` or use standard `contains` iterator while keeping every source assertion's meaning. |
| `stringContains` (606) | Test-only byte-window helper used by `containsAny`; may be folded into that helper if behavior remains equivalent. |

The first test has many focused sequential regressions through lines 8–317; retain each input independently and include the expected-safe strings `https://git.example.com/team/repo@2026/archive.git`, `file:///tmp/repo@2026.git`, `fatal: what? failed issue#123`, and `contact dev@example.com? issue#123`. The table under `TestHasInlineCredentials` is exhaustive source data, not illustrative samples.

## Dependencies and interfaces

Tests call the four functions from `redact.go` and inspect private truncation constants. Keep tests in the same Rust module or expose only the minimum `pub(super)` items. Test fixtures are in-memory strings; no network, filesystem, time or environment dependence.

## Ownership, concurrency, and errors

Tests are deterministic and parallelizable after state-free helpers are ported. Use UTF-8-safe output assertions; the truncation assertion measures emitted bytes as Go does. Expected parser errors are behavior under test, not test failures.

## Implementation steps

- [ ] Port each assertion in `TestRedactRemoteURL`, preserving exact-output checks for known benign forms and secret-absence checks for malformed remotes.
- [ ] Port all named `TestHasInlineCredentials` rows and retain subtest names for failure localization.
- [ ] Port remote removal, supplied remote replacement, truncated remote replacement, and byte-cap assertions in the two `TestRedactLogString*` functions.
- [ ] Replace `containsAny`/`stringContains` with direct standard-library assertions or retain their exact non-empty substring semantics; no production code should depend on them.
- [ ] Reference command: `go test ./internal/auth`; future command: `cargo test auth::redact`, pending crate layout. Require all table rows and regressions to pass.

## Validation and acceptance

Source reference: `go test ./internal/auth`. Acceptance includes all individual cases, named subtests, no leakage assertions, and benign non-redaction. **Review Focus:** do not collapse malformed credential cases into only one “bad URL” case; the source protects against parser-accepted and parser-rejected authority variants. No tests have been run for this plan.

## Boundary questions for phase 2

None specific to the test contract; choose exact test module placement together with the production auth module.
