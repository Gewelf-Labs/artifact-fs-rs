# internal/gitstore/gitstore.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M3](../milestones/m3.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Port the Git-backed repository acquisition, indexing, blob I/O, process management, credentials, and status operations while preserving observable Go contracts.
**Architecture:** Provisional `src/gitstore/`; retain Git as an external executable. This boundary proposal is local and awaits phase 2.
**Tech Stack:** Rust standard library for paths, bytes, process/IO; existing repository-selected Git and dependencies. Any process group or libc crate APIs require local verification.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source `internal/gitstore/gitstore.go` (2,415 lines, inventory SHA-256 `03ddde865d501919ba69e10bcc88436676fe29b8d5ba9666845b3adf92991a9e`). Proposed destination `src/gitstore/mod.rs` plus private submodules `acquire.rs`, `retry.rs`, `index.rs`, `blob.rs`, `process.rs`, and `remote.rs`; exact split is provisional. Go production source is cross-platform, with process behavior delegated to `process_unix.go` and `process_windows.go`. This plan includes production only; test inventory is separate.

## Behavioral contract and source coverage

Source anchors below use declaration lines from `inventory.json`; ranges are approximate symbol spans.

| Source symbol(s) | Source responsibility to preserve |
|---|---|
| `Store` type, `GitOperation` type, `GitOperationError.Error` (61), `GitOperationError.Unwrap` (88), `gitCommandError.Error` (115), `gitCommandError.Unwrap` (116), `redactedCause.Error` (118), `redactedCause.Unwrap` (135), `boundedGitError.Write` (178), `boundedGitError.String` (199), `boundedGitError.Retryable` (206), `redactTruncatedCredentialPrefix` (210) | Store owns synchronized per-git-dir cat-file pools, pool limit, retry delays, closed state. Errors preserve causes and context independently. Stderr is bounded to 16 KiB but scans all chunks with overlap to classify transient/permanent symptoms before redaction. Truncated suffix credential prefixes are redacted. Preserve constants, default backoff [250ms, 1s], 250ms command wait delay, and 2 GiB-minus-one read bound. |
| `New` (236), `Close` (249), `SetBatchPoolSize` (267), `CloneBlobless` (282), `CloneBloblessNonInteractive` (286), `cloneBlobless` (290), `PrepareSource` (364), `configureArtifactWorktree` (472), `cloneExactRef` (488), `requiredCommitAvailable` (540), `prepareFixedHEAD` (563), `installGitDir` (581), `invalidateBatchPool` (605) | Default pool size is four. Close is idempotent, marks closed under store lock, removes pools, then closes outside lock. Invalid pool-size values and resizing after close are no-ops. Clones are blobless/no-tags, support named branch and exact non-head ref, create fresh temp destination per retry, apply ArtifactFS config, populate index with `read-tree HEAD`, then rename atomically. Verified preparation validates canonical refs/depth/commit, supports 40/64 hex SHA-1/SHA-256, fetches exact ref with filter/no-tags, verifies exact commit, sets fixed detached HEAD, and replaces gitdir with rollback-capable rename. Receipt reuse requires config match, commit resolvable, and `DIRC` index header. |
| `retryGitOperation` (615), `retryGitOperationForRemotes` (619), `retryGitOperationForRemoteLookup` (625), `gitOperationCauses` (710), `equalJitter` (717), `waitForGitRetry` (725), `isTransientGitError` (736), `containsGitSymptom` (783), `isTransientGitMessage` (792), `Fetch` (798), `FetchRefNonInteractive` (812), `FetchRefWithCredentials` (816), `fetchRef` (824), `startRemotesForLogging` (841) | Retry only classified transient transport errors, stop after configured delay count, jitter in upper half, honor cancellation both before attempt and during backoff, retain both command and caller-context causes. Permanent disk/permission symptoms override transient matches. Log attempts/recovery/interruption using redacted repo/errors/remotes. Fetch skips tags, applies depth when configured, and runs remote URL lookup concurrently for exact log redaction; lookup completion determines whether configured plus actual origin values are known. Ref fetch maps branch and full refs to stable tracking refs. |
| `PrepareExistingCloneNonInteractive` (874), `ConfigureRemoteNonInteractive` (887), `ConfigureRemoteWithCredentials` (891), `configureRemote` (899), `ValidateAmbientRemote` (912), `PrepareFetchedBranch` (926), `refOIDOrZero` (984), `rollbackIndexTransition` (992), `restoreRef` (999), `currentOrEmptyTreeOID` (1006), `readTreeTransition` (1021), `preparedBranchExpectedOID` (1026), `zeroOIDForGitDir` (1041), `ValidatePreparedGitDir` (1056), `ResolveHEAD` (1077) | Existing-clone setup validates ambient URL before set-url, configures origin, fetches selected ref, then prepares branch/HEAD. Branch preparation transitions index with `read-tree -m old new`, compare-and-swap ref updates, sets symbolic HEAD/upstream, and rolls index/ref back on failure. Prepared dirs reject non-fast-forward rewind; zero OID follows SHA-1/SHA-256. Validate gitdir and reject credentialed/malformed origin; detached HEAD reports `DETACHED`. Preserve nuance that upstream failure only warns. |
| `BuildTreeIndex` (1090), `streamTreeRecords` (1135), `readNullDelimited` (1176), `parseTreeRecord` (1198), `batchResolveSizes` (1242), `applyBatchCheckLine` (1312), `BlobToCache` (1332), `fetchBatchToFile` (1373), `ReadBlob` (1389), `readBatchBlob` (1429), `VerifyBlob` (1444) | `ls-tree -r -t -z` records are NUL-delimited raw path bytes, not C-quoted. Reject incomplete final record and malformed tree records. Map modes/types, retain gitlinks as directory entries with gitlink mode/OID and known zero size, add implicit parents/root. Batch size resolution uses `git cat-file --batch-check --buffer` with `GIT_NO_LAZY_FETCH=1`; unresolved sizes remain unknown, log nonfatal failure, cancellation is fatal. Bound/cache OID size lists and propagate size to duplicate nodes. Blob cache writes stream arbitrary bytes to temp file then rename; never convert blob payload to text. Batch reads enforce caller max and hard bound, return canonical `model.ErrBlobTooLarge`; discard/desync workers and retry once except cancellation/too-large. Verify uses `hash-object --no-filters`. |
| `getPool` (1452), `batchPool.acquire` (1480), `batchPool.release` (1528), `batchPool.discard` (1546), `batchPool.signalLocked` (1556), `batchPool.closeAll` (1561), `batchPool.setMaxSize` (1581), `newBatchCatFile` (1612), `batchCatFile.alive` (1638), `batchCatFile.close` (1642), `batchCatFile.kill` (1646), `batchCatFile.shutdown` (1651), `batchCatFile.fetchToFile` (1671), `batchCatFile.readBlob` (1727), `batchCatFile.readObjectSize` (1761) | Pools cap concurrent persistent `git cat-file --batch` processes, wake waiters on lifecycle changes, reserve in-progress creations, discard dead/desynchronized processes, and never return a worker after close. A cat-file worker has exclusive protocol access while leased. Parse exact OID/type/size header; stream exactly size bytes and consume the final LF. Cache writes use same-directory temp and rename; drain content on temp-create failure to preserve protocol sync. Close/kill once and wait/reap child. |
| `CommitTimestamp` (1792), `ReadTreeHEAD` (1806), `EnsureIndexInitialized` (1812), `ConfigureStatusOptimization` (1842), `ComputeAheadBehind` (1880) | Parse `%ct`; explicit `ReadTreeHEAD` is only for controlled preparation because it can discard staged work. Ensure effective default/`GIT_INDEX_FILE` index exists: reject empty alternate path; if it exists, validate via `ls-files --stage --` with fsmonitor disabled and lazy fetch disabled, never refresh; create only missing index with `read-tree HEAD`; propagate corrupt-index errors. Install fsmonitor hook safely, and do not mutate shared index. Ahead/behind uses `HEAD...origin/branch`, unknown revision yields zero counts. |
| `runGit` (1903), `runGitWithEnv` (1907), `runGitDiscardOutputWithEnv` (1911), `runGitWithEnvCapture` (1916), `configureCancelableCommand` (1968) | Execute `git` with argv, `GIT_DIR`, inherited plus explicit env, bounded stderr and optional stdout capture. On failure classify raw stderr before redacting helper credentials and auth URL forms; retain caller cancellation separately. Cancellation kills platform process group helper and bounds wait delay. Never put credentials in argv. |
| `credentialEnv` (1976), `isHTTPRemote` (2047), `isMalformedHTTPUserinfo` (2058), `remoteHasInlineCredentials` (2068), `malformedUserinfoInRemote` (2086), `rawUserinfoCandidateHasPassword` (2099), `schemeLessUserinfoHasPassword` (2136), `isSCPStyleRemote` (2156) | Remove HTTP(S) inline user/password from ps-visible URL; configure one-shot, authority-scoped Git credential helper via environment. Token-as-username maps to password. Preserve SSH username but reject SSH password/token and unsupported credential-bearing protocols. Reject query/fragment, malformed URL/userinfo typos, missing HTTP authority; do not mistake `@` in file/SCP/path for credentials. Follow exact source heuristics and `auth.HasInlineCredentials`; do not promise broader detection. |
| `nonInteractiveGitEnv` (2170), `sshBatchModeCommand` (2174), `splitShellFields` (2203), `isBatchModeOption` (2251), `shellQuote` (2259), `fsmonitorHookScript` (2272), `shellScriptQuote` (2276), `doubleQuote` (2286), `isShellSafe` (2305), `isShellSafeScriptValue` (2318) | Set terminal prompt off and force top-level SSH `BatchMode=yes`, replacing prior top-level batch-mode flags while retaining other parsed options, ProxyCommand semantics, shell expansion, and escaped dollars. Quote reconstructed command tokens and hook argument values with the source's distinct safe-character sets. Hook passes name and caller args safely. |
| `fetchRefTarget` (2331), `branchName` (2352), `rootNode` (2369), `normalizeGitType` (2380), `addImplicitDirs` (2395) | Select branch/full-ref target refs; normalize branch aliases only as source does. Root node is `.` dir mode 0755, empty OID, known size. Symlink mode overrides Git blob type, tree=dir, blob=file, unknown types=file. Add missing parent directories with mode 0755. Path cleanup must follow canonical `model.CleanPath()`; do not add another normalizer. |

