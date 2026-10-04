# Interrupted Git Installation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Recover G1/G2 offline without losing staged state/local refs, and make the protocol interoperable between updated Go and Rust.

**Architecture:** Add a small versioned, adjacent install journal after exact candidate verification but before moving any old GitDir. Recovery reconciles journal plus observed path state before receipt shortcuts or network work. A successful replacement retains the entire previous GitDir as a durable recovery archive; snapshot/receipt/ready acknowledgement completes the transaction but does not authorize deleting unique user state.

**Tech Stack:** Existing Rust/Go GitStore and registry interfaces, external Git, SQLite receipts/snapshots, same-directory renames/fsync, supervised Linux subprocess SIGKILL tests.

**Spec:** [Remediation requirements](README.md), [G1/G2 evidence](../../../migration/failure-map.md), existing source acquisition/receipt contracts and `AGENTS.md`.

## Global Constraints

- All roadmap constraints apply, especially canonical model interfaces, binary-safe Git access, credential redaction, exact-ref acquisition and staged-index preservation.
- No fetch during matching interrupted-install recovery; never select unrelated `origin/main` or rerun `read-tree` on a surviving candidate index.
- Preserve the entire displaced GitDir, including staged objects, raw index, local refs and reflogs. A new successful receipt does not make the old repository disposable.
- No automatic archive garbage collection in this repair. A future deletion feature requires an explicit ownership/user-state policy and separate tests.
- No arbitrary paths from JSON. Derive managed names from the configured destination, its validated parent, and a validated transaction ID. Reject symlinks and conflicts before mutation; keep unknown artifacts for diagnosis.
- Serialize lifecycle operations per repository using the existing ownership/lock discipline. Journal writes and path reconciliation run inside that ownership scope; two writers cannot independently recover the same transaction.
- Keep Go protocol work in separately reviewed Go reference commits. Old Go does not understand a pending new journal; do not advertise that downgrade path as safe/offline compatible.
- SIGKILL plus fsync-call assertions establishes process recovery and ordering, not physical power-loss durability.

## Review Focus

- Crash after a rename but before the journal phase update must recover from observed state — G2.
- Changed config, malformed/truncated journal, symlink or conflicting destination must fail without fetching or deleting — G1/G2.
- Staged changes/local branches in both the previous repository and the installed candidate must survive retries and acknowledgement — G2/G3.
- Snapshot/receipt/ready failures and crashes during archive finalization must retain an idempotent recovery path — G3.
- Updated Go/Rust must understand each other's transactions; unchanged Go must never be misrepresented as a pending-journal recovery engine — G4/G5.

## File Structure and Canonical Interfaces

- Create `src/gitstore/source_install.rs`: private journal codec, derived paths, reconciliation and archive finalization.
- Modify `src/gitstore/mod.rs` and `src/gitstore/recovery_tests.rs`: install/recovery integration, exact fault checkpoints and old-state assertions.
- Modify `src/model/mod.rs`: add `install_id: Option<String>` to canonical `PreparedSource`; add `GitStore::finalize_source_install(&self, ctx: &OpContext, cfg: &RepoConfig, source: &PreparedSource) -> Result<(), Error>` and `GitStore::source_recoveries(&self, ctx: &OpContext, cfg: &RepoConfig) -> Result<Vec<SourceRecovery>, Error>`. Update all real/fake trait implementations, including tests/bench fixtures; do not add a subset trait or default success stub.
- `SourceRecovery` is a canonical record with transaction ID, acquired ref/commit, previous HEAD, archive/manifest paths and creation time. It describes durable archives; it does not grant authority to delete them.
- Modify `src/daemon/service.rs`: preparation/snapshot/receipt/ready ordering and status reporting. The filesystem manifest is authoritative; avoid a duplicate registry recovery table for this repair. Existing config-fenced registry receipt/state methods remain the service acknowledgement boundary.
- Updated Go uses the same fields in `internal/model/types.go` (`InstallID string`, `FinalizeSourceInstall`, `SourceRecoveries`) and private format in `internal/gitstore/source_install.go`.
- Add shared JSON fixtures under `tests/fixtures/gitstore/`, Go bridge `tests/source-install-fixture/main.go`, and Rust integration `tests/source_install_compatibility.rs`.

