# internal/daemon/daemon.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M6](../milestones/m6.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Port daemon lifecycle and repository orchestration while preserving sync/async preparation, durable readiness, snapshots, overlays, mounts, workers, and status behavior.
**Architecture:** Provisional `daemon::Service` coordinator over shared `model`, `gitstore`, `registry`, `snapshot`, `overlay`, `fusefs`, `hydrator`, and `watcher` modules. Candidate signatures below are proposals; the phase-2 review owns final boundary choices.
**Tech Stack:** Rust standard library async/thread primitives as selected by crate architecture; external Git executable; SQLite; platform FUSE and mount adapters.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and `internal/daemon/daemon.go` (source anchors below).
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source is `internal/daemon/daemon.go` (2,360 lines; inventory baseline hash). Proposed destination is `src/daemon/service.rs`, with private lifecycle helpers colocated initially; `sizeUpdateBatcher` may be `size_update_batcher.rs` after boundary review. `mount_check_{linux,darwin}.go` remain separate platform plans. No test code retained as validation of Rust; port named cases from `async_test.go` and `status_test.go` into Rust unit/integration tests. Linux/macOS only are current targets; `unix.Flock` requires an OS lock adapter and FUSE support.

## Behavioral contract and source coverage

The service owns registry sync, prepare locks, snapshots, overlay reconcile, FUSE mount/gate, watcher and refresh workers, and teardown. `ARTIFACT_FS_ROOT` is persistent state; mount root is separately set from daemon `--root`. `AddRepo` defaults to synchronous prepare and returns only after clone/source acquisition and snapshot publish; it does not mount or start workers. `AddRepoWithOptions` async mode only registers `preparing`, rejects inline credentials, and requires a prepared git directory path when requested. Daemon `Start` mounts/syncs entries and polls every 3 seconds. Preserve readiness gate ordering: persist `ready` before transition/reconcile and only `MarkReady` after runtime is current; a failed persistence never opens the gate.

