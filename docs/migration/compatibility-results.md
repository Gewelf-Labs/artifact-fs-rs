# M0 compatibility probe results

**Run date:** 2026-10-03. **Workspace:** `agent/rust-migration` on Windows with Docker Desktop Linux. The Docker image was built from `tests/docker/Dockerfile.linux-fuse`. M0 probes remain distinct from production acceptance; Rust production modules through M6 Task 1 have focused tests. Linux Docker FUSE acceptance has mounted the production adapter successfully.

## Toolchain and image

- Rust image: `rust:1.98.1-trixie`; Go copied from `golang:1.26.5-trixie`; Debian Trixie Git is `2.47.3`; libfuse3 and development headers installed.
- Root `cargo check --locked`: PASS.
- `cargo test --locked --manifest-path tests/probes/Cargo.toml -- --nocapture` on Windows: PASS, two portable probes (`sqlite_text_round_trip`, `readiness_stop_wakes_blocked_waiter`). Unix-only tests are cfg-excluded on Windows.
- `cargo test --locked --manifest-path tests/probes/Cargo.toml -- --nocapture` in Linux Docker with `/dev/fuse` and `SYS_ADMIN`: PASS, four probes (the two above plus `unix_descendant_deadline` and `fuse_mount_options_byte_names_targets_offsets_and_join`). The FUSE case mounted `fuser 0.18.0`, read 514 directory entries including a non-UTF-8 filename across readdir continuation, read a raw-byte symlink target and unmounted/joined. No mount remained after the run.
- This narrows the crate choice to a technically viable Linux candidate. It does not validate macFUSE, the production callback API, request cancellation in `fuser`, or starvation behavior of ArtifactFS handlers. The readiness test verifies only that a stop notification wakes a condition-variable waiter, not kernel-dispatch progress. The process test verifies that killing a Unix process group at a deadline releases inherited stdout/stderr pipes, not an integrated Git deadline controller.

## Go reference baseline

The first Docker `reference` run completed:

- `go build ./cmd/artifact-fs`: PASS.
- `go vet ./...`: PASS.
- `go test ./...`: PASS for every package.
- `TestFUSEMountSmoke`: PASS; mounted and cleaned up.
- The full functional group ran but had two repeatable failures on this Docker Desktop Linux engine: `TestE2EFilesystemDirectoryMoveWorkflows/recursive_copy_move_and_replace_empty_destination` returned `ESTALE` where the test expects `ENOENT`, and `TestE2EFilesystemDirectoryRenameConcurrentAccess` observed an `EIO` opening a file during rename. Both failures were repeated with a focused Docker command.
- `TestE2EBenchmarkRepos` appeared as an intentional skip when the original `^TestE2E` filter included it. The runner now uses an explicit functional-test regex that excludes the opt-in benchmark, so this expected skip no longer invalidates functional acceptance.
- The initial Bookworm image used Git `2.39.5`, which failed existing Git SHA-256 push tests. The final image uses Trixie Git `2.47.3`; Go package tests pass with that version. This was an image baseline compatibility issue, not a production code change.

Reproduction for the two remaining mounted cases after building the image:

```sh
docker run --rm --cap-add SYS_ADMIN --device /dev/fuse --entrypoint /bin/bash \
  artifact-fs-rust-test -c 'tmp=$(mktemp -d); export HOME="$tmp/home" GIT_CONFIG_GLOBAL="$tmp/home/.gitconfig" GIT_CONFIG_NOSYSTEM=1 GIT_TERMINAL_PROMPT=0 AFS_RUN_E2E_TESTS=1; mkdir -p "$HOME"; go test -count=1 -run "^TestE2EFilesystemDirectory(MoveWorkflows|RenameConcurrentAccess)$" -timeout 2m -v .; code=$?; mount | grep -F "$tmp" && exit 1 || true; rm -rf "$tmp"; exit $code'
```

The repeated failure may be Docker Desktop/kernel behavior or an existing implementation defect; it is not diagnosed as either yet. M0 must keep this baseline red. Compare on the repository's native Linux CI runner before attributing it to Docker. Do not weaken or skip these assertions.

## Not run or unresolved

- macOS/macFUSE mount probe: not run; this workspace host is Windows. Keep it as a required later platform gate before claiming macOS support.
- Clean Go functional acceptance in Docker Desktop: blocked by the two repeated reference failures above. The Linux runner does not report these as passing.
- The two Go Docker Desktop mounted FUSE E2E failures above remain open and should be compared on native Linux. Keep the assertions enabled; Docker testing of the Rust implementation is not evidence that the Go baseline failures are resolved.
- M3 fixed-source reacquisition/install/rollback and full source-test inventory remain incomplete. M6 now has an executable and supports one-shot ordinary sync clone/snapshot, async registration-only, and registry controls; async workers, placeholder mounts/gates, daemon lifecycle, and remaining CLI commands are not implemented. M7 final acceptance remains open.
- Cross-language Go-created SQLite state: SQLite byte storage and the Rust production schema are tested, but opening real Go-created database fixtures remains to be validated.

