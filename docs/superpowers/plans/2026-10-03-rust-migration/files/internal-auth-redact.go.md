# internal/auth/redact.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M1](../milestones/m1.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Preserve remote credential detection and redaction for remote URLs, diagnostics, and log text.
**Architecture:** Provisional `src/auth/redact.rs`, with a single compiled token-like regex and private parsing helpers. Keep this behavior in one module; do not claim it detects secrets outside the source heuristics.
**Tech Stack:** Rust strings plus external URL-parser and regex-crate candidates; Rust standard library does not provide URL parsing or regular expressions. No crate/version is selected here.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source `internal/auth/redact.go` (1–547); production library, no build tags. Proposed destination `src/auth/redact.rs`, re-exported by `src/auth.rs` or crate module convention. Preserve the URL heuristic; do not turn path cleaning or log formatting into local policy here.

## Behavioral contract and source coverage

Constants `maxLogStringBytes` (16 KiB) and `logStringTruncatedLabel` (`[diagnostic truncated]`), plus case-insensitive `tokenLike` keys, are observable policy. `RedactRemoteURL` (18) returns empty unchanged, masks userinfo when username/password exists, replaces any query and fragment wholesale, and routes parse failures or suspicious malformed HTTP-like authorities through conservative cleanup. `HasInlineCredentials` (78) treats any `?`/`#` as sensitive, recognizes malformed credentials and token-like query keys, preserves ordinary SCP username-only and normal SSH username cases, and treats token-like SSH usernames specially.

Responsibility mapping for every inventoried function:

| Source symbol | Responsibility to port |
|---|---|
| `RedactRemoteURL`, `redactMalformedURL`, `redactQueryFragment` | Parse then mask; preserve malformed fallback, arbitrary query/fragment masking and token-key replacement. |
| `HasInlineCredentials`, `malformedAuthorityStart`, `isHTTPRemoteLike`, `isMalformedHTTPUserinfo` | Detection including malformed/missing separators, query/fragment boundaries, and path-split userinfo. |
| `isRealHost`, `validParsedHostPort`, `isUserLikeHost`, `tokenLikeUsername`, `isKnownSingleLabelGitHost` | Existing host/token heuristics; retain exact host exceptions and port rules. |
| `slashAfterPathAt`, `pathBeforeAtSegmentCount`, `rawUsernameBeforeDelimiter`, `userinfoLikeBeforePath`, `schemeLessUserinfoStart`, `isSCPStyleRemote`, `rawUserinfoCandidateHasPassword` | Raw-authority/SCP classification and malformed candidate boundaries. |
| `RedactString`, `RedactLogString`, `redactTruncatedSensitivePrefix` | Token-wise credential cleanup; additionally remove whole remote references in logs, replace supplied exact/truncated remote values, and byte-bound diagnostics with valid UTF-8 truncation. |
| `shouldRedactRemoteToken`, `redactRemoteToken`, `redactRemoteCore`, `separatorInsideUserinfo`, `completeURLBeforeSeparator`, `authorityStartInCore` | Identify remote tokens, preserve wrappers, split only when comma/semicolon separates remotes rather than userinfo. |
| `hasSeparateRemoteMarker`, `hasSplitRemoteMarker`, `hasRemoteMarker`, `containsRemoteMarker`, `redactSingleRemoteCore`, `remoteStartIndex` | Recognize accepted normal/typo scheme markers and redact the correct remote substring. |

No global mutable state beyond the compiled regex. Preserve source behavior where fragments/userinfo are malformed; do not promise complete secret detection. `RedactLogString` output is capped at source byte count plus marker and newline.

## Dependencies and interfaces

Proposed internal signatures (pseudocode): redact_remote_url(raw: &str) -> String, has_inline_credentials(raw: &str) -> bool, redact_string(input: &str) -> String, redact_log_string(input: &str, sensitive_values: &[&str]) -> String. internal/logging consumes redact_string; daemon and gitstore call these redactors at separate config, error and diagnostic boundaries. CLI wires the logger but does not directly call auth functions. Parser errors must trigger the same raw fallback decisions. Standard Rust strings are UTF-8; diagnostic truncation must not split a code point in emitted text. Preserve byte-oriented prefix matching only where Go operates on UTF-8 bytes.

## Ownership, concurrency, and errors

Functions are pure; regex initialization must be thread-safe and compiled once. Parsing errors are not returned publicly: they select conservative redaction fallback. URL text is owned in returned `String`; inputs are borrowed. Keep any URI crate adapter private.

## Implementation steps

- [ ] Port source-anchored cases in `TestRedactRemoteURL` and `TestHasInlineCredentials` first; assert exact safe URLs as well as absence of each secret.
- [ ] Implement authority classification helpers and both public URL functions with proposed signatures; preserve benign `@` in file/URL paths and SCP username-only behavior.
- [ ] Implement `RedactString`/`RedactLogString`, remote marker scanning, separator classification, sensitive-value replacement and 16 KiB truncation; assert wrapper punctuation and `[diagnostic truncated]`.
- [ ] Run `go test ./internal/auth` as reference; future `cargo test auth::redact` should pass the ported cases, pending crate layout.
- [ ] Integration: invoke logger/auth consumer using malformed, normal, prefixed, second remote references and assert no source test secret remains in captured text.

## Validation and acceptance

Source command: `go test ./internal/auth`. Future Rust tests should cover parse failures, malformed HTTP/SSH/SCP inputs, percent escapes, commas/semicolons inside userinfo, independent multiple remotes, punctuation wrappers, exact and truncated sensitive values, and diagnostic cap. **Review Focus:** parser differences around malformed authorities can expose bytes that Go masks; compare exact output and secret absence against the Go cases. No tests have been executed for this plan.

## Boundary questions for phase 2

Confirm URL parser/regex dependency choices and whether crate module exports match logging and gitstore call sites; do not redesign the redaction policy during translation.
