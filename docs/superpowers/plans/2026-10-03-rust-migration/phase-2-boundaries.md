# Phase 2: joining the Rust migration plans

Status: cross-file planning review, 2026-10-03. All 45 first-pass plans have a disposition in the [file reconciliation](phase-2-files.md). This review was performed directly in the parent chat; it is **not** the deferred regular-speed GPT-6.1 Sol agent run. No implementation, dependency installation, runtime validation, or phase-3 roadmap is included.

## Conclusion and precedence

The plans can become one implementation without a new service framework. Use one Rust library and the existing single CLI entrypoint, synchronous canonical model traits, concrete lifecycle owners, external Git, and SQLite. Keep the filesystem resolver and mutation engine separate from the FUSE transport. Consolidate the duplicated context/error/path/logger proposals and fold the forwarding gate wrapper into the adapter. Preserve separate synchronization domains: readiness, snapshot activation, namespace handles, overlay mutations, and hydration are different contracts.

These decisions supersede contradictory proposed Rust signatures, module names, and boundary questions in phase 1. Source behavior and the original symbol/test inventories remain authoritative. The per-file additions link to this review rather than erase the first-pass analysis. Library choices below are candidates with explicit compatibility checks, not validated implementations.

The joined dependency direction is below. Arrows mean calls or owns; shared model records/traits are used throughout. Test support is outside this production graph.

```mermaid
flowchart TD
    CLI[CLI] --> D[Daemon service and repo runtime]
    D --> R[Registry]
    D --> G[Git store]
    D --> S[Snapshot store]
    D --> O[Overlay store]
    D --> H[Hydrator]
    D --> W[HEAD poller]
    D --> F[FUSE adapter and ready gate]
    F --> E[Mutation engine]
    F --> V[Merged resolver]
    E --> V
    E --> O
    E --> H
    V --> S
    V --> O
    H --> G
    R --> M[SQLite setup]
    S --> M
    O --> M
    G --> A[Auth redaction]
    D --> L[Logger]
    L --> A
```

The hydrator completion callback into the daemon-owned size batcher is the intentional reverse notification edge omitted from the call graph. It must run outside hydrator locks and avoid strong ownership cycles. The batcher writes through the concrete snapshot store; it does not call back into hydration.

## D1 — Synchronous contracts and concrete lifecycle ownership

