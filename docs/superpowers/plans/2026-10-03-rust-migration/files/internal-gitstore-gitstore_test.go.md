# internal/gitstore/gitstore_test.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M3](../milestones/m3.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Port the behavioral contract tests for the Git store, preserving real Git fixtures, cancellation, credential safety, staged index state, and batch-worker bounds.
**Architecture:** Provisional `src/gitstore/tests.rs` plus focused test modules; real local Git subprocess fixtures remain integration tests.
**Tech Stack:** Rust test harness selected after crate bootstrap; installed Git and shell fixtures where source uses them.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source `internal/gitstore/gitstore_test.go` (2,893 lines, inventory SHA-256 `64994894e3ac8f0a0050d68c7fc1ae415667385218e1e06d6c88f875db7a6079`). Proposed Rust test modules under `src/gitstore/tests/`. Most tests need an installed Git and temporary local repository; shell-script shims need a Unix shell. Keep Go source tests as reference only: they do not exercise Rust. This inventory file contains no `Benchmark*` declarations.

## Behavioral contract and source coverage

Every inventoried top-level test/helper is mapped below. Line anchors are source declaration lines. Assertions describe the expected observable result, not a substitute for the original fixture setup.

| Source symbol | Required port and assertions |
|---|---|
| `stagedErrorContext.Err` (27) | Preserve deterministic context stub: cancellation begins on configured Err call count. |
| `TestResolveHEADAndBuildTreeIndex` (35) | Real committed README resolves nonempty OID/ref and index contains README as file. |
| `TestBuildTreeIndexPropagatesBatchCancellation` (73) | Fake Git blocks on cat-file; deadline must return `DeadlineExceeded`. |
| `TestBatchResolveSizesDisablesLazyFetch` (94) | Fake Git requires `GIT_NO_LAZY_FETCH=1` and exact batch-check flags; duplicate OID indices both become known size 7. |
| `TestBuildTreeIndexPreservesGitlinkAsDirectory` (137) | Gitlink path remains `dir`, mode 0160000, original OID, known size zero. |
| `TestConfigureStatusOptimizationDoesNotWriteIndex` (172) | Existing `index.lock` remains untouched after fsmonitor setup. |
| `TestFSMonitorHookScriptQuotesArgs` (205) | Name containing command substitution cannot create marker file when generated hook runs. |
| `TestBlobToCacheBinarySafe` (220) | Cache preserves `line\n` byte-for-byte and returns size 5. |
| `TestBlobToCacheHonorsCanceledContext` (258) | Already-canceled call yields cancellation and creates no destination file. |
| `TestReadBlobRespectsMaxBytes` (298) | Exact limit succeeds; one byte below yields `ErrBlobTooLarge`; later read with correct limit still succeeds, proving worker recovery. |
| `TestBuildTreeIndexNonASCIIPaths` (342) | `café.txt` and `日本語.md` remain intact in tree paths. |
| `TestCommitTimestamp` (377) | Commit timestamp parses and lies within the source's ±60 second fixture window. |
| `TestReadTreeHEAD` (405) | Controlled index initialization succeeds on a clean committed repo. |
| `TestEnsureIndexInitializedPreservesStagedEntries` (423) | Cached modification remains staged and intent-to-add flag remains set after ensure. |
| `TestEnsureIndexInitializedDoesNotReadTreeWhenIndexExists` (457) | Git shim log contains only non-mutating `-c core.fsmonitor=false ls-files --stage --`; no read-tree. |
| `TestEnsureIndexInitializedHonorsCanceledContext` (495) | Returns cancellation before touching invalid/missing gitdir. |
| `TestEnsureIndexInitializedRejectsEmptyAlternateIndexPath` (504) | Empty `GIT_INDEX_FILE` is rejected with identifying error. |
| `TestEnsureIndexInitializedCreatesMissingIndex` (512) | Missing default index is recreated with tracked entry. |
| `TestEnsureIndexInitializedPreservesAlternateIndex` (537) | Existing alternate index's staged diff survives; fsmonitor hook is not invoked to replace state. |
| `TestEnsureIndexInitializedCreatesMissingAlternateIndex` (591) | Missing alternate index is initialized at alternate path and contains tracked entry. |
| `TestEnsureIndexInitializedRejectsCorruptIndex` (613) | Corrupt effective index returns error instead of silently replacing it. |
| `TestPrepareFetchedBranchPreservesStagedEntries` (643) | Branch advance preserves staged entries during index transition. |
| `TestPrepareFetchedBranchConflictDoesNotMoveHEAD` (686) | Conflict fails and HEAD remains at old commit. |
| `TestFetchRefNonInteractiveAndPrepareFetchedBranch` (734) | Fetch ref and prepare branch update local target/HEAD as intended without interaction. |
| `TestPrepareFetchedBranchRefusesPreparedGitDirRewind` (789) | Non-fast-forward prepared branch update is rejected and ref/HEAD do not rewind. |
| `TestZeroOIDForGitDirMatchesObjectFormat` (845) | Gitdir object format returns 40 zeros for SHA-1 and 64 for SHA-256. |
| `TestPrepareExistingCloneNonInteractiveUpdatesBranch` (886) | Existing clone fetches configured remote branch and advances prepared branch. |
| `TestPrepareSourceIsShallowAndVerifiesRequiredCommit` (943) | Exact required commit acquisition honors depth, sets expected fixed HEAD, and rejects a changed/missing required commit. |
| `TestPrepareSourceSupportsSHA256Remote` (1120) | SHA-256 source acquires/validates a 64-character OID and usable gitdir. |
| `TestPrepareSourceReacquiresMissingOrCorruptReceiptGitDir` (1177) | Missing and corrupt cached receipt gitdirs are reacquired; result is marked acquired and valid. |
| `TestPrepareSourceReceiptPreservesIndexAndRestoresHEAD` (1284) | Receipt reuse preserves staged index content and restores requested fixed HEAD. |
| `TestCloneBloblessUsesExactCanonicalTag` (1360) | Exact canonical tag is fetched even when it is not default branch; resulting HEAD matches tag target. |
| `TestCloneAndFetchRefSkipTags` (1440) | Clone/fetch arguments do not implicitly fetch tags; unrelated tag refs stay absent. |
| `TestCloneBloblessRetriesTransientTransportErrors` (1514) | Transient transport failure retries, later succeeds, and logs recovery. |
| `TestCloneBloblessDoesNotRetryPermanentError` (1582) | Permanent local failure runs once and is classified non-retryable. |
| `TestCloneBloblessPreservesTransportFailureAtCallerDeadline` (1618) | Deadline during failed transport preserves both transport cause and caller deadline. |
| `TestRetryGitOperationCancellationRacePreservesBothCauses` (1669) | Race between command transport failure and cancellation retains both causes. |
| `TestRetryGitOperationCancellationBeforeNextAttemptPreservesFailure` (1690) | Cancellation during backoff prevents next attempt while retaining prior failure. |
| `TestRetryGitOperationLogsCancellationDuringBackoff` (1716) | Backoff cancellation emits interrupted event with redacted error and cancellation metadata. |
| `TestTransientGitErrorIndependentSignatures` (1735) | Each configured transient signature is recognized independently; permanent symptoms veto retries. |
| `TestTransientGitErrorRejectsStandaloneLocalIndexPackFailure` (1762) | Local `index-pack` failure without transport symptom is not transient. |
| `TestBoundedGitErrorPreservesClassificationAfterTruncation` (1769) | Stderr remains bounded/truncated but tail transport classification still makes error retryable. |
| `TestRedactTruncatedCredentialPrefix` (1790) | Credential fragment cut at truncation boundary is removed from diagnostic. |
| `TestRunGitClassifiesBeforeCredentialRedaction` (1799) | Secret-bearing transient message is retry-classified, while returned error omits secret. |
| `TestRunGitCancellationKillsDescendants` (1820) | Unix process group cancellation kills descendants and returns cancellation. |
| `TestKillCommandProcessGroupReportsExitedProcess` (1862) | Killing already exited child reports process-done result. |
| `TestRetryGitOperationBoundedExhaustion` (1873) | Attempts equal initial try plus configured delays; final error reports attempt count and retryability. |
| `TestRetryGitOperationRedactsExactLocalRemote` (1890) | Exact configured/actual remote URLs are redacted from retry logs/errors. |
| `TestFetchStartsBeforeRemoteLookupCompletes` (1913) | Fetch command begins without blocking on deliberately slow remote lookup. |
| `TestRemoteLookupIncludesConfiguredAndActualOrigin` (1952) | On lookup completion both configured and differing actual origin are passed to redaction. |
| `TestRetryGitOperationPermanentFailures` (1977) | Permanent errors are one-attempt and not retried across configured failure classes. |
| `TestFetchRefNonInteractiveRetriesTransientFailures` (2009) | Noninteractive ref fetch retries transient transport errors and eventually succeeds. |
| `TestPrepareExistingCloneRejectsCredentialedRemoteBeforeSetURL` (2043) | Credentialed remote is rejected before fake Git observes `remote set-url`; secret omitted from error. |
| `TestExistingCloneCredentialOperationsKeepCredentialsOutOfArguments` (2085) | Clone/fetch/set-url credentials only enter environment helper; inspect argv to ensure secret absent. |
| `TestValidatePreparedGitDirRejectsCredentialedOrigin` (2138) | Credentialed origin rejected. |
| `TestValidatePreparedGitDirRejectsMalformedCredentialedOrigin` (2157) | Malformed credential-like origin rejected without exposing secret. |
| `TestValidatePreparedGitDirAllowsAtInHTTPSOriginPath` (2178) | `@` in valid HTTPS path is not mistaken for userinfo. |
| `TestFetchRefNonInteractiveFullRefPreparesDetachedHEAD` (2193) | Full ref fetch uses stable tracking ref and ends detached at fetched commit. |
| `TestCredentialEnvKeepsSecretsOutOfHelperCommand` (2253) | Sanitized URL has no secret; helper command itself contains only env-variable references; username/password are environment values. |
| `TestCredentialEnvScopesCredentialsToOriginalAuthority` (2300) | Credentials answer matching host:port only, not a different authority. |
| `TestCredentialEnvRejectsCredentialedHTTPWithoutAuthority` (2326) | Missing host with userinfo rejected. |
| `TestCredentialEnvNoCredentials` (2333) | Clean HTTPS URL unchanged; environment empty. |
| `TestCredentialEnvAllowsFileURLPathWithAtSign` (2347) | `@` in file path retained; no helper env. |
| `TestCredentialEnvAllowsSCPStyleRootPathWithAtSign` (2362) | SCP remote path with `@` preserved; no helper env. |
| `TestCredentialEnvRejectsQueryAndFragment` (2377) | Each query/fragment variant rejected. |
| `TestCredentialEnvTokenAsUsername` (2394) | Token stripped from URL and not copied into helper command string; helper env exists. |
| `TestCredentialEnvPreservesSSHUsername` (2413) | SSH `git` username retained, no HTTP helper env. |
| `TestCredentialEnvRejectsGitProtocolUsername` (2427) | Inline credentials on git protocol rejected. |
| `TestCredentialEnvRejectsSSHTokenUsername` (2434) | Token-like SSH username rejected. |
| `TestCredentialEnvRejectsSSHPassword` (2441) | SSH password rejected. |
| `TestCredentialEnvRejectsMalformedSSHPassword` (2448) | Every malformed/password-like URL case rejected. |
| `TestCloneBloblessRejectsMalformedCredentialURLBeforeGit` (2466) | Malformed percent escape rejected without invoking Git and without secret in error. |
| `TestCloneBloblessRejectsMalformedHTTPSUserinfoBeforeGit` (2498) | HTTP-like malformed URL rejected before fake Git and redacted. |
| `TestCloneBloblessRejectsMalformedHTTPParseErrorBeforeGit` (2530) | Parse-error HTTP-like credential rejected before Git; token/escape absent from error. |
| `TestCloneBloblessRejectsMalformedGitStyleCredentialBeforeGit` (2562) | Malformed git-style credentials rejected before Git and secret omitted. |
| `TestCloneBloblessRejectsPathSplitHTTPCredentialsBeforeGit` (2594) | Userinfo split into path is rejected before Git and fragments omitted. |
| `TestCredentialEnvRejectsHTTPSLikeUserinfoTypos` (2626) | HTTP scheme typos with credential-like userinfo rejected. |
| `TestCredentialEnvAllowsAtInHTTPSPath` (2640) | Valid HTTPS path containing `@` preserved without helper env. |
| `TestNonInteractiveGitEnvForcesSSHBatchMode` (2654) | Existing identity and other SSH options survive; BatchMode=no removed and yes added. |
| `TestNonInteractiveGitEnvDefaultSSHBatchMode` (2674) | Empty setting yields exact `ssh -o BatchMode=yes`. |
| `TestNonInteractiveGitEnvStripsQuotedBatchMode` (2683) | All quoted/separate/combined spellings are replaced; identity path and yes survive. |
| `TestNonInteractiveGitEnvPreservesProxyCommand` (2711) | Quoted ProxyCommand body remains intact while top-level batch mode is forced. |
| `TestNonInteractiveGitEnvQuotesShellMetacharacters` (2728) | Escaped spaces become quoted args and batch mode remains enabled. |
| `TestNonInteractiveGitEnvPreservesShellExpansion` (2745) | `$HOME` expansion remains active and is not single-quoted. |
| `TestNonInteractiveGitEnvPreservesEscapedDollar` (2762) | Escaped dollar remains literal and not expandable. |
| `TestSetBatchPoolSizeUpdatesExistingAndNewPools` (2779) | Initial limit 4; setting 12 updates extant and later-created pools. |
| `TestReadNullDelimitedRejectsPartialFinalRecord` (2803) | Complete first NUL record delivered; unterminated tail returns unexpected EOF. |
| `TestStreamTreeRecordsPreservesDeadline` (2816) | Blocking fake Git stream returns caller deadline error. |
| `TestBatchPoolBoundsConcurrentProcesses` (2835) | With max 1, second acquisition respects deadline; released worker can be reacquired and closeAll completes. |
| `run` (2863) | Test helper runs command and fails on any nonzero result. |
| `assertArtifactWorktreeConfig` (2868) | Helper verifies exact `core.filemode=true`, `core.ignorecase=false`, and `core.symlinks=true`. |
| `runOutput` (2885) | Helper returns combined command output or fails with command, exit error, and output. |

