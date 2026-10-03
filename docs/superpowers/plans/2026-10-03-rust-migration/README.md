# Rust migration: per-file plans

**Status:** Phases 1–3 planning deliverables. Start with the [milestone roadmap](roadmap.md) and [file ownership register](ownership.md), supported by the [cross-file boundary review](phase-2-boundaries.md) and [amendments for all 45 files](phase-2-files.md). Eight milestone plans reference every individual file plan. These documents do not authorize implementation or claim runtime validation.

Inventory: **45 internal Go files**, comprising **24 production files** and **21 test/benchmark files**. Every file has an individual linked plan, including platform helpers and test sources. File identity and function declarations are recorded in [inventory.json](inventory.json).

Read the [scope and constraints](brief.md), [Linux FUSE Docker validation requirement](linux-fuse-docker.md), and [coverage audit](coverage.md). Linux mounted tests are planned for Docker; macOS remains native with macFUSE. No runtime tests were run during this planning pass.

Phase 1 plans were authored by GPT-6 Luna at high reasoning effort. The agent interface exposes no independent speed selector. The user subsequently requested phase 2; its boundary review was performed directly in the parent chat without launching a priority-tier Sol agent. This is not the previously deferred regular-speed GPT-6.1 Sol agent review.

## Complete file-by-file index