## Protocol and Preservation Policy

For destination `repo.git` under an owned parent:

```text
active journal: repo.git.artifact-fs-source-install.json
candidate:      .repo.git.artifact-fs-source-<txid>.candidate
previous repo:  .repo.git.artifact-fs-source-<txid>.backup
archive record: repo.git.artifact-fs-source-recovery-<txid>.json
```

Version 1 uses UTF-8 JSON with a maximum of 64 KiB and these fields: `schema_version`, `transaction_id`, `repo_id`, `config_version`, `remote_url_redacted`, `ref_name`, `required_commit`, `depth`, `old_existed`, `previous_head`, `created_at_ns`, `phase`. Use the existing credential-redaction contract; raw credential-bearing URLs never appear in the journal. The redacted URL is only one field of the existing configuration fence, not a standalone source identity. Match repository/config version, configured destination and exact ref/commit/depth before recovery, then use the existing full registry CAS checks at acknowledgement. `config_version` is the existing string; `previous_head` is the ASCII commit OID (raw HEAD/ref/index bytes stay intact in the backup); nanosecond timestamps are signed 64-bit integers, never floating-point values. Transaction IDs are 64 lowercase hex characters created with exclusive path reservation/collision checks, not names guessed from existing directories. Initial phases: `candidate_ready`, `old_moved`, `candidate_installed`; completed recovery manifests use `archived`.

Use existing JSON tooling with explicit field/type validation; no new serialization framework is needed. Atomic writes: create a same-directory temporary file exclusively, write and sync it, rename to the journal, sync the parent. Sync the affected parent after each namespace rename. Handle Unix/macOS directory sync and Windows compilation explicitly; no silent success where the required durability operation is unsupported.

| Observed state for a matching active journal | Action |
| --- | --- |
| Verified candidate + original destination, no backup | Continue original install while preserving the old directory; do not reset either index |
| Verified candidate + backup, destination absent | Install the verified existing candidate offline |
| Verified destination + backup, candidate absent | Return the installed source/transaction ID without fetch or index initialization |
| Verified destination, no previous directory ever existed | Resume acknowledgement; no backup is expected |
| Any ambiguous combination, altered required HEAD/ref, symlink, missing required object, or identity mismatch | Return a typed conflict/error, retain all paths, do not fetch or guess |

The phase is an ordering hint, not proof that a rename did/did not occur. Reconcile each row with both the saved phase and actual verified repositories. A missing/invalid journal never authorizes guessing ownership of legacy `.artifact-fs-tmp-*` directories. Report those as legacy recovery candidates for manual investigation; do not automatically delete/adopt them.

After installation the service publishes the exact snapshot, records the config-fenced acquisition receipt, persists ready state, and revalidates all three. If old state existed, finalization syncs an `archived` record and atomically converts the active journal to the stable recovery manifest; the old backup remains intact. If no old state existed, it removes only the acknowledged active journal. Finalization is idempotent if interrupted, and status exposes the transaction ID and retained archive location. The existing registry acquisition receipt links the manifest through matching repo/config/ref/commit fields; there is no automatic restore or delete action.

---

### G1: Define the journal and reject unsafe ownership claims

**Interfaces:** Private `load_source_install(destination: &Path, cfg: &RepoConfig, requirement: &SourceRequirement) -> Result<Option<SourceInstall>, Error>` and `write_source_install(install: &SourceInstall) -> Result<(), Error>`. `SourceInstall` owns validated derived paths and the decoded record, not arbitrary caller-supplied paths.