| Inventory symbols (source line) | Responsibility to preserve |
|---|---|
| `Error` (148), `Unwrap` (149), `withPreparationPhase` (151), `preparationFailurePhase` (158) | Phase-tagged errors retain causes; absent phase maps to `unknown`. |
| `withRepoConfigLock` (165), `withRepoPrepareLock` (169), `withRepoLock` (173) | Separate config/prepare advisory lock files under `<root>/config/locks`, exclusive nonblocking lock retry every 25 ms, cancellation-aware, unlock/close on every exit. |
| `configVersionIsCurrent` (203), `New` (211), `SetMountRoot` (231), `SetHydrationConcurrency` (237), `hydrationWorkers` (244), `Close` (251) | Config-version check; open registry, initialize maps and Git batch size 4; ignore blank mount roots/nonpositive concurrency; close stops runtimes, waits prepare workers, closes Git and registry. Failed unmount returns joined errors before dependent shutdown. |
| `Start` (273), `syncRepos` (296), `restartRunningPrepareIfCurrent` (397) | Initial sync then 3-second registry poll; add/remove/disable/config-version reconciliation, mount backoff 30s doubling to 5m, asynchronous gated mounts, skip sync-preparing, avoid stale registry snapshots/restarting in-flight matching workers. |
| `samePrepareConfig` (442), `normalizeSourceConfig` (459), `prepareConfigStillCurrent` (484) | Compare every preparation-affecting field; default branch to `refs/heads/main`, qualify shorthand heads, lowercase/validate full 40/64 hex commit IDs, reject negative depth; re-fetch latest and fill paths before comparison. |
| `AddRepo` (497), `AddRepoWithOptions` (501), `persistSyncPrepareFailure` (572), `persistSyncPrepareSuccess` (591) | Name validation, defaults/path/ref/config version, auth redaction, sync registration state and clone credentials handling; bounded 5s uncanceled durable status write, preserve newer config and sanitize timeout/cancel errors. |
| `RemoveRepo` (601), `ListRepos` (621), `SetRefresh` (625), `updateRuntimeRefresh` (645), `Status` (674), `FetchNow` (697), `Prepare` (726), `Remount` (768), `Unmount` (788) | Version-checked remove after unmount; refresh validation and live interval update; status from memory or persisted state; reject fetch during prepare/failed/disabled; sync or async retry state transitions; remount/unmount API. |
| `prepareRepo` (799), `prepareSource` (882), `recordAcquisition` (900), `ensurePreparedRepo` (910), `publishSnapshot` (1891) | Sync phase logs and redaction; prepare lock/version recheck; existing clone remote configure/fetch/branch update; verified or fresh source; snapshot read/rebuild/publish under config lock; durable verified acquisition; no sync pruning to preserve daemon handoff generation. |
| `mountRepo` (965), `mountAsyncRepo` (1065), `startPrepareWorker` (1141), `supersedePrepare` (1184), `prepareTimeoutDuration` (1190), `resetRunningPrepareState` (1197) | Sync mount ensures preparation and index; overlay reconcile then resolver/FUSE/hydrator; async placeholder uses closed gate and preserves prior snapshot; worker token deduplication, timeout, runtime worker accounting and cancellation; reset gate only for live async runtime. |
| `runPrepare` (1211), `runPrepareAttempt` (1215) | Async state machine: noninteractive ambient credentials, prepared gitdir validation, verified commit acquisition or clone/existing clone fetch, branch update, resolve HEAD, snapshot publish, acquisition record, current config recheck, persist ready, reconcile runtime, open gate, prune older generation. Failure persists redacted `failed` except superseded config; cancellation logs canceled and must not falsely persist failure. Phase and mode/source/deadline/duration fields are contractual structured logs. |
| `defaultFetchRef` (1449), `sameBranchRef` (1456), `canonicalFetchRef` (1460), `branchRefName` (1467) | Normalize branch aliases while preserving tag/pull/non-branch namespaces; fresh branch clone avoids redundant second fetch. |
| `snapshotForPrepare` (1480), `completePreparedRuntime` (1494), `setPrepareState` (1547), `setPrepareStateBeforeReadyGate` (1551), `applyPrepareState` (1555) | Reuse running snapshot without closing it; transition reconcile and generation atomically; verify config before/after and runtime identity; persist state before gate changes; propagate failed/reset/ready gate state correctly. |
| `onHEADChanged` (1592), `scheduleHEADRetry` (1676), `configureStatusOptimization` (1697) | Ignore watcher for fixed required commit; update ref-only change without rebuild; publish on changed OID, transition overlay, retry failed reconcile after 1s, prune old gen only after success; configure Git status hook best-effort. |
| `FSMonitorHook` (1706), `writeHookField` (1734), `fsMonitorDirtyPaths` (1752) | Read overlay entries; output unique sorted `model.CleanPath` dirty paths, both rename endpoints, omit `.`, NUL-terminate token and each field; detect short writes. |
| `refreshLoop` (1775), `readPersistedStatus` (1835), `applySourceStatus` (1877) | Refresh interval default 30s, dynamic updates, fetch timeout 30s, exponential backoff max(max(10m, base)); update last fetch/ahead-behind/degraded state; persisted CLI status reconstructs mount/snapshot/overlay/cache/FETCH_HEAD and acquisition semantics. |
| `newSizeUpdateBatcher` (1916), `Start` (1928), `Add` (1932), `Stop` (1947), `run` (1958), `Flush` (1975) | Batch per-generation OID size updates every 100ms; ignore invalid IDs/generation, last value wins, reject after stop, flush on context/stop and after worker drains. |
| `refreshCommitTime` (1987), `fetchState` (1995), `startRuntime` (2003), `joinRuntimeMount` (2011), `retryRuntimeMount` (2034), `startRepoBackground` (2086) | Commit timestamp warning fallback; ahead/behind fetch state; track runtime before join; mount Join uses independent uncanceled context; retry mount with backoff and race-safe stale mount teardown; refresh always starts and watcher only for movable base. |
| `newRuntimeState` (2118), `setHeadState` (2129), `applyAheadBehind` (2135), `markFetchSuccess` (2141), `markFetchResult` (2146), `markFetchFailure` (2154), `applyHydrationStats` (2159), `blobCacheStats` (2165), `isObjectOIDName` (2195) | Runtime state defaults and transitions; cache stats count regular files named 40/64 hex OIDs only; I/O/stat failures are best effort. |
| `unmount` (2207), `stopRuntime` (2232), `fillPaths` (2281), `ParseRefresh` (2309), `isAsyncRepo` (2323), `shouldMountAsync` (2335), `isPendingOrFailedPrepareState` (2339), `runtimeStateForPrepareState` (2348), `prepareGateError` (2355) | Prevent duplicate stop; wait in-flight mounts, unmount before cancel, keep workers alive on unmount error, fail gate, drain workers and join (30s bound), stop hydrator/batcher then close stores; stable path defaults; parse `never` vs positive duration; prepare-state classification and not-ready fallback. |

