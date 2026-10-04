# Reference and Acceptance Gaps Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Resolve the Go reference failures and complete semantic, persistence, performance and platform evidence without hiding remaining defects.

**Architecture:** Reuse the existing five suites, strict Go event checker, Rust reliability supervisor, SQLite bridge and crosswalk. Keep Go production repairs in their own reviewed commits/branch with before-and-after evidence. Run discovery and mapping in parallel; final platform acceptance follows the production fixes.

**Tech Stack:** Existing Go/Rust tests and benchmarks, SQLite, Docker Linux, PowerShell 7, GitHub Actions; provisioned Linux/macFUSE runners and an optional disposable VM for durability work.

**Spec:** [Remediation requirements](README.md), [failure map](../../../migration/failure-map.md), [acceptance record](../../../migration/acceptance.md).

## Global Constraints

- All global constraints in the [roadmap](README.md) apply, including byte safety, canonical interfaces, staged-state preservation, no weakened assertions, and no claimed unexecuted platform results.
- Do not silently fix Go while measuring Rust parity. Go reference commits and their new baseline hashes are explicit evidence.
- Keep the existing local/CI entry point and independent jobs. Shared runner/manifest edits have one integration owner.
- Missing mappings are review gaps, not proof of missing behavior. Adding new Go tests changes the inventory; 286/seven and 293 total are starting counts, not permanently hard-coded acceptance numbers.
- No numerical performance gate or new release-support policy is invented by this plan.
- External runner provisioning, pushing and workflow dispatch occur only in an execution scope that authorizes them. This planning request performs none of those actions.

## Review Focus

- An earlier failure can mask a later one, especially overwrite→unlink and setup→rename — V1/V2.
- A warmed cache or changed timing boundary can create a misleading speedup — V5.
- A legacy registry or snapshot schema can fail despite an overlay-only fixture passing — V4.
- A skipped/missing macOS test or a Docker-backed job can look like platform evidence — V6.
- Unreferenced backing files may still be in-flight, foreign, or reached through symlinks — V7.

## Ownership / Branch Boundaries

- Go owner: `internal/fusefs/*`, only diagnosed other Go package files, and dedicated reference reproducers. Suggested execution branch `agent/go-reference-repairs`, created only after the shared harness baseline has a preservable commit/snapshot; never start it from an older branch that omits current uncommitted fixes.
- Five crosswalk reviewers: disjoint source-file rows; one integration owner writes the shared JSON/Markdown outputs.
- Persistence owner: `tests/sqlite_compatibility.rs`, `tests/sqlite-fixture/*`, fixture histories, and separately reviewed orphan recovery.
- Performance owner: `benches/*`, existing Go benchmark files, new report comparer.
- Integration owner: `tests/docker/*`, new platform scripts and workflows. Coordinate with the FUSE/Git plans before editing the manifest.

---

### V1: Isolate and diagnose Go reference EIO failures

**Files:** Create `e2e_reference_regression_test.go` and `tests/diagnostics/go-fuse-io/README.md`; use existing `e2e_test.go`, `e2e_comparison_test.go`, `e2e_sequence_test.go` fixtures and checkpoints.

**Interfaces:** Existing `AFS_TEST_BINARY` and local repository fixtures; top-level tests `TestE2EReferenceDirectoryErrorContract`, `TestE2EReferenceConcurrentDirectoryRename`, `TestE2EReferenceTrackedRename`; opt-in `TestReferenceWarmReadRepetition` stays outside mandatory `TestE2E` discovery and is explicitly required by the benchmark driver. Preserve B1 as a repeated/warm-read correctness failure.

- [ ] Extract independently runnable D2/D3/D4/B1 reproducers without changing assertions or warm-read phase boundaries. Keep the original combined cases. Checkpoint syscall, path, operation index, PID and backend before calls so timeouts retain useful traces.
- [ ] Run each against the frozen Go binary alone, then in original selected ordering. Bisect preceding test groups when ordering changes reproduction. Use bounded repetition and keep every run's outcome; absence of a failure remains unresolved.
- [ ] Enable file/rename/open/read/write/close tracing only in a disposable diagnostic container (`strace` with required ptrace permission), with no credentials in fixtures. Correlate EIO with the actual SQLite, backing-file, hydration, or inode error. The latest D2 failure is `mkdir` setup; the prior run reached cross-parent rename. Do not assume these are one root cause.
- [ ] For each identified cause, add a named deterministic package regression with controlled concurrency/barriers, demonstrate pre-fix failure, and write an exact repair task identifying its owning function/state invariant. That repair task is the required output of diagnosis; do not invent a production patch before the failure is traced.
- [ ] Apply and review each root-cause repair separately; require its deterministic regression, exact mounted reproducer, and relevant Go race test to pass. Record how each D/B ID maps to the cause, including IDs that remain unproven. Commit harness evidence separately from production repairs.