## Dependencies and interfaces

Tests exercise production plan `internal-gitstore-gitstore.go.md`, canonical model types, Unix/Windows process helpers, Git executable, and auth redaction behavior. Port real local Git fixtures, fake Git shims, temporary indexes and alternate-index environment. Do not claim the Go suite validates Rust. Secret tests may use synthetic secrets only.

## Ownership, concurrency, and errors

Each test owns and cleans its temp repository, Store, subprocesses, and environment changes. Preserve absolute deadlines and bounded waits. Avoid sharing mutable global process environment across parallel tests unless the Rust harness serializes scoped environment mutation. Git-index tests require exclusive fixture repo. Shell fake-Git cases are OS-specific; use the Linux Docker testing guide for mounted Linux/FUSE integration only where relevant.

## Implementation steps

- [ ] Port fixture helpers and isolated real-Git tests for tree build, blob binary transfer, max-size behavior, timestamp, SHA-256 and clone/source flows.
- [ ] Port effective-index tests first and prove staged, intent-to-add, alternate index, corrupt index, and existing-index nonmutation assertions.
- [ ] Port branch transition tests and verify rollback/fast-forward/conflict/staged-state behavior with actual Git refs.
- [ ] Port retry/process tests with fake Git; assert bounded retry attempts, cancellation cause preservation, stderr truncation/classification, and descendant kill on Unix.
- [ ] Port credential URL/env tests as table-driven cases and inspect actual subprocess argv/helper inputs; prove secrets absent from diagnostics and argv.
- [ ] Port noninteractive SSH shell parsing cases, NUL parser/deadline tests, and pool bound/update tests.
- [ ] Run focused Rust test modules and caller integration tests; each assertion above must pass independently.

## Validation and acceptance

Go reference: `go test ./internal/gitstore`; Unix integration: `go test ./internal/gitstore -run 'TestRunGitCancellationKillsDescendants|TestKillCommandProcessGroupReportsExitedProcess'`. Rust test command is provisional. Local Git needed; some Unix subprocess cases need shell. Remote tests should use local fixtures/fake servers exactly as source does; do not introduce a network dependency. **Review Focus:** no staged-index loss, no secret in argv/log/error, correct retry classification after truncation, cancelable descendant process tree, exact refs including full tag/ref and SHA-256, no lazy-fetch batch check, and pool capacity enforced under contention. For mounted Linux FUSE coverage, use [the shared Linux FUSE Docker guide](../linux-fuse-docker.md).

## Boundary questions for phase 2

Coordinate fixture helpers with process-unix tests, decide which real-Git cases are unit versus process integration tests, and reconcile exact URL parser ownership with auth. No source test may be dropped without explicit phase-2 disposition.