Important states/constants include `DefaultHydrationConcurrency=4`, 30-minute prepare timeout, 5-second state-write timeout, 25ms lock retry, 100ms size batch, runtime mounted/unmounted/degraded and preparation sync/async/source/phase/log-state strings (lines 20-75). `Service`, `mountFailure`, `repoRuntime`, `aheadBehind`, `AddRepoOptions`, and `preparationPhaseError` are defined at lines 78-145. Preserve path distinction and no redundant Git index reset after clone.

## Dependencies and interfaces

The following Rust API is a concrete local proposal for review, not an approved crate-wide design. `model::RepoId`, `model::RepoConfig`, `model::RepoRuntimeState`, `model::PreparedSource`, `model::SourceRequirement`, `model::BaseNode`, and `model::OverlayEntry` are owned by the shared `model` module; use these directly. `model::RepoConfig` stays owned when registered or copied into a runtime snapshot; names/ref/OID values are `String` in persisted models and borrowed as `&str` at read-only call boundaries. `Duration`, `PathBuf`, `Read`/`Write`, and `std::io::Error` are standard-library types.

```rust
// Candidate names/types; Result and ServiceError belong to daemon.
pub type Result<T> = std::result::Result<T, ServiceError>;

pub struct AddRepoOptions { pub asynchronous: bool }

pub struct Service { /* state and canonical collaborators below */ }

impl Service {
    pub fn new(
        ctx: &runtime::CancellationToken,
        root: PathBuf,
        logger: Arc<dyn observability::Logger>,
    ) -> Result<Self>;
    pub fn set_mount_root(&self, root: PathBuf);
    pub fn set_hydration_concurrency(&self, workers: usize);
    pub fn start(&self, ctx: &runtime::CancellationToken) -> Result<()>;
    pub fn add_repo(&self, ctx: &runtime::CancellationToken, cfg: model::RepoConfig) -> Result<()>;
    pub fn add_repo_with_options(
        &self, ctx: &runtime::CancellationToken, cfg: model::RepoConfig,
        options: AddRepoOptions,
    ) -> Result<()>;
    pub fn remove_repo(&self, ctx: &runtime::CancellationToken, name: &str) -> Result<()>;
    pub fn list_repos(&self, ctx: &runtime::CancellationToken) -> Result<Vec<model::RepoConfig>>;
    pub fn set_refresh(
        &self, ctx: &runtime::CancellationToken, name: &str,
        interval: Duration, disabled: bool,
    ) -> Result<()>;
    pub fn status(
        &self, ctx: &runtime::CancellationToken, name: &str,
    ) -> Result<model::RepoRuntimeState>;
    pub fn fetch_now(&self, ctx: &runtime::CancellationToken, name: &str) -> Result<()>;
    pub fn prepare(&self, ctx: &runtime::CancellationToken, name: &str) -> Result<()>;
    pub fn remount(&self, ctx: &runtime::CancellationToken, name: &str) -> Result<()>;
    pub fn unmount(&self, ctx: &runtime::CancellationToken, name: &str) -> Result<()>;
    pub fn fsmonitor_hook(&self, ctx: &runtime::CancellationToken, name: &str,
        output: &mut dyn Write) -> Result<()>;
    pub fn close(&self) -> Result<()>;
}

pub fn parse_refresh(value: &str) -> Result<Duration>;
```