**Verification:** Existing selected runner exercises new `TestE2E` declarations automatically. Focused command inside the Linux environment: `AFS_RUN_E2E_TESTS=1 AFS_TEST_BINARY=/absolute/artifact-fs-go go test -count=1 -run '^TestE2EReference' -timeout 20m -json .`. The warm-read case remains opt-in. A soak is supporting evidence, not a substitute for a failing-before/passing-after regression.

### V2: Repair confirmed Go namespace contracts separately

**Files:** `internal/fusefs/fuse_unix.go`, `internal/fusefs/fuse_unix_test.go`, `e2e_reference_regression_test.go`; unchanged Rust implementation as comparison.

**Interfaces:** Existing inode/path/handle maps, `MountedFS`, canonical `model` interfaces. Go's inode state must distinguish pathname ownership from retained kernel/open references; no parallel filesystem interface. Symlink correction is in kernel attribute projection, matching S1's unchanged persisted `0o120000` mode.

- [ ] Add independent `TestE2EReferenceRenameOverwriteDescriptor` and `TestE2EReferenceReplaceEmptyDirectory`, and retain independent P1/P2 scenarios from S1/S2. The existing Go unit assertion that a displaced inode becomes ESTALE is a known incorrect behavior expectation: replace it with the native contract and preserve before/after evidence.
- [ ] Add `TestDetachedInodeRetainsOpenFileAndLookupReferences`, `TestReplacedDirectoryChildLookupReturnsENOENT`, `TestUnlinkPreservesOpenDescriptor`, and `TestSymlinkAttributesPreserveStoredGitMode`. Assert old metadata/bytes and allowed writes survive, new pathname stays independent, last references reclaim state, D1 returns exactly ENOENT, and mounted symlink permissions are 0777 without rewriting rows.
- [ ] Run narrow `go test -run 'Test(DetachedInode|ReplacedDirectory|UnlinkPreserves|SymlinkAttributes)' ./internal/fusefs` and mounted reproducers; require the new contracts to fail on the old Go baseline.
- [ ] Retain displaced/unlinked inode identity until both lookup and open references are gone; keep existing per-open backing handles and add retained attributes rather than resolving through a removed pathname. A detached replaced directory remains a valid object, but child lookup returns ENOENT. Project symlink permissions at the adapter boundary. Keep file and directory fixes separately reviewable.
- [ ] Run `go test ./internal/fusefs`, `go test -race ./internal/fusefs`, exact paired P1/P2/P3/D1 mounted cases, and both full-state handoffs. Then perform the ordered Go CLI build → vet → package suite. Record the new Go reference hash and commit only Go-owned changes.

### V3: Complete the semantic crosswalk in five bounded batches

**Files:** `tests/crosswalk/main.go`, `tests/crosswalk/main_test.go`, `docs/migration/test-crosswalk.json`, `docs/migration/test-crosswalk.md`; missing Rust assertions belong beside the owned module.

**Interfaces:** Add repeatable `-strict-source-prefix <path>` to the existing checker. Full declaration/hash/reference consistency always runs; only semantic completeness filtering is scoped. Existing `-strict` continues to require all inventoried rows complete.

- [ ] Add checker tests `TestStrictPrefixRejectsIncompleteRows`, `TestStrictPrefixStillRejectsStaleOutsideHashes`, and `TestStrictPrefixDoesNotRequireOtherBatchCompleteness`; demonstrate failure before implementing the new flag. Keep `-refresh` from blessing stale reviews.
- [ ] Assign current declaration batches: persistence (meta/overlay/registry/snapshot, 54), Git/auth/logging (98), FUSE (63), daemon/CLI (45), hydrator/watcher (33). Refresh counts after newly added counterpart tests; every new declaration begins unresolved.
- [ ] For each source file, compare assertions, all subtests, fixtures, errors, side effects and concurrency claims. Mark equivalent existing Rust coverage only after manual review. Where a meaningful assertion is absent, add it and verify the intended faulty behavior is detectable; fix actual mismatches in the owning subsystem task, not by relabeling them.
- [ ] Resolve one source file/coherent contract per review/commit. Run its Rust tests and its prefix gate; update only reviewed source hashes and referenced test bodies. Maintain explicit execution/platform caveats in the row evidence.
- [ ] Require every batch to pass and finally `go run ./tests/crosswalk -strict -json /artifacts/crosswalk-report.json`. Add this strict command to required `checks` once mappings are complete; until then the release checklist requires the existing red strict result to remain explicit.

**Exit:** Zero partial/unresolved current rows with valid hashes, including the seven benchmark contracts after V5. This is traceability evidence, not a coverage percentage or proof of execution on every platform.

