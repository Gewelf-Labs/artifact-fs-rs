# Rust migration acceptance

This document tracks evidence required before the Rust implementation can replace the Go implementation. Retained Go mounted E2E assertions check compatibility; shared filesystem sequences also compare both implementations against an ordinary Linux directory. Mounted and fault tests run explicitly inside the pinned Linux FUSE container, locally and in required CI jobs.

The expanded local/CI suites and invocation instructions are in [testing.md](testing.md). The [failure attribution map](failure-map.md) distinguishes confirmed shared behavior, Rust-specific implementation defects and untested Go counterparts. The new tests expose additional implementation failures; earlier passing counts below describe their historical test inventory, not current full acceptance.

## Expanded test infrastructure — 2026-10-04

The same `tests/docker/run-local.ps1` entry point runs locally and in GitHub Actions. Required independent jobs are `checks`, `selected`, and `reliability`; manual extended jobs run `stress` and `benchmark`. The selected inventory now contains **26 E2E tests plus one smoke per executable**, followed by one full-state interchange test with both Go → Rust → Go and Rust → Go → Rust directions. Native-directory sequence comparisons add descriptor lifecycle, symlinks, directory moves, restart, and seeded operations. Atomic checkpoints retain the pending operation when Go's timeout prevents cleanup.

Final source image: `sha256:25f73bfe67415e499990987175fa4a85b27b46f009822bf30d953582dc7fffcc` (`artifact-fs-local-tests`), built from this uncommitted migration worktree. All 116 recorded source files matched the image's SHA-256 manifest. [Retained suite evidence](evidence/2026-10-04-expanded-tests/) contains logs and compact reports. Full local evidence is under `test-results/2026-10-04-complete/` (intentionally gitignored); each suite retains the actual image/source hashes, logs, JSON reports and inventories.

- `checks` passed: Go CLI build, vet, package tests, modernize, targeted race tests; Rust formatting, strict Linux all-target Clippy, benchmark compilation; 207 ordinary library tests, 2 binary tests, expanded bidirectional SQLite integration and 4 compatibility probes. The library also lists 15 ignored tests: 13 externally supervised parent gates and two internal subprocess helpers. Those ignored entries are not counted as accepted behavior.
- `reliability` executed **all 13 declared gates**, with **6 passing and 7 failing**, no supervisor deadline expirations and no leftover FUSE mounts. Passing gates cover real install-plus-rollback rename failures preserving a manually recoverable backup, overlay SIGKILL around rename commit, snapshot SIGKILL before/after publication commit, backing-store ENOSPC, SQLite DiskFull, and non-root permission denial. Snapshot recovery verifies complete old/new generations, nodes, HEAD/ref, repeated reopens and a subsequent publication.
- `selected` executed all **27 required top-level tests per backend**, with no skips or leftover mounts. Rust passed 26 and failed the sequence test: unlinking a still-open source loses descriptor access (`ENOENT`), and newly created symlinks report permission bits `000` rather than the native oracle's `0777`. Go passed 24 and failed three top-level groups: sequences (overwritten descriptors return `ESTALE`, plus the same symlink mode difference), directory move workflows (`ESTALE`, and `EIO` during destination-directory creation), and concurrent directory rename (`EIO` during open/readdir). Directory/restart sequence subtests passed for both. A prior expanded run reached cross-parent directory rename and failed there with `EIO`, and also failed Go's general tracked rename with `EIO`; its final pass does not resolve that intermittent behavior. These results supersede the narrower historical selected pass below; no assertion was weakened to accommodate either implementation.
- Follow-up isolated unlink probes reproduce `fstat`/read `ENOENT` in **both Go and Rust**, directly and after source rename. The original Go descriptor sequence stopped at overwrite before reaching unlink, so it could not establish this attribution. See [the failure map and paired evidence](failure-map.md).
- The subsequent **Go → Rust → Go and Rust → Go → Rust mounted handoffs both passed**. Each receiver preserved staged binary blob bytes, the full semantic index and staged tree, separate unstaged bytes, binary overlay files, tombstones, symlink target/content, untouched snapshot files, HEAD/ref and local-only branch commits. Both implementations mutated state before handing it back. This exercises the real daemons using the same on-disk state root, in addition to the lower-level SQLite fixtures.
- `benchmark` passed identical byte-checked workloads against both release executables, with matching corpus digest `6607b28a5c144f29bf4ccbb7c7a92ccd59258d716cdc99ecff2283fd1a2c5daa`. Reports retain all latency samples, p50/p95/p99, throughput and daemon resources. This is one paired local workload run, not complete seven-benchmark parity or a performance guarantee. A prior driver-validation run observed a Go **warm-read** `EIO` after 64 initial and 513 successful repeated reads; the final pass does not resolve that intermittent behavior. The earlier cold-read label was incorrect; see the [failure map](failure-map.md) for retained evidence.
- `stress` completed **20 mutation/restart/resource cycles per backend**, preserving bytes across every restart. The overall suite correctly failed because its accompanying seeded sequences hit the descriptor/symlink discrepancies. Although configured for 1,000 generated operations, those sequences stop at their first mismatch; this is not evidence that all 1,000 executed successfully.
- Five failing FUSE gates establish readiness/hydration starvation, missing cancellation during unmount, and loss of the retryable session after an actual EBUSY failure. Each blocked-request case confirms 32 clients waiting in kernel FUSE code and at least one callback inside its controlled barrier; it does not claim every callback is executing concurrently or cover every future worker-pool size.
- Two failing Git crash gates kill the installer immediately after moving the old GitDir and immediately after installing its replacement. Original staged state remains recoverable, but two fresh offline restart attempts fail because recovery still fetches instead of completing/restoring the interrupted installation. No new production recovery protocol was added.
- The [crosswalk](test-crosswalk.md) inventories all 286 Go tests and seven benchmarks. Assertion/workload review currently marks 14 mapped, 30 partial and 249 unresolved. Inventory consistency passes; the strict semantic mapping gate correctly fails on 279 incomplete rows.
- Historical SQLite checks now cover current records projected into two verbatim historical overlay schemas (`92d0bd2`, before ctime/source_mode, and `083e55e`, before source_mode), with both Go-first and Rust-first migration. These are schema migration fixtures, not executions of old released binaries. Post-commit overlay crash tests permit an unreferenced displaced backing file and do not establish orphan garbage collection.

