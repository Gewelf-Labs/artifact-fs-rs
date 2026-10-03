# internal/model/types.go — Rust Implementation Plan

> **Milestone ownership:** See the [ownership register](../ownership.md) and [primary milestone M1](../milestones/m1.md). These fix destination paths and execution order; source/test coverage below remains required.

> **Phase 2 amendment:** Apply the [joined boundary decisions](../phase-2-boundaries.md) and this source's row in the [complete file reconciliation](../phase-2-files.md). They supersede conflicting Rust interface, ownership, module-placement and boundary-question proposals below. Original source behavior and symbol/test coverage remain required.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task after the pending cross-file review. Steps use checkbox syntax for tracking.

**Goal:** Define one canonical set of shared domain types, filesystem path policy, and cross-module store contracts.
**Architecture:** Provisional src/model.rs or src/model/mod.rs, imported by all internal modules. This is the canonical contract owner; avoid duplicate subset traits in consumers.
**Tech Stack:** Rust standard types; an async cancellation crate remains an unverified candidate for phase 2. This file does not require URL or regex parsing.
**Spec:** [Planning brief](../brief.md), repository AGENTS.md, and the Go source below.
**Status:** Phase 1 draft; cross-file review and roadmap pending.
**Author:** GPT-6 Luna, high effort; agent interface has no speed selector.

## Source and destination

Source internal/model/types.go (1–244), production, no build tags. Proposed destination src/model.rs. Public types/constants/interfaces are shared across daemon, FUSE, gitstore, registry, snapshot, overlay and hydrator. Inventory contains no internal/model test file; contract tests described below are additions, not ports of existing tests.

## Behavioral contract and source coverage

Preserve ErrBlobTooLarge; newtype RepoID; SourceRequirement {Ref, RequiredCommit, Depth}; PreparedSource {Ref, Commit, Verified, Acquired}; every RepoConfig field (identity, mount and state paths, remote/redacted URL, branch/refresh, Git/overlay/cache/meta paths, enable/prepared/fetch state, required source/history/refresh policy, acquisition receipt, config version); RepoRuntimeState status, HEAD, generation, fetch/divergence/hydration/overlay/source state; four PrepareState* string constants. BaseNode contains repo/path/type/mode/OID/size state and size; OverlayKind has exactly create/modify/delete/rename/mkdir/symlink; MaxSymlinkTargetBytes=4096; OverlayEntry preserves backing path, mode, size, timestamps, source metadata and target path; HydrationTask preserves priority/reason/enqueue time.

Inventoried function mapping: IsDeleted (129) returns true only for delete kind. NodeType (133) maps mkdir to dir and symlink to symlink; all other kinds map file. CleanPath (157) returns . for empty/root/dot, applies host filepath.Clean, maps cleaned root to ., strips one leading /, and maps empty result to . ValidateRepoName (173) rejects empty, slash or backslash, exact .., and any name containing ..; it otherwise returns success. Preserve actual Go host-path semantics for targeted Linux/macOS; do not silently broaden OS guarantees.

Canonical interfaces and proposed trait equivalents:

| Interface | Methods / behavior |
|---|---|
| Registry | Add/remove/get/list repo configs with caller context and errors. |
| GitStore | Clone (interactive and noninteractive), prepare/fetch source, resolve HEAD, build base tree index, stream blob to cache, bounded binary blob read, ahead/behind, timestamp, index HEAD, prepare branch, validate prepared git dir. Keep byte reads as Vec<u8> and cache streaming. |
| SnapshotStore | Publish generation, get/lookup node, list children. Keep one canonical interface. |
| OverlayStore | Lookup/get, COW copy, create/write/sync/truncate/remove/rename/tree rename/base-derived rename/mkdir/mode/mtime/reconcile/dirty count/prefix listing. Preserve checked base lookup errors. |
| Hydrator | Enqueue one/batch, ensure/open hydrated content, bounded binary blob read, queue depth. |