| Go source | Kind | Lines | Individual Rust plan |
|---|---|---:|---|
| [internal/auth/redact_test.go](../../../../internal/auth/redact_test.go) | Test | 613 | [Plan](files/internal-auth-redact_test.go.md) |
| [internal/auth/redact.go](../../../../internal/auth/redact.go) | Production | 547 | [Plan](files/internal-auth-redact.go.md) |
| [internal/cli/cli_test.go](../../../../internal/cli/cli_test.go) | Test | 198 | [Plan](files/internal-cli-cli_test.go.md) |
| [internal/cli/cli.go](../../../../internal/cli/cli.go) | Production | 341 | [Plan](files/internal-cli-cli.go.md) |
| [internal/daemon/async_test.go](../../../../internal/daemon/async_test.go) | Test | 1586 | [Plan](files/internal-daemon-async_test.go.md) |
| [internal/daemon/daemon.go](../../../../internal/daemon/daemon.go) | Production | 2360 | [Plan](files/internal-daemon-daemon.go.md) |
| [internal/daemon/mount_check_darwin.go](../../../../internal/daemon/mount_check_darwin.go) | Production | 23 | [Plan](files/internal-daemon-mount_check_darwin.go.md) |
| [internal/daemon/mount_check_linux.go](../../../../internal/daemon/mount_check_linux.go) | Production | 44 | [Plan](files/internal-daemon-mount_check_linux.go.md) |
| [internal/daemon/status_test.go](../../../../internal/daemon/status_test.go) | Test | 293 | [Plan](files/internal-daemon-status_test.go.md) |
| [internal/fusefs/fuse_darwin.go](../../../../internal/fusefs/fuse_darwin.go) | Production | 9 | [Plan](files/internal-fusefs-fuse_darwin.go.md) |
| [internal/fusefs/fuse_linux.go](../../../../internal/fusefs/fuse_linux.go) | Production | 10 | [Plan](files/internal-fusefs-fuse_linux.go.md) |
| [internal/fusefs/fuse_unix_test.go](../../../../internal/fusefs/fuse_unix_test.go) | Test | 723 | [Plan](files/internal-fusefs-fuse_unix_test.go.md) |
| [internal/fusefs/fuse_unix.go](../../../../internal/fusefs/fuse_unix.go) | Production | 1224 | [Plan](files/internal-fusefs-fuse_unix.go.md) |
| [internal/fusefs/gated_fs_test.go](../../../../internal/fusefs/gated_fs_test.go) | Test | 68 | [Plan](files/internal-fusefs-gated_fs_test.go.md) |
| [internal/fusefs/gated_fs.go](../../../../internal/fusefs/gated_fs.go) | Production | 232 | [Plan](files/internal-fusefs-gated_fs.go.md) |
| [internal/fusefs/merged_test.go](../../../../internal/fusefs/merged_test.go) | Test | 691 | [Plan](files/internal-fusefs-merged_test.go.md) |
| [internal/fusefs/merged.go](../../../../internal/fusefs/merged.go) | Production | 244 | [Plan](files/internal-fusefs-merged.go.md) |
| [internal/fusefs/ops_test.go](../../../../internal/fusefs/ops_test.go) | Test | 581 | [Plan](files/internal-fusefs-ops_test.go.md) |
| [internal/fusefs/ops.go](../../../../internal/fusefs/ops.go) | Production | 452 | [Plan](files/internal-fusefs-ops.go.md) |
| [internal/fusefs/readsymlink_unix_test.go](../../../../internal/fusefs/readsymlink_unix_test.go) | Test | 198 | [Plan](files/internal-fusefs-readsymlink_unix_test.go.md) |
| [internal/fusefs/ready_gate_test.go](../../../../internal/fusefs/ready_gate_test.go) | Test | 54 | [Plan](files/internal-fusefs-ready_gate_test.go.md) |
| [internal/fusefs/ready_gate.go](../../../../internal/fusefs/ready_gate.go) | Production | 115 | [Plan](files/internal-fusefs-ready_gate.go.md) |
| [internal/gitstore/gitstore_benchmark_test.go](../../../../internal/gitstore/gitstore_benchmark_test.go) | Benchmark | 73 | [Plan](files/internal-gitstore-gitstore_benchmark_test.go.md) |
| [internal/gitstore/gitstore_test.go](../../../../internal/gitstore/gitstore_test.go) | Test | 2893 | [Plan](files/internal-gitstore-gitstore_test.go.md) |
| [internal/gitstore/gitstore.go](../../../../internal/gitstore/gitstore.go) | Production | 2415 | [Plan](files/internal-gitstore-gitstore.go.md) |
| [internal/gitstore/process_unix_test.go](../../../../internal/gitstore/process_unix_test.go) | Test | 128 | [Plan](files/internal-gitstore-process_unix_test.go.md) |
| [internal/gitstore/process_unix.go](../../../../internal/gitstore/process_unix.go) | Production | 25 | [Plan](files/internal-gitstore-process_unix.go.md) |
| [internal/gitstore/process_windows.go](../../../../internal/gitstore/process_windows.go) | Production | 17 | [Plan](files/internal-gitstore-process_windows.go.md) |
| [internal/hydrator/hydrator_benchmark_test.go](../../../../internal/hydrator/hydrator_benchmark_test.go) | Benchmark | 337 | [Plan](files/internal-hydrator-hydrator_benchmark_test.go.md) |
| [internal/hydrator/hydrator_test.go](../../../../internal/hydrator/hydrator_test.go) | Test | 774 | [Plan](files/internal-hydrator-hydrator_test.go.md) |
| [internal/hydrator/hydrator.go](../../../../internal/hydrator/hydrator.go) | Production | 689 | [Plan](files/internal-hydrator-hydrator.go.md) |
| [internal/hydrator/inflight.go](../../../../internal/hydrator/inflight.go) | Production | 50 | [Plan](files/internal-hydrator-inflight.go.md) |
| [internal/logging/logging_test.go](../../../../internal/logging/logging_test.go) | Test | 47 | [Plan](files/internal-logging-logging_test.go.md) |
| [internal/logging/logging.go](../../../../internal/logging/logging.go) | Production | 31 | [Plan](files/internal-logging-logging.go.md) |
| [internal/meta/sqlite_test.go](../../../../internal/meta/sqlite_test.go) | Test | 46 | [Plan](files/internal-meta-sqlite_test.go.md) |
| [internal/meta/sqlite.go](../../../../internal/meta/sqlite.go) | Production | 45 | [Plan](files/internal-meta-sqlite.go.md) |
| [internal/model/types.go](../../../../internal/model/types.go) | Production | 244 | [Plan](files/internal-model-types.go.md) |
| [internal/overlay/store_test.go](../../../../internal/overlay/store_test.go) | Test | 1491 | [Plan](files/internal-overlay-store_test.go.md) |
| [internal/overlay/store.go](../../../../internal/overlay/store.go) | Production | 1110 | [Plan](files/internal-overlay-store.go.md) |
| [internal/registry/registry_test.go](../../../../internal/registry/registry_test.go) | Test | 165 | [Plan](files/internal-registry-registry_test.go.md) |
| [internal/registry/registry.go](../../../../internal/registry/registry.go) | Production | 339 | [Plan](files/internal-registry-registry.go.md) |
| [internal/snapshot/store_test.go](../../../../internal/snapshot/store_test.go) | Test | 240 | [Plan](files/internal-snapshot-store_test.go.md) |
| [internal/snapshot/store.go](../../../../internal/snapshot/store.go) | Production | 250 | [Plan](files/internal-snapshot-store.go.md) |
| [internal/watcher/watcher_test.go](../../../../internal/watcher/watcher_test.go) | Test | 266 | [Plan](files/internal-watcher-watcher_test.go.md) |
| [internal/watcher/watcher.go](../../../../internal/watcher/watcher.go) | Production | 106 | [Plan](files/internal-watcher-watcher.go.md) |

## How to use this first pass

Each plan records source behavior, symbol coverage, proposed Rust destinations and interfaces, ownership/error decisions, implementation steps, and validation. Test-file plans retain individual Go test names as traceability anchors. One Go file may map to multiple Rust modules, or a small helper may be folded into a neighboring Rust module; that choice never removes the requirement to account for the original file.

Interface names and ownership decisions in the original bodies are first-pass proposals. Phase 2 supersedes conflicting contract proposals; phase 3 fixes target paths, accountable owners and execution order. Source behavior and symbol/test coverage remain authoritative. Compatibility probes remain unexecuted and are assigned to milestone M0.

Root E2E files, the CLI entrypoint, CI, and container examples are referenced where they validate or consume internal behavior. They are outside the requested internal-file inventory and have not been given individual implementation plans in this pass. The Docker guide records the required E2E harness adaptation so retaining Go tests cannot be mistaken for testing Rust.