All reliability failures remain required red CI results. Test-only checkpoints and counters are excluded from production builds. Native Linux host comparison, macFUSE, hosted workflow execution and power-loss durability remain unverified.

One paired release measurement (64 × 32 KiB corpus; 640 repeated reads; 32 write/rename/read transactions):

| Phase | Go elapsed / p95 operation | Rust elapsed / p95 operation |
| --- | --- | --- |
| First measured reads | 1260.44 ms / 24.226 ms | 1417.28 ms / 27.928 ms |
| Repeated reads | 495.03 ms / 0.906 ms | 290.70 ms / 0.544 ms |
| Write/rename/read | 337.87 ms / 11.593 ms | 299.83 ms / 12.831 ms |

The first-read phase may be affected by startup/prefetch warming; host caches were not dropped. Phase totals include byte validation and hashing; read latency samples measure read calls and mutation samples measure transactions. See the [Go](evidence/2026-10-04-expanded-tests/benchmark-go.json) and [Rust](evidence/2026-10-04-expanded-tests/benchmark-rust.json) reports for exact boundaries and resource observations.

## Run the selected executable suite

Build the image and run both executables through the same selected-binary harness:

```sh
docker build -f tests/docker/Dockerfile.linux-fuse -t artifact-fs-rust-test .
docker run --rm --init --cap-add SYS_ADMIN --device /dev/fuse \
  -v artifact-fs-rust-target:/work/target artifact-fs-rust-test selected
```

The `selected` runner builds Go and Rust CLIs, then executes the retained mount smoke and functional E2E group once with each executable. It discovers every `TestE2E` declaration, excluding only the opt-in `TestE2EBenchmarkRepos`, and checks Go JSON events against that inventory. Missing tests, nested skips, unexpected tests and incomplete or failing terminal results fail acceptance. The current inventory is 26 functional tests plus one mount smoke per executable, including cleanup after an injected fatal assertion and shared filesystem sequences. It keeps the same Go assertions, records the selected executable, and checks for leftover mounts. After both backend runs, `TestCrossImplementationRestart` checks both full-state handoff directions. A failure from either implementation makes the command fail, but does not prevent the other implementation or the interchange test from running. The `reference`, `rust`, and `acceptance` runner modes remain available.

For a focused test, set `AFS_TEST_BINARY` to an absolute executable path. For example, after building the Rust CLI in the image:

```sh
AFS_RUN_E2E_TESTS=1 AFS_TEST_BINARY=/work/target/debug/artifact-fs \
  go test -count=1 -run '^TestE2EAsyncPreparedGitDir' -timeout 5m -v .
```

When `AFS_TEST_BINARY` is unset, mounted E2E tests preserve their in-process Go service behavior. When set, the fixtures register, start, query, stop, and restart the selected CLI/daemon while keeping the shared Go assertions.

## Persistence and static checks

`tests/sqlite_compatibility.rs` exchanges real registry, snapshot and overlay databases plus backing files through the canonical Go and Rust store APIs. It creates state in each implementation, reads and mutates it in the other, then reopens it in the original implementation. It covers representative current-schema state, including deletion rows, binary contents, raw-byte paths, source receipts and nanosecond timestamps, plus the two historical overlay schema fixtures identified above. It does not certify every historical schema migration.

This integration test requires Go on `PATH` and runs on Unix, including the pinned Linux image. Missing Go fails the test. It is cfg-excluded on Windows because the Go SQLite opener does not support the absolute Windows fixture paths; this exclusion is not compatibility evidence.

```sh
docker run --rm --entrypoint cargo artifact-fs-rust-test \
  test --locked --test sqlite_compatibility -- --nocapture
docker run --rm --entrypoint sh artifact-fs-rust-test -c \
  'cargo fmt --all -- --check && cargo clippy --locked --workspace --all-targets -- -D warnings && cargo check --locked --workspace --benches'
```

The Docker context includes `/benches`. The `rust-migration` CI matrix builds the pinned image and runs independent `checks`, `selected` and `reliability` jobs. Benchmark compilation does not execute the opt-in workloads. A hosted CI result and native macOS/macFUSE acceptance must still be recorded separately.

## Baseline evidence before review fixes

- Rust production adapter mounted, performed read/write/symlink/readdir operations, and unmounted in Docker Linux tests.
- `TestFUSEMountSmoke` passed with both selected Go and Rust CLIs in the most recent full selected run.
- `TestE2EAsyncPreparedGitDirBlocksUntilReady` and `TestE2EAsyncPreparedGitDirFailureThenRetry` passed with the selected Rust CLI on 2026-10-04. This verified placeholder gating, async prepare release/failure/retry, CLI status, and clean Git status for the prepared repository.
- The selected async run found and fixed inconsistent FUSE symlink size reporting between `LOOKUP` and subsequent `GETATTR`.
- The Rust CLI passed the retained Git operations, general `TestE2E`, all directory move/rename workflows, and the concurrent directory-rename test in the most recent full selected run.
- Fixed-source acquisition stages an exact-ref candidate GitDir, verifies the required commit, initializes the index, installs with rollback, restores the pinned HEAD on daemon restart, and persists a verified receipt. The selected `TestE2EVerifiedSource` covers successful acquisition, remote advancement, HEAD change, restart, overlay and staged-index preservation. It does not inject an installation failure; rollback requires separate fault-path evidence.
- The pre-fix audit on 2026-10-04 reproduced a serial Docker workspace pass: 199 library tests, 2 binary tests, and 4 compatibility probes. These are historical counts, not a test-coverage percentage or the expected count after review fixes. The runner runs workspace tests serially to avoid simultaneous Linux FUSE mounts.
- The pre-fix audit `selected` run passed all 25 included Rust smoke/functional tests, but omitted the then-new `TestE2ESelectedBinaryCleanup`. The Go executable reproduced two Docker Desktop failures: `TestE2EFilesystemDirectoryMoveWorkflows/recursive_copy_move_and_replace_empty_destination` (`ESTALE` vs expected `ENOENT`) and `TestE2EFilesystemDirectoryRenameConcurrentAccess` (`EIO` during open). Keep these tests enabled and compare against native Linux; their failures do not count as Rust passes.
- Native macOS/macFUSE has not been run. Keep it as a platform gate.
- Review fixes have focused Linux evidence for prepared/fixed-source option rejection (including persisted configurations), rollback after the backup rename, and bidirectional current-schema SQLite fixtures. The persistence fixture found and fixed NULL overlay backing paths that Go could not reopen; Rust now writes empty TEXT and repairs old NULL rows on reopen. Full integrated results are recorded separately below.

## Review-fix verification — 2026-10-04