## Dependencies and interfaces

All nonstandard data below is owned here. These are concrete Rust review candidates, not approved architecture. Use PathBuf only for OS filesystem locations; the String path/target proposals below are provisional and fit UTF-8 fixtures only. Go strings can contain non-UTF-8 bytes, so these cannot be adopted for all repository-relative keys and symlink targets without a byte-preserving representation decision. No lossy decoding is permitted. Blob bodies stay Vec<u8>.

Proposed field layouts:

| Source type | Proposed Rust fields |
|---|---|
| RepoID | RepoID(String), with Display and AsRef<str>. |
| SourceRequirement | ref_name: String, required_commit: String, depth: u32. |
| PreparedSource | ref_name: String, commit: String, verified: bool, acquired: bool. |
| RepoConfig | id: RepoID; name: String; mount_root, mount_path, git_dir, overlay_dir, blob_cache_dir, meta_db_path, overlay_db_path: PathBuf; remote_url, remote_url_redacted, branch, fetch_ref, prepare_state, prepare_error, required_commit, acquired_ref, acquired_commit, config_version: String; refresh_interval: Duration; enabled, prepared_git_dir, remote_refresh_disabled: bool; history_depth: u32; acquired_at: Option<SystemTime>. This accounts for each Go field. |
| RepoRuntimeState | repo_id: RepoID; current_head_oid, current_head_ref, last_fetch_result, state, prepare_error, source_ref, required_commit, acquisition: String; snapshot_generation: i64; last_fetch_at: Option<SystemTime>; ahead_count, behind_count: u32; diverged, dirty_overlay, remote_refresh_disabled: bool; hydrated_blob_count, hydrated_blob_bytes: i64. |
| BaseNode | repo_id: RepoID; path: String; node_type: NodeType; mode: u32; object_oid: String; size_state: SizeState; size_bytes: i64. |
| OverlayEntry | repo_id: RepoID; path: String; kind: OverlayKind; backing_path: String; mode: u32; size_bytes, mtime_unix_ns, ctime_unix_ns: i64; source_oid: String; source_mode: u32; target_path: String. Keep empty strings distinct from SQL NULL unless reviewed. |
| HydrationTask | repo_id: RepoID; path, object_oid: String; size_state: SizeState; size_bytes: i64; priority: i32; reason: String; enqueued_at: SystemTime. |

Own NodeType with File/Dir/Symlink variants; SizeState with Unknown/Known; OverlayKind with Create/Modify/Delete/Rename/Mkdir/Symlink; PrepareState constants; MAX_SYMLINK_TARGET_BYTES: usize = 4096; and BLOB_TOO_LARGE for the source sentinel. Preserve string serialization for persisted states. Proposed shared aliases: StoreResult<T> = Result<T, StoreError>; StoreError = Box<dyn Error + Send + Sync + 'static>; OpContext = tokio_util::sync::CancellationToken. The context type is a provisional crate candidate, with no version claim; phase 2 must decide runtime integration. Context is borrowed by async operations. A cancellation token alone does not carry Go context deadlines or distinguish deadline expiry from caller cancellation; the final context must additionally carry those semantics. The alias below is a cancellation-channel sketch, not a complete context replacement.

Complete provisional canonical trait signatures follow. Names and async design remain review proposals. The receiver/context pattern is explicit on every method:

```rust
trait Registry {
 async fn add_repo(&self, ctx: &OpContext, cfg: RepoConfig) -> StoreResult<()>;
 async fn remove_repo(&self, ctx: &OpContext, name: &str) -> StoreResult<()>;
 async fn get_repo(&self, ctx: &OpContext, name: &str) -> StoreResult<RepoConfig>;
 async fn list_repos(&self, ctx: &OpContext) -> StoreResult<Vec<RepoConfig>>;
}
trait GitStore {
 async fn clone_blobless(&self, ctx: &OpContext, cfg: &RepoConfig) -> StoreResult<()>;
 async fn clone_blobless_noninteractive(&self, ctx: &OpContext, cfg: &RepoConfig) -> StoreResult<()>;
 async fn prepare_source(&self, ctx: &OpContext, cfg: &RepoConfig, requirement: &SourceRequirement) -> StoreResult<PreparedSource>;
 async fn fetch(&self, ctx: &OpContext, repo: &RepoConfig) -> StoreResult<()>;
 async fn fetch_ref_noninteractive(&self, ctx: &OpContext, repo: &RepoConfig, ref_name: &str) -> StoreResult<()>;
 async fn resolve_head(&self, ctx: &OpContext, repo: &RepoConfig) -> StoreResult<(String, String)>;
 async fn build_tree_index(&self, ctx: &OpContext, repo: &RepoConfig, head_oid: &str) -> StoreResult<Vec<BaseNode>>;
 async fn blob_to_cache(&self, ctx: &OpContext, repo: &RepoConfig, object_oid: &str, dst_path: &Path) -> StoreResult<i64>;
 async fn read_blob(&self, ctx: &OpContext, repo: &RepoConfig, object_oid: &str, max_bytes: i64) -> StoreResult<Vec<u8>>;
 async fn compute_ahead_behind(&self, ctx: &OpContext, repo: &RepoConfig) -> StoreResult<(i32, i32, bool)>;
 async fn commit_timestamp(&self, ctx: &OpContext, repo: &RepoConfig, oid: &str) -> StoreResult<i64>;
 async fn read_tree_head(&self, ctx: &OpContext, repo: &RepoConfig) -> StoreResult<()>;
 async fn prepare_fetched_branch(&self, ctx: &OpContext, repo: &RepoConfig, ref_name: &str) -> StoreResult<()>;
 async fn validate_prepared_git_dir(&self, ctx: &OpContext, repo: &RepoConfig) -> StoreResult<()>;
}
trait SnapshotStore {
 async fn publish_generation(&self, ctx: &OpContext, head_oid: &str, ref_name: &str, nodes: &[BaseNode]) -> StoreResult<i64>;
 fn get_node(&self, generation: i64, path: &str) -> Option<BaseNode>;
 async fn lookup_node(&self, ctx: &OpContext, generation: i64, path: &str) -> StoreResult<Option<BaseNode>>;
 async fn list_children(&self, generation: i64, parent_path: &str) -> StoreResult<Vec<BaseNode>>;
}
trait OverlayStore {
 fn get(&self, path: &str) -> Option<OverlayEntry>;
 async fn lookup(&self, ctx: &OpContext, path: &str) -> StoreResult<Option<OverlayEntry>>;
 async fn ensure_copy_on_write(&self, ctx: &OpContext, repo: &RepoConfig, path: &str, base: &BaseNode) -> StoreResult<OverlayEntry>;
 async fn ensure_copy_on_write_from(&self, ctx: &OpContext, repo: &RepoConfig, path: &str, base: &BaseNode, src: &mut File) -> StoreResult<OverlayEntry>;
 async fn create_file(&self, ctx: &OpContext, path: &str, mode: u32) -> StoreResult<OverlayEntry>;
 async fn create_symlink(&self, ctx: &OpContext, path: &str, target: &str) -> StoreResult<OverlayEntry>;
 async fn write_file(&self, ctx: &OpContext, path: &str, off: i64, data: &[u8]) -> StoreResult<usize>;
 async fn sync_file(&self, ctx: &OpContext, path: &str) -> StoreResult<()>;
 async fn truncate(&self, ctx: &OpContext, path: &str, size: i64) -> StoreResult<()>;
 async fn remove(&self, ctx: &OpContext, path: &str) -> StoreResult<()>;
 async fn rename(&self, ctx: &OpContext, old_path: &str, new_path: &str) -> StoreResult<()>;
 async fn rename_tree(&self, ctx: &OpContext, old_path: &str, new_path: &str, source_base_paths: &[String], destination_base_paths: &[String]) -> StoreResult<()>;
 async fn rename_and_mark_modified_from_base(&self, ctx: &OpContext, old_path: &str, new_path: &str, source_oid: &str, source_mode: u32) -> StoreResult<()>;
 async fn mkdir(&self, ctx: &OpContext, path: &str, mode: u32) -> StoreResult<()>;
 async fn set_mode(&self, ctx: &OpContext, path: &str, mode: u32) -> StoreResult<()>;
 async fn set_mtime(&self, ctx: &OpContext, path: &str, time: SystemTime) -> StoreResult<()>;
 async fn reconcile(&self, ctx: &OpContext, base_lookup: &dyn Fn(&str) -> Option<BaseNode>) -> StoreResult<()>;
 async fn reconcile_checked(&self, ctx: &OpContext, base_lookup: &dyn Fn(&str) -> StoreResult<Option<BaseNode>>) -> StoreResult<()>;
 async fn dirty_count(&self, ctx: &OpContext) -> StoreResult<i64>;
 async fn list_by_prefix(&self, ctx: &OpContext, prefix: &str) -> StoreResult<Vec<OverlayEntry>>;
}
trait Hydrator {
 fn enqueue(&self, task: HydrationTask);
 fn enqueue_batch(&self, tasks: Vec<HydrationTask>);
 async fn ensure_hydrated(&self, ctx: &OpContext, repo: &RepoConfig, node: &BaseNode) -> StoreResult<(PathBuf, i64)>;
 async fn open_hydrated(&self, ctx: &OpContext, repo: &RepoConfig, node: &BaseNode) -> StoreResult<(File, i64)>;
 async fn read_blob(&self, ctx: &OpContext, repo: &RepoConfig, node: &BaseNode, max_bytes: i64) -> StoreResult<Vec<u8>>;
 fn queue_depth(&self, repo_id: &RepoID) -> usize;
}
```

