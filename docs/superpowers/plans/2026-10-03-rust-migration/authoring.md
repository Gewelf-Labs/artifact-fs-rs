# Phase 1 authoring instructions

Read `brief.md`, repository `AGENTS.md`, and your actual assigned source files in full (chunk large files to avoid truncation). Consult related sources for context. Use the exact output filename recorded in `inventory.json`. You own only your assigned documents in `files/`. Others are working concurrently; do not overwrite their edits. Do not spawn additional agents or perform the later boundary review.

Each file needs its own plan even when the recommendation is to fold its behavior into a neighboring Rust module. Keep plans proportional: about 50-120 lines for small files and up to 250-400 lines for the largest production/test files. These are guidelines, not limits. Prefer precise tables and short steps over whole translated implementations.

Use this structure:

```markdown
# <exact Go source path> — Rust Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** <file-specific outcome>
**Architecture:** <local proposal, explicitly provisional>
**Tech Stack:** <only required candidates; no unverified version claims>
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination
<exact source path, source line anchors, proposed Rust destination(s), build tags/OS conditions, production/tests/benchmark disposition>

## Behavioral contract and source coverage
<file-specific behavior and constants; every function name from this file's inventory entry appears verbatim in an explicit responsibility mapping; include relevant types/globals. Test files map every Test*/Benchmark* individually with specific assertions. Helpers may be grouped. Cite source lines.>

## Dependencies and interfaces
<imports and known consumers; proposed signatures or test interfaces; define or explicitly attribute every nonstandard type to its owner; distinguish existing source behavior from proposed Rust simplifications>

## Ownership, concurrency, and errors
<actual decisions: borrowed vs owned bytes/paths, handle cleanup, cancellation and lock ordering where applicable, errno/error translation, transaction boundaries; say briefly when a concern does not apply>

## Implementation steps
- [ ] <named behavioral tests and the exact assertions to establish first>
- [ ] <one or more concrete implementation steps, source symbol groups, proposed signatures>
- [ ] <narrow target validation command and expected result; provisional command pending Rust crate creation>
- [ ] <integration check involving actual consumer; concrete failure/success assertions>

## Validation and acceptance
<source Go test reference/command; future Rust command and passing expectations; fixture/platform/env needs; property/stress/negative cases if justified; never imply tests were executed>

## Boundary questions for phase 2
<specific competing responsibilities, signatures, simplifications, or dependencies needing reconciliation; if none, state none identified rather than inventing work>
```

All plans inherit the brief's global constraints. Add a brief file-specific Review Focus within validation (real failure modes, not a generic checklist). Interface proposals should be concrete enough to review, but avoid new traits solely to replace private helpers. Preserve source contracts before proposing simplification. Do not infer Windows filesystem support from a Windows helper file. For logging/auth, follow the actual redaction behavior rather than promising all conceivable secrets are caught.

Rust library APIs are candidates; do not invent exact external API calls or pin versions without verification. Internal proposed signatures can be pseudocode explicitly labeled as proposals. Use stable standard-library constructs where sufficient. No web research is needed for translating source contracts: flag library-specific adapter details for the later review if not locally established.

Before reporting, check every assigned source has a document, every inventoried function name appears, all Test*/Benchmark* cases have a disposition, Markdown references resolve, and no code was changed. Return filenames, unresolved cross-file decisions, and any source behavior surprising enough to affect the migration.
