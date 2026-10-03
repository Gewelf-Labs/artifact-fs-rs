# internal/daemon/async_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M6](../milestones/m6.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Port async/sync repository preparation contracts, including process locking, config supersession, durable readiness, cancellation, logging, and generation handoff.
**Architecture:** Rust integration tests using actual temporary registries, local Git repositories, and fake Git executables for deterministic faults; no FUSE required unless named case asserts gate wiring through a fake runtime.
**Tech Stack:** Rust test harness, local Git executable, temp directories, captured structured logs.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, `internal/daemon/async_test.go`.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source `internal/daemon/async_test.go` (1,586 lines). Proposed daemon lifecycle integration suite under `tests/daemon_prepare.rs`; pure ref-normalization cases may be colocated with daemon tests. Rust tests must exercise the replacement service and cannot rely on retained Go internals. Local/bare Git fixtures are deterministic; fake Git scripts exercise waits, errors, phases, timeouts and invocation counts.

## Behavioral contract and source coverage

| Inventory test | Concrete assertions to port |
|---|---|
| `TestAddRepoAsyncRegistersWithoutClone` (23) | Async add persists `preparing`, canonical default fetch ref for branch `master`, and `<root>/repos/repo/git`; no Git clone occurs. |
| `TestAddRepoSyncReregistrationUpdatesExistingCloneBranch` (59) | Register local remote branch main then re-register feature; existing clone HEAD resolves to feature commit. |
| `TestSyncRegistrationIsNotMountedWhilePreparing` (103) | While fake Git clone blocks, registry is `sync-preparing`, `Status` says preparing, `sync_repos` does not add runtime; after release/failure add returns error. |
| `TestSupersededPrepareDoesNotMutateExistingClone` (165) | Hold prepare lock, start retry changing config version, register newer async remote, release; stale call returns `ErrRepoChanged` and original clone origin remains unchanged. |
| `TestRepoPrepareLockSerializesServices` (240) | Two service instances sharing root cannot enter same repo prepare critical section simultaneously; second enters after release. |
| `TestAddRepoAsyncRejectsInlineCredentials` (296) | Async remote with inline username/token is rejected. |
| `TestRunPrepareRejectsPersistedInlineCredentialsBeforeClone` (321) | Persisted unsafe async config fails before Git dir creation; registry ends failed and stored error omits token. |
| `TestAddRepoPreparedGitDirValidation` (367) | Prepared gitdir without async fails; async prepared gitdir without explicit GitDir fails. |
| `TestSameBranchRefPreservesNonBranchNamespaces` (390) | Branch aliases `main`/`origin/main` match `refs/heads/main`; identical tag matches; differing tag or pull refs do not collapse to a branch match. |
| `TestSyncReposSkipsResetWhilePrepareWorkerInFlight` (408) | In-flight token plus open ready gate survives registry sync: runtime stays mounted and gate still succeeds. |
| `TestRestartRunningPrepareSkipsStalePreparingSnapshot` (463) | Stale `preparing` snapshot against persisted `ready` does not reset gate, alter mounted state, or start worker. |
| `TestRunPrepareFailurePersistsRedactedError` (526) | Invalid prepared dir ends failed with nonempty error; later credential-bearing failure is persisted without token. |
| `TestStartPrepareWorkerTimesOutAndPersistsFailed` (576) | Short timeout yields `failed` and exact `prepare timed out`, clears in-flight marker, logs started/failed async lifecycle with clone phase, deadline and timed_out true. |
| `TestMountRepoPreparationTimesOutAndReleasesLock` (633) | Bounded `sync_repos` logs mount failure with deadline exceeded and releases prepare lock after timeout. |
| `TestAddRepoSyncFailureIsLoggedAndPersisted` (688) | Fake Git auth failure returns error; synchronous prepare state remains non-async, stored status error nonempty and no remote/user/credential details leak; start/fail logs include sync+clone phase and are redacted. |
| `TestAddRepoSyncTimeoutIsLoggedAndPersisted` (750) | AddRepo returns deadline exceeded, persisted state remains sync-mode empty state with `prepare timed out`; failure log identifies sync clone timeout. |
| `TestAddRepoSyncCancellationIsLoggedAndPersisted` (789) | Cancel blocked clone; return canceled, persist `prepare canceled` while prepare state remains sync-mode, log canceled state/flag. |
| `TestAddRepoSyncBuildTreeCancellationIsPersisted` (837) | Cancel blocked `ls-tree`; return canceled, persist `prepare canceled`; lifecycle log phase is `build_tree` and state canceled. |
| `TestSyncPrepareRetryPersistsCurrentFailure` (894) | Failed retry replaces stale previous prepare error with current fake Git diagnostic. |
| `TestRunPrepareReportsRemoteConfigurationPhase` (929) | Existing clone remote setup failure logs `configure_remote`, never mislabels it `update_branch`. |
| `TestAddRepoSyncFailureDoesNotOverwriteNewerConfig` (969) | While sync clone blocked, newer async registration wins; old failure cannot replace branch, preparing state, or clear error. |
| `TestRunPreparePreparedGitDirPublishesSnapshotAndMarksReady` (1018) | Prepared external gitdir fetch builds nonzero snapshot generation containing README, persists ready/empty error; completion structured log identifies async/prepared_git_dir/complete and generation. |
| `TestSyncPrepareRetainsPreviousGenerationForDaemonHandoff` (1107) | Publish known prior generation, sync prepare same repo, and verify old generation/root node still exists for a daemon serving it. |
| `TestSizeUpdateBatcherFlushesOnStop` (1160) | Cancel batcher and stop; queued OID sizes for both files become known with exact 10/20 byte sizes. |
| `TestRunPrepareFreshCloneSkipsSecondFetchForBranchFetchRef` (1201) | For `master`, `refs/heads/master`, `origin/master`, `refs/remotes/origin/master`, a fresh clone runs no additional `fetch` command and reaches ready. |
| `TestRunPrepareDoesNotOpenGateWhenReadyPersistenceFails` (1277) | Close registry before preparation; ready persistence failure is returned and gate remains closed through bounded wait. |
| `TestRunPrepareDoesNotMarkSupersededConfigReady` (1328) | Replace prepared gitdir/config before old worker runs; stale run reports superseded and new config remains preparing with second GitDir. |
| `TestRunPrepareDoesNotMarkSupersededConfigFailed` (1378) | Stale run that fails validation cannot mark newer config failed or add error; newer remains preparing. |
| `TestPrepareRequeuesReadyVerifiedSourceForRecovery` (1424) | Ready verified repo whose GitDir is removed can be queued again; recovery reacquires required commit, updates acquisition time, restores HEAD, and does not count receipt as remote refresh. |
| `createPreparedGitDir` (1509) | Fixture helper creates bare remote, committed/pushed worktree and separate gitdir linked to a prepared worktree; preserve relationship and branch. |
| `waitForPrepareState` (1531), `waitFor` (1542) | Poll observable state with 10ms cadence and bounded deadline; fail explicitly on timeout. Replace with deterministic async notifications where feasible, retaining time bounds for process integration. |
| `findJSONLogRecord` (1554) | Decode newline-delimited JSON records and return matching `msg`; malformed records and missing event fail with captured log evidence. |
| `runCmd` (1573), `runCmdOutput` (1578) | Execute fixture Git command, capture combined output, fail on nonzero; no secrets in argv. |