`runtime::CancellationToken` is a proposed shared crate cancellation type, pending phase-2 owner selection; each call borrows it and must not retain the borrow in a background worker. If the crate instead uses async task cancellation, the method lifetimes and blocking `Start` contract need reconciliation. `observability::Logger` is a proposed shared logger adapter owned outside daemon; its interface must support structured fields and severity. `ServiceError` is daemon-owned and retains source errors, with variants for `Cancelled`, `DeadlineExceeded`, `RepoNotReady`, `RepoChanged`, path/SQLite/Git/FUSE failures, and aggregate shutdown failures.

Proposed private state ownership: `Service` owns root/configuration, a `Mutex<ServiceState>`, `Arc<dyn model::Registry>`, `Arc<dyn model::GitStore>`, prepare-worker join handles, and process lifetime. `ServiceState` owns `HashMap<model::RepoId, Arc<RepoRuntime>>`, prepare tokens/attempt counters, mount backoff, and `closing`. Each `RepoRuntime` owns its config snapshot, child cancellation token, `Arc<dyn model::SnapshotStore>`, `Arc<dyn model::OverlayStore>`, `Arc<dyn model::Hydrator>`, `Arc<fusefs::Resolver>`, engine, and the concrete `fusefs::MountedFS` handle. Runtime worker handles and mount-join handle belong to the runtime and are drained before stores close. These trait objects must be the canonical shared `model` interfaces, expanded to cover methods daemon and other consumers actually use; do not add daemon-only subset traits. Concrete SQL snapshot/overlay stores and Git store are module-owned implementations. `snapshot::Store`, `overlay::Store`, `gitstore::Store`, `hydrator::Service`, and `fusefs::Resolver/Engine/MountedFS` are proposed module owners for their respective concrete types; later review can choose concrete fields where trait objects add no value.

Private lifecycle signatures should follow these concrete proposal shapes, with blocking synchronous calls and owned return values:

```rust
struct PreparedSnapshot {
    store: Arc<dyn model::SnapshotStore>,
    head_oid: String,
    head_ref: String,
    generation: i64,
}
enum PreparePhase { Validate, ConfigureRemote, Clone, Fetch, UpdateBranch,
    ResolveHead, OpenSnapshot, BuildTree, PublishSnapshot, PersistReady,
    ActivateRuntime, CleanupSnapshot, Complete, Unknown }

fn with_repo_lock<T>(
    &self, ctx: &runtime::CancellationToken, lock_name: &str,
    operation: impl FnOnce() -> Result<T>,
) -> Result<T>;
fn prepare_repo(&self, ctx: &runtime::CancellationToken,
    cfg: model::RepoConfig) -> Result<()>;
fn prepare_source(&self, ctx: &runtime::CancellationToken,
    cfg: &model::RepoConfig) -> Result<model::PreparedSource>;
fn ensure_prepared_repo(&self, ctx: &runtime::CancellationToken,
    cfg: &model::RepoConfig, prune_old_generations: bool) -> Result<PreparedSnapshot>;
fn publish_snapshot(&self, ctx: &runtime::CancellationToken,
    cfg: &model::RepoConfig, store: &dyn model::SnapshotStore,
    oid: &str, ref_name: &str) -> Result<i64>;
fn mount_repo(&self, ctx: &runtime::CancellationToken,
    cfg: model::RepoConfig) -> Result<()>;
fn mount_async_repo(&self, ctx: &runtime::CancellationToken,
    cfg: model::RepoConfig) -> Result<()>;
fn run_prepare_attempt(&self, ctx: &runtime::CancellationToken,
    cfg: model::RepoConfig, attempt: u64) -> Result<()>;
fn complete_prepared_runtime(&self, ctx: &runtime::CancellationToken,
    cfg: &model::RepoConfig, head_oid: &str, head_ref: &str,
    generation: i64) -> Result<()>;
fn on_head_changed(&self, ctx: &runtime::CancellationToken,
    repo_id: model::RepoId) -> Result<()>;
fn stop_runtime(&self, repo_id: model::RepoId) -> Result<()>;
```

`PreparedSnapshot` is daemon-owned because it bundles a store lease with the published identity; `PreparePhase` and `ServiceError` are daemon-owned. `model::SnapshotStore` here means the canonical shared trait, extended with current-state read/update/prune operations required by existing callers; it is not a newly introduced daemon subset. Likewise `model::Registry`, `GitStore`, `OverlayStore`, and `Hydrator` remain canonical owners. Production worker tasks own cloned `Arc`s and child cancellation tokens; no borrowed request/config reference crosses into a worker. The proposed `u64` attempt is an implementation-width choice; persisted/logged value remains integer-compatible with Go's positive attempt counter.