This is a complete proposed method inventory matching all source interface members, not approval of async traits, boxed errors, or the cancellation crate. No smaller competing traits should be introduced.

## Ownership, concurrency, and errors

Repo identity and enum types should prevent accidental category mixing, but serialized DB/string compatibility remains required. Preserve exact error meaning for blob-size limits and config validation. CleanPath must be the sole canonical path normalizer; path behavior has platform-specific implications. Store handles are shared across concurrent daemon/FUSE calls, so trait bounds and synchronization are phase-2 decisions.

## Implementation steps

- [ ] Define all structs, fields, enum/string persistence mappings and prepare constants; add compile-time consumer migration only after API review.
- [ ] Add new contract tests for IsDeleted, NodeType, CleanPath and ValidateRepoName; inventory has no Go model test file. Assert delete-only status, type defaults, root/dot/slash normalization, dot segments, leading slash, separators and any .. substring rejection.
- [ ] Define the five canonical traits with source-equivalent method coverage and byte-safe blob signatures; verify each concrete store implements its full contract rather than a local subset.
- [ ] Reference command: go test ./internal/model; future command: cargo test model, pending crate layout.
- [ ] Integration: compile actual registry, snapshot, overlay, gitstore and hydrator implementations against only these canonical contracts.

## Validation and acceptance

Source reference: go test ./internal/model. **Review Focus:** host path cleaning can differ from Go filepath.Clean; keep its supported Linux/macOS behavior, and do not add local normalizers or subset interfaces. No tests have been executed for this plan.

## Boundary questions for phase 2

Reconcile owned-vs-borrowed path and byte types (including non-UTF-8 names and symlink targets), async/context shape with deadlines and cancellation causes, object safety of async traits for dynamic dispatch, and all consumer signatures. Validate signed CLI depth values before conversion to the proposed unsigned fields, without wrapping or narrowing valid Go values; preserve validation-error behavior. The Box-based error candidate needs a typed blob-too-large error and typed cancellation/deadline causes that callers can inspect. Preserve the model.* single source of truth.

