# Local and CI migration tests

Run from the Rust migration checkout with PowerShell 7 and Docker Desktop's Linux engine. The image supplies the Go/Rust toolchains and FUSE dependencies; the host does not need them. Linux GitHub Actions uses the same PowerShell entry point and Linux runner.

```powershell
./tests/docker/run-local.ps1 -Suite checks
./tests/docker/run-local.ps1 -Suite selected -NoBuild
./tests/docker/run-local.ps1 -Suite reliability -NoBuild
```

The first command builds the image from the current checkout. `-NoBuild` deliberately reuses that image: rebuild after source changes. The default image is `artifact-fs-local-tests`. Every run creates a unique container and exports logs to a timestamped `test-results/` directory before removing the container. `-ArtifactsDirectory` selects another output directory. State, local Git remotes, the filesystem oracle and mounts remain on Linux-owned storage; no Windows source/data bind mount participates in filesystem assertions.

| Suite | Required work |
| --- | --- |
| `checks` | Go CLI build, vet, package tests, modernize and targeted race tests; Rust formatting, all-target Clippy, benchmark compilation, serial workspace tests and bidirectional persistence fixtures; crosswalk inventory/reference checks |
| `selected` | Same discovered mandatory smoke/E2E tests against both CLIs, including fixed and seeded filesystem sequences compared with an ordinary Linux directory; full-state Go → Rust → Go and Rust → Go → Rust daemon handoffs |
| `reliability` | Every case in `tests/docker/reliability/cases.json`: real blocked FUSE requests, cancellation/unmount/retry, interrupted Git installation, interrupted overlay transactions and snapshot publication, disk-full and permission failures |
| `stress` | Opt-in larger sequence replay plus repeated mounted mutation/restart/resource observations, both release executables |
| `benchmark` | Opt-in identical local mounted workloads and measurements, both release executables |

`reference`, `rust` and `acceptance` preserve the earlier runner modes. None alone substitutes for all three required migration suites.

## Failure handling and evidence

The Linux runner discovers mandatory Go tests and validates JSON events against that inventory, including nested skips and incomplete tests. The fault supervisor checks an explicit Rust inventory, executes each ignored parent test separately with an external deadline, and requires exactly one passing test. Internal subprocess helpers are excluded from the gate inventory. Failed gates do not prevent the remaining gates from running.

Reliability tests are ignored in ordinary `cargo test` because they deliberately kill child processes or block real mounts and require supervision plus a private, bounded tmpfs. The supervisor requires container root to exercise actual EBUSY unmount behavior; the permission gate drops only its own child to UID/GID 65534. They are **required** in the `reliability` suite and its CI job. Missing tests, missing prerequisites, ignored execution, timeouts, and assertion failures are errors. A routine workspace pass does not establish fault acceptance.

Each container also has a whole-suite deadline, with a host watchdog as a second bound. Emergency unmount/kill cleanup never turns a failed assertion into a pass. The runner checks for remaining owned mounts. Logs, JSON event streams, failing sequence traces, fault reports, environment information, and hashes of the sources actually inside the image are retained. The host `run.json` identifies the image, checkout revision, dirty status, and whether an image was reused.

```powershell
# Reproduce a generated sequence; both values are forwarded into the container.
$env:AFS_SEQUENCE_SEED = '20261004'
$env:AFS_SEQUENCE_STEPS = '256'
./tests/docker/run-local.ps1 -Suite selected -NoBuild

# Longer runs are explicit and remain bounded.
$env:AFS_STRESS_CYCLES = '20'
./tests/docker/run-local.ps1 -Suite stress -NoBuild -TimeoutSeconds 3000
./tests/docker/run-local.ps1 -Suite benchmark -NoBuild -TimeoutSeconds 3000
```

For Linux without PowerShell, build the same image and run the inner command. Keep the container until its evidence has been copied:

```sh
docker build -f tests/docker/Dockerfile.linux-fuse -t artifact-fs-local-tests .
docker create --name afs-reliability --init --cap-add SYS_ADMIN --device /dev/fuse \
  --tmpfs /faults:rw,size=16m,mode=1777 \
  -e AFS_FAULT_DIR=/faults -e AFS_TEST_ARTIFACT_DIR=/artifacts \
  -v artifact-fs-rust-target:/work/target --entrypoint timeout artifact-fs-local-tests \
  --signal=TERM --kill-after=10s 2100s sh tests/docker/run-linux.sh reliability
docker start --attach afs-reliability
# Preserve the command's exit status in automation; copying evidence is not a pass.
docker cp afs-reliability:/artifacts ./reliability-results
docker rm --force afs-reliability
```

## GitHub Actions

`build-test.yml` runs independent `checks`, `selected` and `reliability` matrix jobs on pushes and pull requests, with fail-fast disabled. Every job uses `run-local.ps1` and uploads evidence even after failure. No known failure is converted into `continue-on-error`. Manual workflow dispatch with `extended_tests` runs the opt-in stress and benchmark jobs. Configuring these jobs does not claim a hosted run has occurred.

The crosswalk checker verifies declarations, reviewed source hashes and Rust references. It reports partial/unresolved mappings separately from inventory consistency. `go run ./tests/crosswalk -strict` fails until all mappings are resolved; an ordinary consistency pass is not semantic parity.

## What the evidence establishes

Native-directory comparisons cover only the supported common filesystem operations in the replay, not Git-specific behavior or every POSIX feature. Descriptor identities are compared through behavior rather than requiring equal inode numbers across filesystems. Seeds and traces make generated failures reproducible; they are not an exhaustive proof.

The persistence integration uses real Go/Rust APIs in both directions. Historical cases project current Go-created records into verbatim historical schemas before exercising current migration APIs. They do not claim execution of historical binaries. Crash tests use SIGKILL with the kernel and storage still running. Successful overlay recovery does not establish orphan backing-file collection.

Benchmark first-read and warm-read measurements distinguish application cache phases; they do not flush the host page cache or establish network transfer costs. Resource samples are observations, not a blanket leak-free claim. Docker Desktop timing is comparative evidence for this machine.

Native Linux host comparison, macFUSE and actual power-loss durability remain separate acceptance work. See [acceptance.md](acceptance.md) for current failures and verified results.