The model draft's `async fn` methods conflict with the other plans' blocking SQLite/Git operations and `Arc<dyn ...>` fields. Native async trait methods are not dyn-compatible under the Rust reference rules. Use ordinary methods and `Send + Sync` canonical traits, with owned worker threads for background work. Do not introduce Tokio or async-trait solely to bridge these drafts. [Rust trait rules](https://doc.rust-lang.org/reference/items/traits.html#dyn-compatibility).

Use the five existing canonical traits in `model`: `Registry`, `GitStore`, `SnapshotStore`, `OverlayStore`, and `Hydrator`. Keep their source operation coverage; translate the model draft with the rules below. Add `verify_blob` to `GitStore`, because the hydrator actually consumes it through Go's local `BlobFetcher`. Remove that competing Rust subset interface. No generic repository/service/transport abstraction is needed.

| Owner | Concrete handles it owns | Canonical views passed to consumers |
|---|---|---|
| `daemon::Service` | Registry and Git stores; runtime map; preparation tasks | GitStore to hydrator |
| `daemon::RepoRuntime` | Snapshot and overlay stores, hydrator service, resolver, engine, gate, mounted session, size batcher, worker joins | SnapshotStore/OverlayStore to resolver and engine; Hydrator to engine |
| `fusefs::Resolver` | Shared store views, transition guard, visible generation/time | Concrete resolver shared with engine/adapter |
| `fusefs::Engine` | Resolver, overlay and hydrator views, repo config | Concrete engine shared with adapter |
| `fusefs::ArtifactFuse` | Resolver/engine, gate, inode and handle tables | FUSE implementation only; no duplicate FileSystem trait |

Concrete ownership does not mean copying a store: coerce clones of the same `Arc<Store>` to `Arc<dyn model::...>`. Constructors, start/stop/close, and daemon-only administrative methods stay on concrete types. In particular, registry config-version/acquisition updates and snapshot `read_state`, `current_generation`, `update_head_ref`, `update_sizes`, and `prune_generations` need not inflate every fake canonical store. Git remote configuration and ambient-remote validation also remain concrete administrative methods. Do not add smaller interfaces around any of these canonical views.

Keep the existing mount lifecycle seam in `fusefs` for unmount/join and daemon tests; it is distinct from filesystem operations. Preserve its actual lifecycle surface when selecting the FUSE library. Do not put a kernel transport trait in `model`.

### Shared signature rules

1. Every source context parameter becomes `&model::OpContext`; remove `async` from the draft signatures. Preserve context-free source methods unless a specific cancellation requirement warrants a documented change.
2. All trait receivers are `&self`. Shared mutable state uses the owning implementation's locks. Return owned records and `Result<Option<T>, model::Error>` for fallible lookups; absence and database failure are different outcomes. Existing convenience `get` methods may delegate and discard errors only where source semantics do so; resolver paths use checked lookups.
3. Repository paths are `&RepoPath` / owned `RepoPath`; path lists are `&[RepoPath]`. Symlink targets are `&[u8]` / `Vec<u8>`. OS backing/cache/state paths use `&Path` / `PathBuf`. Blob data remains bytes. OIDs remain strings with source validation, without assuming all repositories use a fixed hash length.
4. `ensure_copy_on_write_from` borrows `&File`, which must refer to the verified, pinned descriptor. Use positional reads or an independent descriptor where needed; don't seek a caller's shared cursor or reopen the cache pathname.
5. Reconcile callbacks are borrowed `&dyn Fn(&RepoPath) -> Result<Option<BaseNode>, Error>` (and the source unchecked counterpart). They are invoked synchronously and never stored. Avoid generic trait methods that break trait-object use.
6. Lifecycle methods do not leak into traits solely for tests. Keep test hooks private and lifecycle tests on concrete services.

Representative corrected contracts, not a standalone compile-ready module:

```rust
trait GitStore: Send + Sync {
    // All other existing canonical Git operations remain.
    fn verify_blob(&self, ctx: &OpContext, repo: &RepoConfig,
                   oid: &str, path: &Path) -> Result<bool, Error>;
}
trait SnapshotStore: Send + Sync {
    // PublishGeneration/GetNode/ListChildren also remain.
    fn lookup_node(&self, ctx: &OpContext, generation: i64,
                   path: &RepoPath) -> Result<Option<BaseNode>, Error>;
}
trait Hydrator: Send + Sync {
    // Enqueue/EnqueueBatch/EnsureHydrated/ReadBlob/QueueDepth also remain.
    fn open_hydrated(&self, ctx: &OpContext, repo: &RepoConfig,
                    node: &BaseNode) -> Result<(File, i64), Error>;
}
```

## D2 — One operation context and error vocabulary

`model::OpContext` owns shared cancellation state and an optional monotonic deadline. It supports background, child cancellation, child deadline, and a detached context with a new timeout for status persistence. Cancellation must wake blocked waits; checking an atomic once before a blocking read is insufficient. Implement cancellable channel/condition waits and process termination in their respective owners. Do not infer that dropping a receiver cancels shared work.

Use one `model::Error` category vocabulary: cancelled, deadline exceeded, stopped, blob too large, repo changed, not ready, filesystem errno/I/O, SQLite, and Git operation failure. Preserve wrapped causes and multi-cause outcomes such as preparation failure plus failure to persist status. Git failure records retain exit information and cancellation/deadline classification; don't replace them with a generic unsuccessful-exit string. Module-private diagnostics can exist, but adapters match shared categories, not English text. The readiness adapter deliberately maps **all** gate failures to EIO, including cancellation; other operations preserve the source errno distinctions.

Bound background worker count as the source does; do not introduce a new queue overflow/drop policy in the name of bounded execution. A foreground hydration caller can abandon its own waiter while the shared fetch continues for other callers. Repository/service cancellation is separate from request cancellation. Existing two-minute fetch, preparation timeout, detached five-second status write, and worker stop behavior remain individually traceable. Improving the source's background cache-verification cancellation is a separate proposal, not an assumed guarantee.

## D3 — Byte-preserving paths without schema changes

Put `RepoPath` and the only `clean_path` implementation in `model`. `RepoPath` wraps bytes and is constructed through that implementation; root remains `.`. Port supported Unix `model.CleanPath` behavior rather than using `Path::canonicalize`, normalizing symlink targets, or inventing stricter traversal rules. Name validation remains a separate source contract. OS paths use native `PathBuf`; display conversion is confined to diagnostics and must not feed back into lookups.

Persist repository paths/targets using the existing SQLite storage classes and SQL behavior. A plain rusqlite byte slice is not a substitute for source TEXT values. Use a small `meta::SqlTextBytes` adapter returning `ToSqlOutput::Borrowed(ValueRef::Text(bytes))` and read TEXT as bytes. This API route is supported by the documented types; cross-language schema/round-trip behavior still requires fixtures, including invalid UTF-8 and wildcard-like names. Do not silently migrate columns to BLOB or use lossy strings. [ValueRef](https://docs.rs/rusqlite/latest/rusqlite/types/enum.ValueRef.html), [ToSqlOutput](https://docs.rs/rusqlite/latest/rusqlite/types/enum.ToSqlOutput.html).

Ref/remote diagnostics and credential handling remain Git/auth responsibilities. This path decision does not authorize a rewrite of Git ref parsing or a broadened remote URL parser. Preserve byte-oriented tree record parsing and its existing validation.

## D4 — Shared SQLite setup, separate store transactions

`meta` owns opening, per-connection pragmas, byte-TEXT binding, and transaction-based migration execution. Each store owns its schema and queries. Select a small connection pool, with initialization on **every** connection; a single mutex-wrapped connection is not equivalent to the existing two-connection validation and concurrent store behavior. `r2d2_sqlite`'s initialization callback is a candidate, with dependency versions to be pinned and checked together during implementation. [Connection manager](https://docs.rs/r2d2_sqlite/latest/r2d2_sqlite/struct.SqliteConnectionManager.html).

Preserve WAL, foreign keys, busy timeout, timestamps and durations, legacy migrations, generation/parent/OID indices, and registry configuration fencing. `rusqlite` is synchronous; cancellation must cover pool acquisition and active queries, without interrupting another borrower's connection. Release transaction and pool guards before external callbacks or waits except where the source intentionally performs a transactional lookup. Never hold a connection while attempting to acquire another from the same bounded pool unnecessarily.

Snapshot publication is atomic within its DB. Overlay metadata transactions do not magically include backing files, and publication plus overlay reconciliation is not one transaction across databases. Keep source ordering, rollback/cleanup behavior and restart recovery. No distributed transaction layer, event bus, or new journal is justified by this migration.

## D5 — Domain records belong below the FUSE adapter

Move `ReaddirEntry` to `fusefs::merged` (or its private domain submodule). Resolver and engine use it without importing FUSE types; the adapter converts it to dirents/attributes. Keep `readdir` thin over `readdir_typed`. Represent `ResolvedNode` as `Base(BaseNode)` or `Overlay(OverlayEntry)` instead of a boolean plus two partially unused records. Preserve deleted-entry filtering before constructing a visible node.

Keep resolver and mutation engine separate: precedence and directory merging belong to resolver; hydration-before-copy-on-write and mutations belong to engine; inode identities, offsets, lookup counts, attributes, handle pinning/detachment and kernel replies belong to the adapter. Splitting the large adapter into inode/handle private modules is acceptable; a generic filesystem framework is not necessary.

## D6 — Fold forwarding, retain readiness semantics

Put the gate in `ArtifactFuse` and use one private readiness check at the start of applicable handlers. This replaces the forwarding-only `gated_fs` layer, not the `ReadyGate` state machine. Gate before acquiring namespace/store locks. The exact bypass matrix is:

| Bypass readiness | Wait for readiness |
|---|---|
| StatFS; root GetInodeAttributes; ForgetInode; BatchForget; ReleaseDirHandle; SyncFile; FlushFile; ReleaseFileHandle; Destroy | Non-root GetInodeAttributes; LookUpInode; SetInodeAttributes; MkDir; MkNode; CreateFile; CreateLink; CreateSymlink; Rename; RmDir; Unlink; OpenDir; ReadDir; ReadDirPlus; OpenFile; ReadFile; WriteFile; ReadSymlink; Remove/Get/List/SetXattr; Fallocate; SyncFS |

Some operations are unsupported downstream; still preserve their readiness/error ordering. A library's default handler must not bypass that ordering accidentally. Tests use the concrete adapter's private handlers/policy, not a replacement generic filesystem trait.

Use a mutex and condition variable plus an epoch for gate state. Preserve reset subtleties: resetting a pending gate is a no-op; a waiter awakened by an earlier completion and then observing reset returns NotReady as the Go implementation does, rather than silently waiting on a new cycle. MarkReady clears failure; failure after ready is ignored; repeated failure may replace the error. Unit-test these transitions as well as the existing cases.

## D7 — Lock boundaries and lifecycle sequences

Do not merge all locks into one runtime mutex. The source's transition read guard protects an operation from snapshot activation; it does **not** serialize mutations against each other.

| Synchronization owner | Protects | Rule for adjoining boundary |
|---|---|---|
| Daemon service mutex | Runtime/config bookkeeping | Release before I/O, worker joins, or mount operations; recheck identity/config before publishing results |
| Runtime HEAD mutex | Serial HEAD processing | Obtain before transition write; no reverse callback into HEAD processing |
| Adapter namespace read/write gate | Rename/unlink vs handles/namespace operations | Acquired before resolver/engine operation; readiness wait comes first |
| Adapter table/handle mutexes | Inode/handle state | Copy shared handle references out of table before long work; no table lock across hydration or DB I/O |
| Resolver transition read/write guard | Stable visible generation during operation; activation | Engine uses private already-guarded resolver helpers; do not recursively reacquire a Rust read lock |
| Overlay mutation mutex/transaction | Overlay changes and destination revalidation | May query snapshot directly for reconcile; callback must not re-enter resolver or overlay |
| Hydrator queue/inflight mutexes | Queue, dedup, waiter membership | Release before Git I/O and completion callbacks |
| Size batcher mutex | Pending generation/OID sizes | Swap work out before snapshot SQL; stop worker then final flush |

Retain an independent atomic generation read for hydration completion. Replacing generation/time atomics with only a transition `RwLock` can deadlock when a callback tries to acquire a read lock while its caller holds a read guard and a writer is queued. Read the coherent generation/time pair through guarded resolver operations; callback reads only generation. Preserve completion-time generation attribution rather than changing to task-enqueue generation.

### Cross-boundary flows

| Flow | Required sequence and failure boundary | Joint evidence to retain |
|---|---|---|
| Synchronous add | Registry/config validation → acquire/clone Git → publish initial snapshot → return; no mount or persistent workers | CLI tests, daemon preparation tests, Git acquisition/index tests |
| Async prepare | Register state → daemon placeholder mount → background preparation → persist success and revalidate config → reconcile/activate → ready gate → watcher/refresh | async_test stale config, timeout, retries, gate tests |
| Async worker timing | Size batcher and hydrator start with placeholder runtime; watcher/refresh start after prepared activation | mountAsyncRepo and completePreparedRuntime; do not lump all workers together |
| Read base file | Resolve stable generation → verify/hydrate → pin verified descriptor → positional read | hydrator identity/replacement tests plus adapter handle tests |
| Write/rename | Resolve under transition read guard → hydrate base dependencies → overlay mutation/recheck → handle/inode updates | ops and overlay rename tests, adapter namespace tests |
| HEAD change | Serialize HEAD event → read/publish snapshot → transition write → checked overlay reconcile → set time/generation → status → prune | snapshot rollback, ops transition tests, daemon source flow |
| Same OID/new ref | Update persisted HEAD ref/status without unnecessary generation/index reset | daemon HEAD path and watcher branch-switch tests |
| Hydrated size | Completion callback → generation/OID batch → snapshot update outside batch mutex | hydrator callback plus snapshot UpdateSizes; stop-flush test |
| Shutdown | Attempt unmount → on failure retain usable runtime for retry; on success stop/join workers and session, flush sizes while snapshot open, close stores after users finish | daemon unmount failure test and concrete lifecycle tests |

The table states ordering constraints, not a claim of atomicity across all steps. Reconciliation failure must not advance visible resolver state or prune needed generations. Configuration checks must fence stale preparation completion and failure persistence. Use weak callback captures (or another explicitly acyclic ownership arrangement) so hydrator → callback → runtime does not retain all resources forever.

For inflight hydration, use stable `WaiterId` values rather than channel identity. Complete all registered waiters outside the registry lock; removing one waiter does not cancel the producer. Share immutable success metadata and represent errors in a shareable form without requiring `std::io::Error` itself to implement Clone. Return separately owned open descriptors to callers.

## D8 — One redaction boundary and one concrete logger

Keep `auth` independent of logging and Git. It owns the existing redaction functions and bounded diagnostics. `gitstore` owns URL interpretation needed for commands and environment-based credential helper setup; do not introduce a second credential parser in logging. Preserve `RedactLogString`'s explicit-remote handling at Git/daemon diagnostic sites as well as logger-wide `RedactString` processing.

Use a concrete cloneable `logging::Logger` with an owned synchronized output sink, shared by background workers. CLI's borrowed `&mut Write` cannot be retained in worker objects. Tests capture an owned buffer; CLI's immediate response writer can remain borrowed. Keep structured numeric/bool fields typed and redact string, error and Display-derived values before serialization. A value-to-field adapter replaces Go's `Any`/Stringer handling; do not narrow that behavior to strings only. No separate `observability::Logger` trait is needed.

## D9 — Testing seams follow behavior, not one file per Rust module

Preserve all 286 named Go tests and seven named benchmarks as traceability anchors in the individual plans. Tests may share modules/fixtures; none is dropped by consolidation. Private-state tests go in colocated `#[cfg(test)]` modules. Shared test support is test-only and implements full canonical traits; unused fake operations fail loudly unless a deliberate benign behavior is part of the fixture. Real SQLite, Git process, file identity, rollback, and OS pipe tests stay real.

Use subprocesses for CLI environment-sensitive tests, and pass child-specific environment to fake Git processes. Do not mutate global environment concurrently. A small test fixture executable or test-binary helper mode can provide deterministic fake Git behaviors and descendant/pipe cases; it does not become a production ProcessRunner abstraction. Use barriers and bounded joins for concurrency assertions and guaranteed cleanup for failures.

Retaining root E2E assertions requires a subprocess harness because current tests construct Go internals. Introduce the already-proposed executable selector in that harness and run the same black-box scenarios against reference Go and Rust builds. Go package tests against Go cannot certify Rust. Benchmarks remain opt-in with fixture setup outside measured work, original concurrency/object counts and cache states retained; choose the reporting harness during implementation without changing measured behavior.

Linux mounted acceptance must run in [Docker](linux-fuse-docker.md), with `/dev/fuse`, required capability, and fixtures/state on Linux storage. A skipped mount test is not acceptance. macOS needs its own native mounted run; Docker Linux does not validate macFUSE. Windows process-helper parity remains separate from FUSE support.

## Compatibility probes still needed before implementation choices are final

These are specific technical uncertainties, not missing per-file plans or permission requests. They are inputs to the later roadmap.

| Probe | Pass condition | Consequence if it fails |
|---|---|---|
| FUSE adapter candidate (`fuser`) | Linux Docker and native macOS mount; byte names/targets; readdir offsets/plus; attr TTL/mode; unmount/join; exactly one reply; queued readiness does not prevent cleanup/preparation | Choose another binding or a small platform adapter before porting handlers |
| FUSE dispatch/cancellation | Pending gate/hydration requests do not starve release/metadata/shutdown; request cancellation behavior is explicitly supported or limitation documented | Add bounded dispatch with reserved progress paths; do not assume one blocked synchronous callback is harmless |
| SQLite compatibility | Go-created DBs reopen in Rust and vice versa for supported schema; byte TEXT, legacy columns, two-connection pragmas, rollback and query indices pass | Correct binding/configuration rather than silently changing schema |
| Cancellation and Unix processes | Descendants holding pipes cannot defeat timeout; all processes reaped; correct deadline/cancel category | Fix process owner before daemon/hydrator integration |
| Concurrency composition | Gate reset race, transition plus hydration callback, rename revalidation, unmount retry, size flush all terminate with expected state | Revise specific lock/callback boundary, retaining test contract |

The current `fuser::Filesystem` API is a synchronous shared-reference callback interface with Send/Sync requirements; it does not supply the Go context contract automatically. API availability alone does not prove the mount/cancellation probe. [Filesystem documentation](https://docs.rs/fuser/latest/fuser/trait.Filesystem.html).

## Difficulty after consolidation

The largest risk remains behavioral parity, not translating syntax: Git process/credential/index handling; FUSE handles and concurrent mutation; preparation/shutdown fencing; and cache identity verification. Store serialization, canonical records and pure redaction are more bounded work, although schema and byte fidelity still need checks. Existing tests provide strong specifications, but porting/adapting them is a substantial workstream. This review removes avoidable abstraction work; it does not establish a credible calendar estimate or approve implementation. Phase 3 can turn these joined contracts and probes into the requested high-level roadmap.

## Review evidence and audit

The sweep compared the dependencies, ownership and boundary questions across the individual plans, with focused source checks for the compositions above. Key source anchors are [canonical interfaces](../../../../internal/model/types.go), [daemon runtime lifecycle](../../../../internal/daemon/daemon.go), [readiness forwarding](../../../../internal/fusefs/gated_fs.go), [gate state](../../../../internal/fusefs/ready_gate.go), [resolver transitions](../../../../internal/fusefs/merged.go), [engine mutations](../../../../internal/fusefs/ops.go), [adapter handles](../../../../internal/fusefs/fuse_unix.go), [hydration](../../../../internal/hydrator/hydrator.go), [SQLite setup](../../../../internal/meta/sqlite.go), and [HEAD polling](../../../../internal/watcher/watcher.go). The individual plans retain finer symbol/test anchors for the remaining files.

Mechanical audit: 45 inventory sources, 45 individual plans, 45 reconciliation rows, and 45 precedence notes; 895 source function/method declarations still referenced, including 286 Test declarations and seven Benchmark declarations. All inventory source hashes still match, current internal Go file enumeration matches the inventory, and local Markdown links resolve. These checks establish planning coverage, not semantic or runtime correctness. No Go/Rust tests or Docker mounts were run for this documentation-only review.