## M1 contracts validation

- `cargo test --locked --lib model::`, `cargo test --locked --lib auth::`, and `cargo test --locked --lib logging::` on Windows: PASS (10 model/error/context tests, 5 auth/redaction tests, and 3 logger tests before review fixes; the final workspace run below includes added regressions).
- `cargo test --locked --workspace` on Windows: PASS, 19 production-module tests and two portable probes.
- `cargo fmt --all -- --check` and `cargo clippy --locked --workspace --all-targets -- -D warnings`: PASS.
- `docker run --rm --init --cap-add SYS_ADMIN --device /dev/fuse artifact-fs-rust-test rust`: PASS in Docker Desktop Linux, 19 production-module tests and four compatibility probes, including an actual Linux FUSE mount. The runner's `rust` mode now tests the full Cargo workspace and preflights `/dev/fuse`.
- Review fixes cover bounded cancellation-child registration and recursive redaction of JSON field values, nested keys, and top-level field names. Tests assert dropped children unregister and credential-bearing values/keys do not reach the log sink.
- These tests validate shared contracts and probe fixtures only. They do not implement or validate the production Git, persistence, FUSE, daemon, or CLI modules.

## M2 persistence and M3 GitStore review validation

- Windows workspace validation after the M6 CLI and synchronous preparation additions: 145 production library tests and 2 portable compatibility probes pass.
- Current combined Docker Linux/FUSE workspace validation: 163 production library tests and 4 compatibility probes pass. This includes non-UTF-8 registry and overlay backing-path round trips after reopen, directory-backing cleanup, Git pipe deadline enforcement after the direct child exits, M4 verifier lifecycle cases, watcher branch/ref behavior, CLI roots/async registration, synchronous clone/snapshot publication and staged-index preservation, daemon config/lock/control tests, and the production FUSE adapter mount/read/write/symlink/readdir/unmount test.
- Windows strict workspace Clippy, formatting, and locked tests pass. Linux Docker strict Clippy passes for library, binary, and test targets; workspace-wide all-target Clippy cannot resolve benchmark sources because the existing Docker build context excludes `/benches`.
- The new M2 Unix byte-path regressions and the M3 held-pipe/cache-path regressions are exercised in Docker Linux. This does not prove the Windows descendant-process case; Windows currently terminates the direct Git child only.
- M3 remains **in progress**: fresh source receipt acquisition and atomic install/rollback are not implemented; per-Go-test traceability and benchmark parity remain incomplete. Keep this exit gate open.
- M4 hydrator acceptance: 25 focused tests pass on Windows; strict all-target Clippy, formatting, and locked benchmark compilation pass. All six opt-in hydration workloads ran once, including 4,096 unique nodes, duplicate/prefetch workloads with expected fetch/verify counts, and local Git hydration of 2,048 blobs. The bounded verifier uses two joined workers and FIFO task ordering.
- M5 Rust FUSE implementation: the production adapter has passed a Linux Docker mount test covering create, existing-file read/write, ASCII and raw-byte symlinks, readdir, and unmount. The full Rust Linux Docker workspace run also passes the production mount test and leaves no mount behind.
- M6 Task 1 watcher and size batcher: implemented and covered by watcher ref/branch regressions and shutdown/flush tests. M6 daemon foundations provide service construction, persistent listing, config defaults/validation, distinct state/mount roots, Unix advisory locks, Linux/macOS mount checks, async registration-only, status/list, refresh persistence, version-fenced removal, and ordinary synchronous clone/snapshot preparation without mount or worker startup. The binary and CLI are present; unsupported runtime commands return explicit errors. Async workers/runtime, fixed-source acquisition/install, full status reconstruction, and executable E2E harness wiring remain open.
- Windows cache replacement identity uses the available standard-library metadata fields and is weaker than Unix/macOS device+inode identity. Same-length replacement with indistinguishable timestamps is not guaranteed detectable on Windows; Linux/macOS are the supported FUSE verification targets.

## M0 decision

Proceed with `fuser 0.18.0` as the Linux implementation candidate, keeping native macOS/macFUSE acceptance as a later platform gate. `rusqlite 0.40.2` plus `r2d2_sqlite 0.35.0` passed Linux/Windows production persistence tests. Keep Go's two mounted failures enabled and compare them on native Linux; do not weaken assertions. The Docker runner and production FUSE mount acceptance are available for repeated Linux validation. Do not claim dual-platform support until macOS FUSE is checked, and keep both Go Docker failures and the macOS/macFUSE run on the final acceptance checklist.