## Dependencies and interfaces

Tests depend on canonical daemon service, registry state/version behavior, snapshot generation API, model preparation states, and actual Git wrapper. Keep fixture Git setup commands separate from the fake Git under test. Async worker tests should expose completion/state through public observable behavior or the smallest colocated test hook; do not invent a subset production interface.

## Ownership, concurrency, and errors

Every blocked fake process uses a release marker/channel and cleanup guard; never leave sleeps running. Prepare lock tests use two services and shared state root to verify OS lock semantics. Preserve context cancellation versus timeout distinction, `ErrRepoChanged` cause identity, and failure persistence only for current config. Store safe errors and logs after remote redaction. Tests with closed registry must avoid deferred service close assumptions that mask the intended error.

## Implementation steps

- [ ] Port validation/config/ref tests and cross-service lock serialization first.
- [ ] Port sync/async registration, re-registration, stale config races, and “do not mount while sync prepare” cases using local repositories and blocking fake Git.
- [ ] Port async prepared-gitdir success, failure, ready-gate ordering and recovery; assert persisted registry plus actual snapshot contents/generations.
- [ ] Port cancellation, timeout, phase classification and credential redaction cases, checking structured JSON fields and absence of remote secrets.
- [ ] Port size batcher flush and redundant-fetch command sequence cases.
- [ ] Future validation: Rust daemon prepare integration target against local Git; Linux mounted cases use [Linux FUSE Docker guide](../linux-fuse-docker.md), no Docker execution while planning. Native macFUSE remains separate.

## Validation and acceptance

Go reference: `go test ./internal/daemon -run 'Test(AddRepo|SyncRegistration|Superseded|RepoPrepare|RunPrepare|StartPrepare|MountRepo|SameBranch|RestartRunning|SyncRepos|SizeUpdate|PrepareRequeues)'`. Port all 29 tests above, including the four fixture helpers. Review focus: lock scope across services; config version prevents stale clone mutation/state writes; sync prepare does not mount; async persistence failure never opens gate; verified receipt recovery; inline credential guard runs before clone; branch alias optimization avoids second fetch; cancellation persists the right synchronous error. Local Git and fake executable required; integration mounted behavior is defined by shared Docker guide and platform availability. Future command: `cargo test --test daemon_prepare`.

## Boundary questions for phase 2

Confirm test hooks vs public service observability; decide whether fake-process tests need a shared process-runner injection seam. Confirm registry, snapshot, and mount gate Rust owners before stabilizing test fixture helpers.