## Dependencies and interfaces

Canonical boundary is the full `model.GitStore` contract from `internal/model/types.go`, with shared `model::{RepoConfig, SourceRequirement, PreparedSource, BaseNode, RepoID}` and `model::ErrBlobTooLarge`; do not add a gitstore-specific subset trait. Existing consumers: `daemon.Service` creates/configures the store and calls source preparation, index, index initialization, and branch operations; `hydrator` consumes `BlobToCache`. The following is a concrete local signature proposal for review, not an approved cross-crate API:

```rust
// Proposed shared aliases, owned by the later shared runtime/error/logging design:
// type Cancellation = crate::cancel::Cancellation; // cloneable cancellation + optional deadline
// type Result<T> = std::result::Result<T, crate::error::Error>;
// type Logger = crate::logging::Logger; // shared logger with a default when None
// `model::*` names below are the canonical migrated model types, not gitstore copies.

pub struct Store { /* private shared state */ }

impl Store {
    pub fn new(logger: Option<Arc<Logger>>) -> Self;
    pub fn close(&self); // idempotent; source does not return shutdown errors
    pub fn set_batch_pool_size(&self, n: i64); // n <= 0 is ignored as in Go

    // Full model::GitStore methods:
    pub fn clone_blobless(&self, cancel: &Cancellation, cfg: &model::RepoConfig) -> Result<()>;
    pub fn clone_blobless_non_interactive(&self, cancel: &Cancellation, cfg: &model::RepoConfig) -> Result<()>;
    pub fn prepare_source(&self, cancel: &Cancellation, cfg: &model::RepoConfig,
        requirement: &model::SourceRequirement) -> Result<model::PreparedSource>;
    pub fn fetch(&self, cancel: &Cancellation, repo: &model::RepoConfig) -> Result<()>;
    pub fn fetch_ref_non_interactive(&self, cancel: &Cancellation, repo: &model::RepoConfig,
        ref_name: &str) -> Result<()>;
    pub fn resolve_head(&self, cancel: &Cancellation, repo: &model::RepoConfig)
        -> Result<(String, String)>;
    pub fn build_tree_index(&self, cancel: &Cancellation, repo: &model::RepoConfig,
        head_oid: &str) -> Result<Vec<model::BaseNode>>;
    pub fn blob_to_cache(&self, cancel: &Cancellation, repo: &model::RepoConfig,
        object_oid: &str, dst: &Path) -> Result<i64>;
    pub fn read_blob(&self, cancel: &Cancellation, repo: &model::RepoConfig,
        object_oid: &str, max_bytes: i64) -> Result<Vec<u8>>;
    pub fn verify_blob(&self, cancel: &Cancellation, repo: &model::RepoConfig,
        object_oid: &str, cache_path: &Path) -> Result<bool>;
    pub fn compute_ahead_behind(&self, cancel: &Cancellation, repo: &model::RepoConfig)
        -> Result<(usize, usize, bool)>;
    pub fn commit_timestamp(&self, cancel: &Cancellation, repo: &model::RepoConfig,
        oid: &str) -> Result<i64>;
    pub fn read_tree_head(&self, cancel: &Cancellation, repo: &model::RepoConfig) -> Result<()>;
    pub fn prepare_fetched_branch(&self, cancel: &Cancellation, repo: &model::RepoConfig,
        ref_name: &str) -> Result<()>;
    pub fn validate_prepared_git_dir(&self, cancel: &Cancellation,
        repo: &model::RepoConfig) -> Result<()>;

    // Additional concrete operations used by current daemon/internal callers:
    pub fn fetch_ref_with_credentials(&self, cancel: &Cancellation,
        repo: &model::RepoConfig, ref_name: &str) -> Result<()>;
    pub fn prepare_existing_clone_non_interactive(&self, cancel: &Cancellation,
        repo: &model::RepoConfig) -> Result<()>;
    pub fn configure_remote_non_interactive(&self, cancel: &Cancellation,
        repo: &model::RepoConfig) -> Result<()>;
    pub fn configure_remote_with_credentials(&self, cancel: &Cancellation,
        repo: &model::RepoConfig) -> Result<()>;
    pub fn validate_ambient_remote(&self, repo: &model::RepoConfig) -> Result<()>;
    pub fn ensure_index_initialized(&self, cancel: &Cancellation,
        repo: &model::RepoConfig) -> Result<()>;
    pub fn configure_status_optimization(&self, cancel: &Cancellation,
        repo: &model::RepoConfig, state_root: &Path) -> Result<()>;
}
```