## Ownership, concurrency, and errors

Own runtime config and worker state behind a service mutex; do not hold it across Git, SQLite, FUSE, filesystem, or channel waits. Separate per-repo cross-process config and prepare locks; always acquire prepare before nested config lock as currently done in preparation, and release both with RAII. Use cancellation tokens plus join handles/wait groups. Mount Join intentionally outlives worker cancellation; unmount failure must leave runtime context/workers alive so retry is possible. Keep store handles alive through worker drain; async snapshot can be shared with live runtime but only one owner closes it. Snapshot publication is transactional in its store; overlay reconciliation and resolver generation change happen inside resolver transition. Durable ready persistence precedes gate opening. Redact remote-derived errors before registry/log output; do not include credentials in Git argv. Paths use canonical `model.CleanPath()` behavior. Filesystem/cache scans remain best-effort.

## Implementation steps

- [ ] Port `AddRepoWithOptions` validation/state tests first: invalid name/ref/depth, inline credential rejection for async, sync credential stripping for stored config, defaults, exact sync vs queued behavior.
- [ ] Implement config versioning, `samePrepareConfig`, `normalizeSourceConfig`, independent file locks and lock cancellation; assert two service instances serialize and stale preparation cannot mutate newer config.
- [ ] Implement source preparation and snapshot publication with proposed internal helpers `prepare_source`, `ensure_prepared_repo`, and `publish_snapshot`; preserve verified acquisition receipts and old-generation handoff.
- [ ] Implement sync and async state machines with phase-rich redacted logs, timeout/cancel state persistence, and readiness ordering; test both prepared-gitdir and remote clone branches.
- [ ] Build runtime and gated mount lifecycle, overlay reconciliation, watcher/refresh, hydration size batcher, status reconstruction, mount retry and shutdown; assert failed unmount does not cancel workers and join does not inherit runtime cancellation.
- [ ] Add fsmonitor NUL protocol and path normalization; assert deterministic sorted paths and short-write errors.
- [ ] Narrow validation (provisional until crate exists): daemon unit tests for prepare/state helpers and local-bare-Git integration tests for clone/snapshot/gate transitions; expected all named assertions below pass.
- [ ] Consumer integration: exercise CLI `add-repo` sync/async, `prepare`, `status`, `list-repos`, `fetch`, and `daemon --root`; assert output, exit code, root separation, persisted state, and mounted/gated behavior.

## Validation and acceptance

Port all daemon cases from `internal/daemon/async_test.go` and `status_test.go`; do not count Go test results as Rust coverage. Review focus: stale config racing sync/async preparation; inline credentials in persisted async config; readiness gate opening before durable ready; no second fetch on fresh branch clone; fixed verified source ignoring HEAD watcher; generation retention for daemon handoff; lock release and worker drain on timeout/cancellation/unmount failure; acquisition not reported as later refresh; redacted structured logs; overlay rename endpoints and short NUL writes. Fixtures require Git executable and local bare repos; fake Git scripts test timeout, failure, and command sequence. Linux mounted lifecycle must run inside the [Linux FUSE Docker guide](../linux-fuse-docker.md), preflight `/dev/fuse`, and require the mount smoke test to execute and pass; a skipped mount test or skip-only green result is a failure. The Rust mounted case must assert mount is present, gated access blocks before readiness, access succeeds after ready, shutdown unmounts, and no test mount remains. Do not execute Docker during planning. Native macFUSE needs its own runner. Future command: `cargo test daemon -- --nocapture` (crate/test naming provisional).

## Boundary questions for phase 2

Choose async runtime/threading model and owner of the shared service context; decide whether `sizeUpdateBatcher` is a sibling module; reconcile prepare-lock/config-lock ordering with registry and other consumers; establish final canonical `Service` API and how Rust surfaces mount retry/join errors; specify cross-platform lock adapter scope. Preserve current behavior until those choices are reviewed.
