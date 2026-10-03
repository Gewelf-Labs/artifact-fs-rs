# internal/cli/cli.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M6](../milestones/m6.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Preserve the `artifact-fs` command tree, option validation, output, exit codes, service lifetime, and status formatting in Rust.
**Architecture:** Provisional thin `cli` layer calling the canonical daemon service; use an argument parser only after phase-2 crate dependency review.
**Tech Stack:** Rust standard library I/O/path/env/runtime facilities; CLI parser candidate remains unselected.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and `internal/cli/cli.go`.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source `internal/cli/cli.go` (341 lines; inventory baseline). Proposed `src/cli.rs` or `src/cli/mod.rs`, wired only through `cmd/artifact-fs` (the sole binary entrypoint). No tests are executed by this plan; port `cli_test.go` individually. Keep stderr JSON logging and stdout command results distinct.

## Behavioral contract and source coverage

| Inventory symbol (line) | Responsibility |
|---|---|
| `Run` (21) | Read `ARTIFACT_FS_ROOT` over OS default; create `artifact-fs` app and inject passed stdout/stderr/context. Preserve commands and flags: `daemon` (`--root` defaults `<state-root>/mnt`, hydration concurrency 4); `add-repo` name/remote/branch/ref/require-commit/depth/refresh/mount-root/async/prepared-gitdir/git-dir/fetch-ref; `remove-repo`, `status`, `fetch`, `prepare`, `list-repos`, `remount`, `unmount`, hidden `fsmonitor-hook --name`, `set-refresh --name --interval`; stubs `evict-cache`, `gc`, `doctor`, `prefetch`. Create/close daemon service per action except long-running daemon action. Set mount root independently from state root. Add-repo trims values, rejects branch+explicit ref, requires explicit ref for required commit, validates prepared-gitdir prerequisites, name and remote, parses refresh, creates config fields, calls sync/async service and prints exactly `added NAME\n` or `queued NAME\n`. List shortens only `refs/heads/` and prints tab-separated name/ref/mount path/redacted URL. Name commands trim and require name; preserve action outputs. `set-refresh` prints `never` or parsed duration. Hidden hook writes NUL protocol to stdout. On app error print one line to stderr and return 1; otherwise 0. |
| `defaultRoot` (251) | macOS: `$HOME/.local/share/artifact-fs` if home lookup succeeds; otherwise `/var/lib/artifact-fs`, also Linux default. |
| `withService` (261) | Construct JSON info logger on stderr, `daemon.New(ctx, root, logger)`, defer close, run action. |
| `nameCommand` (274) | One required `--name` flag, trim and validate, pass shared context/service/name/output writer to callback. |
| `formatStatusLine` (289) | Single-line key/value status order: repo, state, head, ref, source_ref, required_commit, acquisition, base_commit, remote_refresh, ahead, behind, diverged, last_fetch, result, prepare_error, hydrated_blobs, hydrated_bytes, overlay_dirty. Empty required commit→`none`; acquisition→`not_required`; refresh boolean→enabled/disabled; base_commit mirrors current head. |
| `formatLastFetchAt` (310) | Zero time→`never`; otherwise RFC3339. |
| `formatLastFetchResult` (317) | Whitespace-only→`never`; otherwise preserve result string. |
| `formatPrepareError` (324) | Blank→`none`; apply `auth.RedactString`, collapse all whitespace into `_` so output cannot span lines. |
| `stubCommand` (331) | Keep optional name flag but print exactly `<command> not implemented yet\n`, return success. |

## Dependencies and interfaces

Use `model::RepoConfig` and `model::RepoRuntimeState` directly. Candidate typed Rust CLI boundary:

```rust
pub fn run(
    ctx: &runtime::CancellationToken,
    args: &[OsString],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> i32;

fn default_root() -> PathBuf;
fn format_status_line(state: &model::RepoRuntimeState) -> String;
fn format_last_fetch_at(at: Option<SystemTime>) -> String;
fn format_last_fetch_result(result: &str) -> &str;
fn format_prepare_error(error: &str) -> String;
fn with_service<T>(
    ctx: &runtime::CancellationToken,
    state_root: &Path,
    stderr: &mut dyn Write,
    action: impl FnOnce(&daemon::Service) -> Result<T, daemon::ServiceError>,
) -> Result<T, daemon::ServiceError>;
```

The `run` return remains process exit code `i32`; all argument and path values use standard-library `OsString`/`PathBuf`, while flags and values represented by `model::RepoConfig` remain UTF-8 text. `runtime::CancellationToken` is the proposed shared owner noted in the daemon plan. `daemon::ServiceError` and `daemon::Service` belong to the daemon module. The `with_service` closure borrows a service that is closed before return on either success or failure. Use a parser-owned command/context type only inside `cli`; do not expose it through daemon APIs.

The CLI calls daemon methods with these typed shapes from the matching daemon proposal: `Service::new(&CancellationToken, PathBuf, Arc<dyn observability::Logger>) -> Result<Service>`; `start(&CancellationToken) -> Result<()>`; `add_repo_with_options(&CancellationToken, model::RepoConfig, daemon::AddRepoOptions) -> Result<()>`; `remove_repo`, `fetch_now`, `prepare`, `remount`, and `unmount` take `(&CancellationToken, &str) -> Result<()>`; `status(&CancellationToken, &str) -> Result<model::RepoRuntimeState>`; `list_repos(&CancellationToken) -> Result<Vec<model::RepoConfig>>`; `fsmonitor_hook(&CancellationToken, &str, &mut dyn Write) -> Result<()>`; `set_refresh(&CancellationToken, &str, Duration, bool) -> Result<()>`; and `parse_refresh(&str) -> Result<Duration>`. These are proposed signatures for phase-2 reconciliation. `RepoConfig`, `RepoRuntimeState`, and `AddRepoOptions` are attributed to `model`/`daemon` as above; no CLI-local shadows should be introduced.

## Ownership, concurrency, and errors

The command action owns its short-lived service and closes it on success/error. Daemon action keeps service open through `Start`, then closes it; a canceled start is success only for cancellation, while other errors bubble up. Preserve stdout/stderr injection for deterministic tests. Avoid constructing service for stub commands. Logger outputs JSON to stderr. Convert path arguments with OS path semantics where feasible; human-facing option values are text. Return user errors via CLI framework formatting then code 1, preserving validation message substrings.

## Implementation steps

- [ ] Add command metadata and root selection; test platform default and `ARTIFACT_FS_ROOT` override plus state-root/mount-root distinction.
- [ ] Implement each real command and exact flags/defaults; test ref/branch and prepared-gitdir validation before service action, sync/async result strings, list columns, and set-refresh output.
- [ ] Implement per-action service creation/close and daemon cancellation; assert errors go only to stderr with exit 1, successes return 0.
- [ ] Port status formatting and hidden hook output; assert field order, RFC3339/never behavior, error redaction and single-line whitespace normalization.
- [ ] Keep unimplemented stubs visibly successful and exact; do not pretend they perform work.
- [ ] Narrow future validation: CLI unit tests for flag parsing/formatting; expected exact stdout and exit codes. Consumer integration uses daemon service with temp state root.

## Validation and acceptance

Source reference: `go test ./internal/cli` (reference only). Port each case in `internal/cli/cli_test.go`; CLI acceptance checks command spelling, aliases/defaults, flags, stdout/stderr separation, output stability and exit status. Review focus: `ARTIFACT_FS_ROOT` versus `daemon --root`, default `--ref` interaction with `--branch`, required commit requires explicit ref, credentials in async remote, exact `never` formatting, and stubs not accidentally creating database state. Future command is provisional: `cargo test cli`.

## Boundary questions for phase 2

Choose argument-parser crate and whether output formatting is a private CLI module or shared status formatter. Agree on context/cancellation type for command actions and error rendering while preserving daemon service API.