All potentially blocking/process or filesystem operations take `&Cancellation`; the shared cancellation type must represent both cancellation and deadline and return distinguishable errors. `Store::close` is idempotent, so `Drop` may perform best-effort shutdown but cannot replace explicit close error reporting. `RepoConfig` continues to own its persisted string/path fields; borrowed config/ref/OID arguments avoid cloning for call duration. `BuildTreeIndex` materializes model nodes; tree subprocess records are streamed one at a time. `BlobToCache` streams object bytes directly to a temporary file and returns `i64` size; `ReadBlob` intentionally returns owned `Vec<u8>` only for bounded in-memory reads. Keep paths as `Path` at OS filesystem calls and refs/OIDs as validated UTF-8 text. Raw Git path bytes need a later shared-model decision before converting to `BaseNode.path: String`; do not silently lossy-decode. `auth::RedactString`, `auth::RedactLogString`, and `auth::HasInlineCredentials` remain owned by the shared auth module.

Private worker boundary proposal (no new trait):

```rust
struct BatchPool { inner: Arc<BatchPoolInner> }
struct BatchLease { pool: Arc<BatchPoolInner>, worker: Option<BatchCatFile> }
impl BatchPool {
    fn acquire(&self, cancel: &Cancellation) -> Result<BatchLease>;
    fn set_max_size(&self, n: i64);
    fn close_all(&self);
}
impl BatchLease {
    fn fetch_to_file(&mut self, oid: &str, dst: &Path, cancel: &Cancellation) -> Result<i64>;
    fn read_blob(&mut self, oid: &str, max_bytes: i64, cancel: &Cancellation) -> Result<Vec<u8>>;
    fn discard(self);
}
struct BatchCatFile { /* owned child process and buffered protocol streams */ }
fn stream_tree_records<F>(cancel: &Cancellation, git_dir: &Path, head_oid: &str,
    on_record: F) -> Result<()> where F: FnMut(&[u8]) -> Result<()>;
fn read_null_delimited<R: Read, F: FnMut(&[u8]) -> Result<()>>(
    reader: R, on_record: F) -> Result<()>;
fn batch_resolve_sizes(cancel: &Cancellation, repo: &model::RepoConfig,
    nodes: &mut [model::BaseNode], blob_oids: &[String],
    oid_to_node_indices: &HashMap<String, Vec<usize>>) -> Result<()>;
```