### V4: Validate complete historical SQLite schema bundles

**Files:** Add `tests/fixtures/sqlite/releases.json`, complete deduplicated registry/snapshot/overlay SQL bundles and a small manifest verifier in `tests/sqlite-history/`; extend `tests/sqlite_compatibility.rs` and `tests/sqlite-fixture/main.go`.

**Interfaces:** Manifest records inspected tag/ref, resolved commit, original DDL source and SHA-256, complete bundle identity, and whether the entry is covered by an existing support policy or only a test candidate. Reuse the real Go/Rust bridge APIs; do not emulate migrations with ad-hoc SQL.

- [ ] Inventory repository tags and all distinct registry/snapshot/overlay DDL histories. The current local inventory includes `1.0.0-rc.3` through `1.0.0-rc.10`; re-resolve at execution. Do not declare all tags officially supported merely because they exist. Cover each known schema bundle conservatively and document the support-policy boundary.
- [ ] Add manifest tests for duplicate identities, missing bundle members, altered DDL, and unknown/missing declared refs. Verify pinned commits and fixture hashes. Deduplicate identical complete bundles without losing tag→bundle mappings.
- [ ] Extend the real fixture to both historical bundle → Go migration → Rust mutation → Go reopen and historical bundle → Rust migration → Go mutation → Rust reopen. Assert exact surviving raw-byte paths, binary backing bytes, deletes, timestamps, generation/HEAD/ref and receipts; assert documented defaults only for fields absent historically.
- [ ] Require integrity checks after each handoff and a subsequent write/reopen. Run `cargo test --locked --test sqlite_compatibility -- --nocapture`, both daemon handoffs and `checks`. Fail on missing Go/fixtures; never describe these projections as execution of historical binaries.
- [ ] Commit each complete schema-era fixture and any actual migration repair separately; update the declared/tested history matrix.

### V5: Make all seven internal benchmarks comparable

**Files:** `benches/gitstore.rs`, `benches/hydrator.rs`, existing `internal/gitstore/gitstore_benchmark_test.go` / `internal/hydrator/hydrator_benchmark_test.go`; new `tests/benchcmp/{schema.json,main.go,main_test.go}`; `tests/docker/run-linux.sh` benchmark mode.

**Interfaces:** Versioned comparison report: workload/fixture fingerprint, operation/worker/caller counts, timing boundary, iteration/sample count, elapsed samples, correctness counters, allocation metric definition/availability, toolchain/OS/source hashes. Compare allocation metrics only when equivalent accounting is instrumented; label unavailable metrics explicitly rather than substitute RSS or zero.

- [ ] Add comparer tests rejecting missing/duplicate workloads, unequal fixture sizes/fingerprints, unequal operation/completion counts, absent raw samples and failed fetch/verify invariants. A correctness failure invalidates timing acceptance.
- [ ] Review and pair `BenchmarkBuildTreeIndexSynthetic`, `BenchmarkAsyncHydration`, `BenchmarkAsyncHydrationDuplicateReads`, `BenchmarkQueuedDuplicatePrefetch`, `BenchmarkQueuedCachedPrefetch`, `BenchmarkQueuedPrefetchWorkerRamp`, and `BenchmarkAsyncHydrationGitStore`. Match setup/timed sections, caller concurrency, queued-work completion, cache phase and iterations. Use real workloads already present in Rust; do not infer comparability from similar names.
- [ ] Emit at least five independent samples per workload per backend as an initial measurement set, alternate backend order, retain all raw samples and environment/source identities, and report variation. Sample count is a collection rule, not statistical/performance acceptance. Preserve the separate mounted benchmark and correct warm-read labeling.
- [ ] Extend opt-in `benchmark` mode to execute seven matched pairs and validate reports. Run after V1 correctness repairs on the same idle runner with release binaries; do not benchmark concurrently with compile/stress work.
- [ ] Update each benchmark crosswalk row only after boundary review. Publish distributions/ratios and measurement limitations. No automatic “Rust is fast enough” or arbitrary percentage threshold. Commit report tooling and each aligned workload group independently.

### V6: Obtain real hosted/native platform evidence

**Files:** `tests/docker/run-linux.sh`, `tests/docker/run-local.ps1`, `.github/workflows/build-test.yml`; add `tests/platform/run-native-linux.sh`, `tests/platform/run-macos.sh`, and explicit platform workflow configuration; update `docs/migration/testing.md`.

**Interfaces:** Reuse the strict discovered-test/event checker and existing binaries. Platform wrappers select compatible cases explicitly and record every excluded Linux-only gate; they must not label a reduced suite “all-platform acceptance.” Native selected tests run both binaries plus handoffs. Linux-only `/proc`, ENOSPC tmpfs and supervision prerequisites remain declared.