- [ ] Add shared valid/malformed fixtures and Rust tests `source_install_v1_roundtrips`, `invalid_source_install_never_mutates_or_fetches`, and `source_install_paths_cannot_escape_owned_parent`. Cases include unknown version/fields, oversized/truncated JSON, traversal-like ID, wrong repo/config/ref/commit/depth, non-UTF-8 destination parent, symlinks, existing conflicting candidate/backup, and credential-bearing input rejected/redacted without disclosure.
- [ ] Run `cargo test --locked --lib gitstore::source_install:: -- --test-threads=1` after adding tests; require the missing codec/validation contract to fail. Preserve original path/index/ref bytes around every rejected case and assert the fake Git invocation count is zero.
- [ ] Implement the bounded strict codec, exclusive path reservation and atomic write/sync helper under repository ownership. Test exact large nanosecond values in both decoders. Redacted URL equality alone never proves ownership: require the complete config/repository/destination/ref/commit fence.
- [ ] Rerun tests and platform compilation checks; verify raw destination path bytes need not be serialized into JSON. Commit `feat: define validated source install journals`.

### G2: Recover Rust installations before remote access

**Files:** `src/model/mod.rs`, `src/gitstore/mod.rs`, `src/gitstore/source_install.rs`, `src/gitstore/recovery_tests.rs`; update canonical trait consumers/fakes wherever compilation identifies them.

- [ ] Run existing G1/G2 fault gates through the supervised reliability runner and retain their current offline-fetch failures. Add cut points after durable journal creation, after each rename but before phase persistence, and after candidate installation with no receipt. Keep actual child acknowledgement followed by SIGKILL.
- [ ] Extend regression assertions: old HEAD/ref/index/blob bytes remain exact; local-only branches and reflog-reachable objects remain accessible; recovered destination is the exact required commit; a staged edit made in that candidate survives a second restart; wrong config or corrupt required object produces no network access and no deletion.
- [ ] Write the journal only after exact candidate verification/index initialization; reconcile a matching journal at the start of `prepare_source`, before receipt-gated reuse and before any fetch. Implement the matrix above and return the original transaction ID in `PreparedSource`. Do not reset an existing candidate index merely to revalidate the commit.
- [ ] Keep normal synchronous install-error rollback. If rollback fails, preserve journal and backup and return both errors. Rollback success restores the original repository and removes only the transaction's reproducible candidate/journal after state is unambiguous.
- [ ] Run all GitStore tests and all Git reliability cases through the supervisor. Update old “no temporary directories remain” assertions only to strengthen them: no unresolved active transaction/candidate remains after acknowledgement, while the stable old-state archive is required and byte-checked. Do not delete old staged/local data just to satisfy the old cleanup assertion.
- [ ] Commit `fix: resume interrupted Rust source installs offline`.

### G3: Acknowledge and archive without losing old user state

**Files:** `src/daemon/service.rs`, `src/gitstore/source_install.rs`, status assertions and canonical GitStore implementations. Coordinate daemon file ownership with the FUSE plan.

**Interfaces:** Private synchronous service helper `acknowledge_prepared_source(&self, ctx: &OpContext, cfg: &RepoConfig, source: &PreparedSource) -> Result<(), Error>` verifies exact published snapshot generation/HEAD/ref and config-fenced registry receipt/ready state before calling canonical finalization. Use the current service and canonical registry methods; no second registry abstraction.

- [ ] Add tests `snapshot_failure_retains_source_archive`, `receipt_cas_failure_retains_source_archive`, `ready_state_failure_does_not_finalize_source`, `offline_sync_preparing_resumes_matching_install`, and `source_archive_finalization_is_idempotent`. Inject failures independently at snapshot, receipt, ready persistence and active→archive manifest conversion.
- [ ] Change private `prepare_fixed_source(&self, ctx: &OpContext, cfg: &RepoConfig)` from `Result<(), Error>` to `Result<PreparedSource, Error>` so it returns transaction identity instead of recording a receipt early. In sync and async paths, enforce install/recover → exact snapshot → receipt CAS → ready persistence → revalidate → archive/finalize → readiness publication/mount. Automatically resume interrupted sync preparation only when a valid matching journal proves ownership; preserve unrelated one-shot preparation behavior.
- [ ] Expose completed recovery manifests through `source_recoveries` and existing status output, identifying previous HEAD and archive location without credentials. Keep all old GitDir bytes unchanged. On config change or archive conflict return an actionable error and leave the archive intact; no automatic restore/garbage collection.
- [ ] Add supervised SIGKILL coverage at each acknowledgement boundary and during archive conversion. After two fresh restarts require exact active pinned source, preserved candidate index, accessible old staged/local/reflog objects, stable discoverable manifest, and successful subsequent preparation/status. Require no unrelated fetch.
- [ ] Run focused daemon tests, all Git gates and ordinary workspace tests serially. Commit `fix: acknowledge and preserve recoverable source archives`.