Validated `agent/rust-migration` at base commit `717932143a6b6467da4a60200dd6c9fa6895bf06` plus the uncommitted review fixes. The final Docker image is `sha256:7554bf2d2c49545b3e89e8f10323849a313a58dbd8c2f9f57112080162a79715` (`artifact-fs-rust-fixes`). Fifteen implementation, harness, fixture and benchmark source files were SHA-256 checked against the image after the final build.

| Check | Result | Retained evidence |
|---|---|---|
| `go build ./cmd/artifact-fs`, `go vet ./...`, `go test ./...`, in order | PASS, including the JSON event checker and test-only SQLite bridge packages | [Go log](evidence/2026-10-04-review-fixes/go.log) |
| `cargo fmt --all -- --check` | PASS | [Rust log](evidence/2026-10-04-review-fixes/rust.log) |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | PASS on Linux, including both benchmark targets | [Rust log](evidence/2026-10-04-review-fixes/rust.log) |
| `cargo check --locked --workspace --benches` | PASS; workloads were not executed | [Rust log](evidence/2026-10-04-review-fixes/rust.log) |
| Serial Rust workspace | PASS: 206 library tests, 2 binary tests, 1 bidirectional SQLite integration test, 4 compatibility probes; zero ignored | [Rust log](evidence/2026-10-04-review-fixes/rust.log) |
| Selected Rust mounted acceptance | PASS: 25 functional tests plus 1 smoke, all reported subtests complete, no skips or leftover mounts | [Selected log](evidence/2026-10-04-review-fixes/selected.log) |
| Selected Go mounted reference | FAIL: empty-destination replacement still returns `ESTALE` instead of `ENOENT`; combined selected command exits 1 | [Selected log](evidence/2026-10-04-review-fixes/selected.log) |

Both selected executables passed `TestE2ESelectedBinaryCleanup`, including the subprocess fatal-assertion case. The Go concurrent-directory-rename test passed in this run; that single pass does not resolve its previously reproduced `EIO` or replace native Linux comparison. No Go production code was changed.

The retained Rust rename-overwrite regression covers base and overlay files, read-only and write-only handles, mixed read/write opens, subsequent permission changes, directory handles, and Linux `O_PATH` descriptors. It verifies old-handle contents/metadata and writes remain separate from the replacement path. The focused test also passed as UID/GID 65534; ordinary opens preserve Go's deferred copy-on-write behavior. Lookup/open reference release order and root placeholder gating remain tested.

The new CI job is configured, but no hosted execution is claimed. Neither native Linux reference comparison nor macOS/macFUSE was run in this Windows/Docker Desktop session.

## Open acceptance work

- Resolve the expanded descriptor/symlink sequence discrepancies and compare the Go rename failures on a native Linux runner without weakening their assertions.
- Run the mount smoke and relevant retained functional assertions on macOS/macFUSE.
- Complete the partial/unresolved semantic mappings in the now-inventoried 286-test/seven-benchmark crosswalk. Include callback-level rename source/type preflight before overlay promotion (`TestRenameReturnsNativeErrorsBeforeMutatingOverlay`); mounted descriptor lifetime tests do not replace this Go contract. Counts alone do not establish parity.
- Expand the new matched mounted benchmark measurements to the seven internal benchmark contracts, with controlled comparable workloads, cache states, fixture counts and timing boundaries. One paired workload and benchmark compilation do not establish full performance parity; benchmarks remain opt-in.
- Extend the passing bidirectional current-schema and two historical-schema SQLite fixtures to any other supported legacy histories. Keep both directions required in CI, including deletion rows, raw-byte paths, source receipts and backing files; do not infer untested histories from these fixtures.
- M3 rename-error rollback and a real rollback-rename collision preserve recoverable staged state, but automatic interrupted-install recovery fails both new SIGKILL checkpoints. Implement and verify recovery; power-loss durability remains separate.
- Fix M5/M6 unmount cancellation and the demonstrated EBUSY retry-handle loss. Hard bounds must hold without fault-test emergency cleanup.
- Fix the new real-kernel FUSE dispatch gates: blocked readiness/hydration currently starves metadata and RELEASE. Retain their actual kernel-wait synchronization and extend concurrency coverage as dispatcher behavior changes.
- Require the Rust CI job to pass formatting, Linux all-target Clippy (including benchmarks), workspace/persistence tests, and the same selected mounted assertions against both binaries. Adding the job is not evidence that a hosted run passed.