- [ ] Add wrapper preflight/inventory tests proving missing FUSE, missing binaries, unexpected/skipped tests, nonzero test status, and leftover mounts fail. Keep container and native-host outputs under different artifact names.
- [ ] Make a direct-host Ubuntu 24.04 entry point that installs/uses the pinned toolchain versions, builds both CLIs and runs selected/interchange plus applicable reliability gates without Docker. Record kernel/FUSE/Git/toolchain/source identities and retain all outcomes; use Linux-owned fixture storage.
- [ ] Add a macOS wrapper for a pre-provisioned macFUSE runner. Port the current Linux-only selected sequence/interchange prerequisites and native syscall assertions deliberately; do not simply suppress the Linux check or accept skips. Run smoke, Git/namespace/descriptor sequences, handoffs and native unmount/cancellation counterparts. Keep raw Linux `/proc` synchronization gates separate and author native acknowledgement checks for macOS.
- [ ] Configure a manually invoked/release-gated self-hosted macFUSE job with an explicit availability prerequisite. Do not leave ordinary PR jobs indefinitely queued on a nonexistent runner. Preflight absence/unloaded macFUSE is failure for an explicitly requested platform run, and remains “not run” in the overall support matrix.
- [ ] During authorized execution, run the hosted `checks`, `selected`, `reliability`, direct-host Linux and extended stress/benchmark jobs on the same intended source state. Record actual run URLs/artifact digests; validate embedded source hashes. Run macFUSE when its maintained runner is available. No planned YAML is a passing result.
- [ ] Commit platform tooling separately from result updates. Keep native comparison/macFUSE open until artifacts exist; do not relax known Go failures to get a green badge.

### V7: Close orphan and durability claims only with appropriate evidence

**Files:** First document ownership/recovery rules in `docs/migration/storage-durability.md`; if safe ownership is established, modify `src/overlay.rs` and the canonical daemon lifecycle in `src/daemon/service.rs`; extend overlay fault tests. Optional later runner files live under `tests/powerloss/` with a versioned case manifest.

**Interfaces:** Recovery runs while holding the existing exclusive repository lifecycle lock, before mounting/starting writers. It may remove only provably owned, direct-child, unreferenced backing artifacts; no glob/age heuristic alone establishes ownership. Preserve referenced, foreign, in-flight, traversal and symlink-escape entries. If old versions provide insufficient ownership evidence, retain those files and report the limitation rather than delete them.

- [ ] Add `orphan_recovery_preserves_live_foreign_and_escaping_paths` using referenced files, the acknowledged displaced orphan, an in-flight file, foreign content and an escaping symlink. Require no symlink traversal and exact bytes for all live entries; establish the ownership proof before adding deletion.
- [ ] If proof is available, add idempotent recovery before writers start, sync the owning directory after deletion, and test restart after interruption during cleanup. Strengthen the existing overlay post-commit crash gate to require cleanup of the specifically owned orphan while retaining the no-data-loss assertion. Repeated recovery and a subsequent mutation must pass.
- [ ] Define a separate disposable VM abrupt-stop procedure with a pinned guest image, a fresh disk overlay per case, acknowledged cut points around backing writes/fsync, directory fsync, SQLite commit/checkpoint, and Git journal transitions. Killing a daemon tests process recovery; stopping the VM tests guest crash behavior. Document virtual disk/cache/host assumptions and retain the recovery disk/logs.
- [ ] On a provisioned runner, stop the VM at each acknowledged point, reboot the same test disk, and verify valid old-or-new state, database integrity, every live backing file, idempotent recovery, preserved staged/local Git state and successful subsequent mutation. Do not run against user data or label this hardware power-loss certification.
- [ ] Update only the durability claims actually supported by those artifacts. Keep physical-device power-loss guarantees outside acceptance unless separately required and tested. Commit cleanup, VM tooling and result documentation as separate deliverables.

## Final Acceptance

- [ ] Go counterpart FUSE/Git fault tests from the other plans run through the same strict supervisor, and attribution is updated from actual results. New red Go counterparts require explicit repair tasks before full acceptance.
- [ ] Run ordered Go build/vet/test and all required local suites; require selected Go/Rust, both handoffs, Rust/Go reliability gates and strict crosswalk completeness to pass.
- [ ] Run optional stress/benchmark workloads completely, with exact bytes and all planned operations/samples rather than a configured count that stopped early.
- [ ] Record supported history/platform outcomes and residual durability/performance limits in acceptance notes. Keep historical failures and reference identities intact.

This plan can complete local tooling and analysis in the current environment. Hosted/native/macFUSE/VM results require those actual environments and remain separate execution gates.