These signatures use `std::{path::Path, sync::Arc, collections::HashMap, io::Read}` plus `model` imports. `BatchLease` owns exclusive worker access and returns a healthy worker on drop; explicit `discard(self)` kills/removes a desynchronized or canceled worker. Pool close wakes blocked acquisitions and closes/reaps every owned child. The exact drop/error plumbing and cancellation implementation are shared-runtime decisions for phase 2. Keep `stream_tree_records` callback-based and `BlobToCache` file-streaming; do not collect tree stdout or blob content into a `String`/unbounded `Vec<u8>`.

## Ownership, concurrency, and errors

Store/pool mutexes protect maps and lifecycle state only; never hold the store lock while closing workers or perform I/O under pool locks. Cancellation is explicit per operation; retries must preserve command failure and cancellation as two causes. Worker leases provide exclusive stdin/stdout protocol sequencing; cancellation kills and discards the worker. The SQLite/index state is external: avoid resets except controlled `read-tree` transitions. `CloneBlobless` already seeds index using `read-tree HEAD`; do not add redundant reset. Stderr and logs are sensitive; redact before exposure and avoid credential argv. Raw tree paths and blob bytes are binary data. Candidate/install temp directories must be cleaned on failure and same-filesystem renames retained.

## Implementation steps

- [ ] Write focused contracts for bounded error accumulation/classification/redaction, credentials URL table, NUL record parsing, SHA-1/SHA-256 OIDs, and pool lifecycle before porting implementations.
- [ ] Implement process invocation, bounded stderr, platform cancellation hook, credential environment construction, and retry loop (`runGit*`, `configureCancelableCommand`, `credentialEnv`, `retryGitOperation*`). Assert no credentials in argv/errors/logs and both error causes survive deadline races.
- [ ] Implement clone/exact-ref and verified source acquisition (`CloneBlobless*`, `PrepareSource`, `cloneExactRef`, `installGitDir`, related helpers). Assert blobless/no-tags, canonical tag/ref selection, verified exact SHA-1/SHA-256 commit, rollback on failed install, and staged index state.
- [ ] Implement fetch/configure/ref transition helpers. Assert full refs become detached HEAD, branch changes use compare-and-swap, staged entries survive, conflict/rewind leaves HEAD unchanged, and branch/index rollback errors remain joined.
- [ ] Implement tree stream/parser and batch size resolution. Assert NUL path handling, implicit dirs, symlink/gitlink modes, `GIT_NO_LAZY_FETCH=1`, unresolved sizes remain unknown, and cancellation reaches subprocess.
- [ ] Implement pooled cat-file worker lifecycle and binary cache/read/verify methods. Assert payload bytes never become text, exact byte count and trailing LF, atomic destination rename, max-size rejection, worker discard/retry and cancellation.
- [ ] Implement index initialization/status optimization, timestamps, ahead/behind. Assert existing staged/default or alternate index remains byte/semantic intact, corrupt index fails, and status configuration does not write index.
- [ ] Run narrow gitstore tests, then caller-level daemon/hydrator tests; assert canonical interface implementation and observable behavior at those call sites.

## Validation and acceptance

Go reference command: `go test ./internal/gitstore`; callers: `go test ./internal/daemon ./internal/hydrator`. Future Rust crate commands are provisional (`cargo test gitstore`, then integration tests). Keep local bare fixture behavior; remote tests requiring network remain individually identified by their source test harness. **Review Focus:** malformed credentials must fail before Git starts; classifier must run before redaction/truncation but diagnostics remain bounded; size checks must never trigger lazy network fetch; blob bytes remain binary-safe; all cancellation paths bound process and pipe lifetime; staged index and SHA-256 repository behavior must survive. For mounted Linux integration, use [the shared Linux FUSE Docker guide](../linux-fuse-docker.md).

## Boundary questions for phase 2

Decide module splits (`retry`, `process`, remote auth, batch pool), shared process adapter signature, whether auth credential parsing stays in auth or gitstore, and the model trait method ownership. Preserve the current source behavior until those decisions are reviewed.