### G4: Reproduce and implement the Go counterpart separately

**Files:** `internal/gitstore/source_install.go`, `internal/gitstore/gitstore.go`, canonical `internal/model/types.go`, `internal/daemon/daemon.go`; Linux test files beside their packages. Shared fixture codec tests consume G1 fixtures.

- [ ] Before Go production changes, add `TestReliabilityInstallCrashAfterBackupRecoversSourceOffline` and `TestReliabilityInstallCrashAfterCandidateRecoversSourceOffline`. Use test-local injectable filesystem-operation callbacks/child fixture plumbing, actual filesystem renames and acknowledged SIGKILL, never a production CLI fault flag. Assert the same byte/receipt/offline conditions as Rust.
- [ ] Register/run them through the shared multi-backend supervisor from FUSE task F0. Keep a separate internal child-helper test name outside the mandatory parent inventory. Update “inferred inherited” only after actual pre-fix results exist.
- [ ] Implement the same codec, matrix, canonical PreparedSource transaction identity, finalization/archive reporting, and snapshot→receipt→ready order in Go. Preserve binary Git handling, credentials and config fences. Update every canonical interface fake rather than adding a subset interface.
- [ ] Run codec/invalid-journal tests, both crash gates, repeated archive recovery, and narrow package tests. Then run `go build ./cmd/artifact-fs`, `go vet ./...`, `go test ./...`, and concurrency-sensitive race tests in that order. Keep Go source recovery repairs in their own commits and record the new reference revision.

### G5: Require cross-runtime recovery and explicit downgrade limits

**Files:** `tests/source-install-fixture/main.go`, `tests/source_install_compatibility.rs`, `tests/docker/reliability/cases.json`, runner integration and migration notes.

- [ ] Add updated-Go pending install → Rust offline recovery/archive and Rust pending install → updated-Go offline recovery/archive. Exercise both rename checkpoints and every journal phase. Assert exact required ref/commit, preserved candidate index, exact previous index/ref/blob archive and idempotent two-reopen behavior.
- [ ] Add Go-created archive → Rust status and Rust-created archive → Go status without mutation. Keep the existing SQLite and full-daemon handoff tests; status/schema additions must remain compatible with ordinary Go/Rust operation.
- [ ] Test the frozen old Go binary only after acquisition acknowledgement: it can reuse the active receipt and must leave the new archive untouched. Document that pending new journals cannot safely be handed to old Go for offline recovery; do not treat that unsupported transition as a passing compatibility claim.
- [ ] Add new required parent gates to the supervisor manifest, retaining full discovery and per-case deadlines. Run local `checks`, `selected`, `reliability` and the new cross-runtime integration; require every Git gate green and all archive preservation assertions intact.
- [ ] Retain source hashes and new Go reference identity, update G1/G2 attribution/results and archive behavior, and commit `test: require cross-runtime source recovery and preservation`.

## Exit Criteria

Both existing crash windows and added journal/acknowledgement windows recover without remote access. Current source/index and all displaced unique state survive; completed archives are visible and retained. Foreign/conflicting metadata cannot trigger fetch, rename or deletion. Updated Go/Rust recover each other's transactions, while old-runtime limits remain explicit. Physical power-loss evidence and archive garbage collection are separate work.
