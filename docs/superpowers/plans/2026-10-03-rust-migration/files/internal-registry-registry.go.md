# internal/registry/registry.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M2](../milestones/m2.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Persist repository configuration, preparation state and acquisition receipts with atomic stale-configuration protection.
**Architecture:** Provisional src/registry.rs backed by shared meta SQLite helpers and canonical model types.
**Tech Stack:** SQLite binding selected with meta; no version/API claims.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source internal/registry/registry.go (1–339), production, no build tags. Proposed src/registry.rs. Persist the existing repos table and legacy additive-column compatibility. ErrRepoChanged is a stable sentinel for compare-and-swap mismatches.

## Behavioral contract and source coverage

| Inventoried symbol | Responsibility |
|---|---|
| New (54), Close (70) | Open DB via meta, run schema migration, then ensure older table columns exist; close DB on any setup failure. Close owned DB handle. |
| AddRepo (72) | Upsert all config/source/preparation columns by repo_id; retain created_at on conflict, update updated_at; convert duration into seconds plus full nanoseconds; default empty ConfigVersion to current Unix ns string; default absent acquisition time to zero. |
| UpdateRefresh (115) | Reject interval <= 0 unless disabled; update seconds, nanoseconds, disabled flag and timestamp; error if no repo row updated. |
| UpdatePrepareState (137) | Update state/error/timestamp for repo ID; source returns SQL error only and does not assert rows affected. |
| BeginPrepare (146) | Compare current config_version for repo ID, atomically clear error/set new state/version/time; zero rows => ErrRepoChanged. |
| UpdatePrepareStateForConfig (165) | Update state/error only when the full listed config identity/source/path/policy/version tuple still matches; zero rows => ErrRepoChanged. |
| RecordAcquisition (198) | Save selected ref/commit and acquisition/update timestamp only if ID, branch, redacted URL, git dir, required commit, depth, refresh policy and config version match; zero rows => ErrRepoChanged. |
| RemoveRepo (225), GetRepo (230), ListRepos (235) | Delete by name; fetch by name; list ordered by name and propagate row/iteration errors. |
| scanRepo (256) | Decode all selected columns, map no-row to “repo not found”; refresh interval prefers positive nanoseconds, falls back to positive seconds, else 30 seconds; integer flags equal 1; positive acquisition ns becomes time. |
| boolToInt (286) | Map false/true to 0/1 for SQLite storage. |
| ensureRepoColumns (293) | Inspect PRAGMA table_info and add only absent source-defined columns with defaults; propagate scan/query/ALTER errors. |

Migration schema at lines 20–48 includes remote_url_secret_ref even though current queries do not select it; preserve this compatibility column. Keep remote_url and remote_url_redacted distinct. Timestamp unit is nanoseconds. Existing rows with only refresh seconds remain readable.

## Dependencies and interfaces

Proposed concrete Store methods follow canonical model.Registry plus prepare-state/acquisition extensions required by daemon callers. SQL parameter binding is mandatory. Existing row scanner may become a private decode helper; no subset trait around model.Registry. Return RepoConfig and PreparedSource using model-owned types. Use shared meta::OpenDB/ExecMigrations.

Concrete method shapes (Store receiver omitted from each; StoreError and OpContext are model/DB adapter candidates): New(ctx, db_path: &Path) -> Result<Store, StoreError>; Close(&mut self) -> Result<(), StoreError>; AddRepo(ctx, cfg: RepoConfig) -> Result<(), StoreError>; UpdateRefresh(ctx, repo_id: RepoID, interval: Duration, disabled: bool) -> Result<(), StoreError>; UpdatePrepareState(ctx, repo_id: RepoID, state: &str, prepare_error: &str) -> Result<(), StoreError>; BeginPrepare(ctx, cfg: &RepoConfig, state: &str, next_version: &str) -> Result<(), StoreError>; UpdatePrepareStateForConfig(ctx, cfg: &RepoConfig, state: &str, prepare_error: &str) -> Result<(), StoreError>; RecordAcquisition(ctx, cfg: &RepoConfig, source: &PreparedSource) -> Result<(), StoreError>; RemoveRepo(ctx, name: &str) -> Result<(), StoreError>; GetRepo(ctx, name: &str) -> Result<RepoConfig, StoreError>; ListRepos(ctx) -> Result<Vec<RepoConfig>, StoreError>. Private helpers should have narrow typed signatures: scan_repo(row: Row) -> Result<RepoConfig, StoreError>, bool_to_int(value: bool) -> i64, ensure_repo_columns(ctx, db: &mut Connection) -> Result<(), StoreError>. Migration is a slice of SQL strings. Preserve ErrRepoChanged as a comparable domain error.

## Ownership, concurrency, and errors

Each update is one SQLite statement; compare-and-swap predicates must remain part of that statement to prevent races. Do not split check and write. Context cancellation applies to SQL calls. Close DB if initialization/migration/column setup fails. Never include full remote credentials in errors or logs; remote URL persistence behavior itself follows existing config storage contract.

## Implementation steps

- [ ] Port schema and old-column migration; create a legacy table fixture and assert each absent column is added while existing values remain.
- [ ] Implement open/close and AddRepo upsert; assert update-by-ID preserves original created time while refreshing all source config and update time.
- [ ] Implement read/decode and refresh compatibility; assert exact nanosecond round-trip, seconds fallback and 30-second default.
- [ ] Implement refresh validation, state updates, begin-prepare CAS, full-config state CAS and acquisition receipt CAS. Assert stale writes return ErrRepoChanged and never alter current state.
- [ ] Implement removal, ordered listing and boolean conversion; assert not-found and SQL errors preserve expected meanings.
- [ ] Reference command: go test ./internal/registry; future command: cargo test registry, pending crate layout.
- [ ] Integration: daemon preparation flow must be unable to publish state or acquisition receipt against a superseded config version.

## Validation and acceptance

Source reference: go test ./internal/registry. **Review Focus:** seconds and nanoseconds are both persisted for legacy compatibility; CAS predicates must be atomic and include exactly the source fields; schema includes currently unused secret-ref column. No tests have been executed for this plan.

## Boundary questions for phase 2

Confirm whether preparation/acquisition methods extend the canonical Registry trait or remain concrete methods used by daemon; coordinate SQLite transaction and error type choices with meta.
