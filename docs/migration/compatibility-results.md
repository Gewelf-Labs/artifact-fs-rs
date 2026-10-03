# M0 compatibility probe results

**Run date:** 2026-10-03. **Workspace:** `agent/rust-migration` on Windows with Docker Desktop Linux. The Docker image was built from `tests/docker/Dockerfile.linux-fuse`. These results are bounded M0 probes, not evidence that the production Rust adapter exists.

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

- macOS/macFUSE mount probe: not run; this workspace host is Windows.
- Clean Go functional acceptance in Docker Desktop: blocked by the two repeated reference failures above. The Linux runner does not report these as passing.
- Rust production crate build: only an empty library shell exists. No Rust implementation has started past M0.
- Cross-language Go-created SQLite state: the probe confirmed SQLite TEXT byte storage/connection primitives, not actual ArtifactFS schema interchange.

## M1 contracts validation

- `cargo test --locked --lib model::`, `cargo test --locked --lib auth::`, and `cargo test --locked --lib logging::` on Windows: PASS (10 model/error/context tests, 5 auth/redaction tests, and 3 logger tests before review fixes; the final workspace run below includes added regressions).
- `cargo test --locked --workspace` on Windows: PASS, 19 production-module tests and two portable probes.
- `cargo fmt --all -- --check` and `cargo clippy --locked --workspace --all-targets -- -D warnings`: PASS.
- `docker run --rm --init --cap-add SYS_ADMIN --device /dev/fuse artifact-fs-rust-test rust`: PASS in Docker Desktop Linux, 19 production-module tests and four compatibility probes, including an actual Linux FUSE mount. The runner's `rust` mode now tests the full Cargo workspace and preflights `/dev/fuse`.
- Review fixes cover bounded cancellation-child registration and recursive redaction of JSON field values, nested keys, and top-level field names. Tests assert dropped children unregister and credential-bearing values/keys do not reach the log sink.
- These tests validate shared contracts and probe fixtures only. They do not implement or validate the production Git, persistence, FUSE, daemon, or CLI modules.

## M0 decision

Proceed with `fuser 0.18.0` as the Linux implementation candidate, keeping a native macOS probe as an explicit prerequisite before claiming dual-platform support. Pin this candidate in the probe manifest only. `rusqlite 0.40.2` plus `r2d2_sqlite 0.35.0` passed the narrow Linux/Windows storage probe; production schema/legacy fixture interoperability remains M2 validation. Keep the current M0 exit gate open until the two Go mounted cases pass on native Linux (or their environment dependence is established without changing assertions) and macOS FUSE behavior is checked. The isolated root crate toolchain is pinned; subsystem dependencies are not yet approved or added.
