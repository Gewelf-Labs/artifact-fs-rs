# FUSE Dispatch and Lifecycle Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make F1–F5 pass with responsive dispatch, cancellable mount work, genuine failed-unmount retry, and preserved service after EBUSY.

**Architecture:** Keep the kernel receive callback short and move owned reply/work items to bounded executors. Separate fast metadata, data/hydration and serialized mutations; mount request epochs provide cancellation without cancelling daemon preparation workers. A serialized lifecycle worker retains the fuser session across OS errors and pending cleanup, while callers wait only for a bounded result.

**Tech Stack:** fuser 0.18 asynchronous owned replies, existing `OpContext`/`ReadyGate`, standard Rust threads/channels, Linux/macOS platform unmount calls, existing Go reliability supervisor.

**Spec:** [Remediation requirements](README.md), [F1–F5 evidence](../../../migration/failure-map.md), current five parent gates in `src/fusefs/dispatch_tests.rs`.

## Global Constraints

- All roadmap constraints apply. This follows the filesystem plan's adapter handoff; preserve its detached-inode contract.
- Increasing `Config::n_threads` alone does not satisfy progress under blocked requests.
- Keep one reply owner and one terminal reply per accepted request. Never drop a queued request silently or introduce unbounded per-request threads.
- Root metadata and RELEASE/FORGET/RELEASEDIR remain available during readiness, hydration and shutdown. A metadata worker must never execute a readiness wait or unknown-size hydration.
- Namespace/handle table locks do not span readiness, hydration, SQLite, Git or backing-file I/O. Removing `handle_ops` without a replacement identity/serialization protocol is prohibited.
- Failed unmount preserves the daemon worker context, stores and original readiness state. Only the old mount-request epoch is cancelled; new requests get a fresh epoch after confirmed OS failure.
- Do not call consuming `BackgroundSession::umount_and_join` or `SessionUnmounter::unmount` for a retryable attempt; their fuser 0.18 implementation can lose private mount ownership on failure.
- Emergency detach belongs only to failed-test cleanup and can never make a production gate pass.

## Review Focus

- Unknown-size/symlink metadata floods must not occupy the fast metadata lane — F1.
- RELEASE during rename/pinning or after cancellation must not wait behind blocked data I/O — F1/F2.
- A namespace mutation racing an open/read must not publish a file acquired for an old path or replay an already-committed write — F2.
- EBUSY must cancel old blocked work while preserving an idle descriptor and a usable new request epoch — F3.
- OS unmount or session join can finish after the caller times out; retries must observe the same owned attempt instead of duplicating it or claiming success — F3.

## File Structure / Ownership

- Create `src/fusefs/dispatch.rs`: bounded admission, queues, request epochs and accounting; register it under `#[cfg(unix)]` in `src/fusefs/mod.rs` so Windows builds do not import fuser-only types.
- Modify `src/fusefs/adapter.rs`: `Arc<FuseCore>` state, asynchronous callbacks, cancellation plumbing, namespace publication and session lifecycle. Core state does not own its executor; lifecycle owns executor/session to avoid ownership cycles.
- Modify `src/fusefs/ready_gate.rs`: nonblocking readiness inspection while preserving existing wait/reset/failure semantics.
- Modify `src/fusefs/platform_linux.rs` / `platform_darwin.rs`: non-consuming OS unmount against the stored raw-byte mount path.
- Extend `src/fusefs/dispatch_tests.rs` and colocated dispatch tests; retain current five parent gate names.
- Coordinate only required daemon lifecycle changes in `src/daemon/service.rs` with the Git owner; do not invert worker shutdown ordering globally.
- Integration owner modifies `tests/docker/reliability/{main.go,main_test.go,cases.json}`. Go counterpart fixtures live in `internal/fusefs/reliability_linux_test.go`.

## Chosen Boundaries

- `DispatchLane::{Metadata, Data, Mutation}`; initial fixed worker counts 2/4/1 and a global limit of 256 accepted ordinary jobs, each retaining its admission permit through internal transfers/retries. These are bounded initial implementation settings, not performance guarantees; tests inject smaller capacities. Inline teardown/root operations do not depend on ordinary queue admission.
- New ordinary admission at capacity completes with `EAGAIN` and records rejection; accepted work is not rejected later merely because it transfers lanes. Do not use EAGAIN to hide namespace races or stale generation checks. Test overload explicitly and document this bounded-resource behavior.
- `ReadyGate::status(&self) -> ReadyStatus`, where `ReadyStatus::{Ready, Pending, Failed(Error)}` is nonblocking. Pending operations transfer to the Data lane before `wait(&OpContext)`; mutation jobs wait for readiness before starting a namespace transaction.
- `resolve_attrs_fast(&self, ctx: &OpContext, ino: INodeNo) -> Result<AttrResolution, Errno>`, where `AttrResolution::{Ready(FileAttr), NeedsHydration(AttrHydration)}`. `AttrHydration` owns the resolved node and generation needed for later validation; it carries no live table lock or borrowed FUSE request.
- `RequestEpoch::child(&self) -> Result<OpContext, Error>`, `begin_drain() -> DrainToken`, `resume_after_failed_drain(DrainToken)`, `finish_drain(DrainToken)`. `DrainToken` contains the epoch identity; stale drain completion cannot reopen a later epoch.
- Lifecycle initial waits: request/handle drain at most 1 second; session-join polling at most 500 ms per attempt; public `unmount()` response within a 1.75-second absolute wait budget, below the existing 2-second gate deadline. OS syscall/helper work executes in the single lifecycle worker so a stuck syscall cannot make the caller wait indefinitely. Timeout is an explicit pending/error outcome, never success.
- Session states distinguish `Mounted`, `UnmountPending`, `JoinPending`, `Unmounted` and terminal join failure. A pending attempt retains ownership, blocks duplicate OS attempts and keeps stores alive. A retry observes/completes it. Admission reopens only after a confirmed failed OS unmount, not merely because the caller timed out.

---

### F0: Extend the existing supervisor for precise paired fault execution

**Files:** `tests/docker/reliability/main.go`, `main_test.go`, `cases.json`.

**Interfaces:** Manifest entries add `backend: "rust" | "go"` and `package` for Go; retain `name`/`timeout_seconds`. Add repeatable `-match <regexp>`. Validate all declared/discovered inventories before filtering; the no-filter CI invocation always executes every parent gate.

- [ ] Add negative tests for filtered-out missing/duplicate/undeclared gates, skipped/incomplete Go events, zero tests, subprocess wait errors and leftover mounts. Confirm new flag/backend tests fail first.
- [ ] Build/list Rust with existing Cargo JSON discovery. Build each Go test package using `go test -c`, discover parents using `-test.list`, and execute one anchored parent with `-test.run`; use Go JSON/test2json events and the existing strict checker principles to reject nested skips and incomplete results. Internal helper tests stay outside the parent naming convention.
- [ ] Preserve process-group deadlines, wait-error failure propagation, incremental logs/results and cleanup checks for both backends. Go parent gates are opt-in during ordinary package testing; the supervisor explicitly sets `AFS_RUN_RELIABILITY=1`, and any skip during that explicit run fails. A selected gate failure must not suppress other selected gates.
- [ ] Run `go test ./tests/docker/reliability ./tests/docker/check-go-events` and current Rust inventory execution. Commit `test: supervise filtered Go and Rust fault gates`.

### F1: Build and verify bounded dispatch primitives

**Interfaces:** `DispatchRuntime::try_submit(lane, context, job) -> Result<(), DispatchJob>` with owned `DispatchJob = Box<dyn FnOnce(Result<OpContext, fuser::Errno>) + Send + 'static>`. A rejected new request invokes its returned job once with EAGAIN; queued cancellation invokes it with the existing cancellation errno mapping. Internal lane transfers retain admission/accounting.

- [ ] Add `metadata_progresses_while_data_workers_block`, `lane_transfer_keeps_one_admission_permit`, `overload_replies_once_without_blocking_dispatch`, and `cancelled_queued_job_releases_admission`. Use barrier-controlled jobs and test-injected small capacities; confirm new contracts fail before implementation.
- [ ] Implement the bounded executors, cancellation-aware queue completion, nonblocking gate status and epoch accounting without switching production adapter callbacks yet. Worker lifecycle must be explicitly owned/joined, not detached per request.
- [ ] Verify internal transfers/retries cannot exceed the admitted bound or drop replies. Only new admission can return EAGAIN at capacity; control work is independent from the ordinary-job pool.
- [ ] Run `cargo test --locked --lib fusefs::dispatch::` and ordinary readiness tests, including cancelled/reset epochs. These prove the new primitives, not mounted F1/F2 acceptance.
- [ ] Commit `feat: add bounded FUSE dispatch primitives`. Current mounted starvation gates remain red until F2 integrates them.

### F2: Integrate asynchronous callbacks and safe namespace publication

**Files:** `src/fusefs/adapter.rs`, `src/fusefs/dispatch.rs`, adapter regression tests. Depends on F1 and S1/S2.

**Interfaces:** Mutation jobs serialize namespace changes and writes/truncation that require ordering. Namespace and per-handle versions are captured under short locks; a mutation marks the affected identity in-progress before engine I/O and publishes a stable new version only after inode/path/handle updates. Data/metadata jobs carry the captured identity and request epoch.

- [ ] Add barrier tests `unknown_size_metadata_transfers_without_starving_known_attrs`, `release_progresses_during_namespace_preparation`, `open_does_not_publish_pre_rename_backing`, `read_during_unlink_uses_retained_inode`, `cancelled_old_epoch_cannot_publish_handle`, and `namespace_retry_does_not_repeat_committed_write`. Preserve S2's recreated-path and permission-mode assertions; record current F1/F2 mounted failures before refactoring.
- [ ] Refactor `ArtifactFuse` to own shared core state; move owned raw-byte arguments and fuser replies into jobs. Keep statfs, root attributes, FORGET, RELEASE and RELEASEDIR on short nonblocking control paths. Classify every other callback in a checked policy table: known metadata → Metadata; readiness/unknown-size hydration/content → Data; namespace and other state-changing operations → Mutation. Classify flush/fsync by actual work rather than treating them as harmless inline cleanup.
- [ ] Implement staged attribute resolution: fast metadata never calls readiness wait, hydrated blob reads or cache fetch. Transfer pending readiness and unknown-size file/symlink work to Data. Thread the accepted request context through ready/attrs/pin/read/hydration/engine helpers, replacing background contexts without changing existing errno mapping.
- [ ] Remove `handle_ops` from RELEASE and stop holding table locks over I/O. Replace its namespace safety with Mutation-lane ordering plus pre/post identity validation; do not simply delete synchronization. Read/open/metadata conflicts reschedule the same accepted request with its permit and cancellable context until a stable view is obtained. Do not invent ordinary-race EAGAIN or retry a write after its side effect committed.
- [ ] Separate potentially blocking pin/hydration preparation from short map publication; revalidate the target before mutation commit. Ensure failed preparation leaves usable attachment/state. Every error/cancellation branch must clear in-progress markers and wake/requeue dependent requests.
- [ ] Run focused barrier tests, S2/P3 adapter regressions, all Rust selected filesystem sequences and concurrent directory rename. Run `go run ./tests/docker/reliability -match 'reliability_(closed_readiness|blocked_hydration)_preserves'` in the Linux environment; require actual kernel-pending acknowledgements and metadata/RELEASE progress with blocker count greater than worker count but below admission capacity. Run all ordinary FUSE tests serially. A stale-handle, unexpected EAGAIN, lost write or leaked admission/reference is a regression.
- [ ] Review the complete callback/lock/context matrix and commit `fix: isolate blocking FUSE callbacks and preserve namespace identity`. Mounted F1/F2 must pass at this boundary; lifecycle F3–F5 are addressed next.

### F3: Cancel, drain and unmount with retained ownership

**Interfaces:** `platform_*::try_unmount(path: &Path) -> io::Result<()>` performs a non-consuming OS attempt. Lifecycle owns the entire `BackgroundSession`; `MountedSession::unmount(&self) -> Result<(), Error>` submits/observes one attempt and returns within its absolute caller budget. `join(&self, ctx: &OpContext)` honors pending/failed lifecycle state rather than reporting an absent Option as success.

- [ ] Strengthen current EBUSY gate to assert an idle open descriptor still works and a new metadata/read request succeeds after failure. Add unit tests `failed_drain_rotates_epoch_without_reviving_old_work`, `concurrent_unmount_callers_share_attempt`, `unmount_timeout_retains_pending_attempt`, and `join_timeout_cannot_report_unmounted_success`.
- [ ] Begin drain atomically: stop ordinary admission, cancel old epoch, continue teardown callbacks, and wait up to 1 second for accepted work/handles to drain. Old work must complete or cancel exactly once. Do not cancel daemon preparation/hydrator workers or permanently fail the readiness gate at this point.
- [ ] Attempt external OS unmount while retaining the session. Linux uses non-lazy `umount2`; non-root EPERM may use checked `fusermount3 -u -- <path>` with bounded child supervision. macOS uses its non-consuming platform unmount. Preserve errno/diagnostics and raw mount-path bytes.
- [ ] On confirmed EBUSY/other OS failure, retain the mounted session, rotate to a fresh request epoch and reopen admission before reporting the error. Old cancelled contexts stay cancelled. On a pending OS result, retain `UnmountPending`; caller timeout does not resume admission or initiate another syscall.
- [ ] After confirmed successful OS unmount, move the complete session into a single owned join operation and keep `JoinPending` until the receive loop and dispatch jobs are gone. A delayed join retains its completion receiver/worker and all needed state. Treat a join error distinctly from success; the later retry cannot falsely return Ok because an Option was emptied.
- [ ] Preserve daemon worker/store ownership until cleanup truly succeeds. Keep the existing failed-unmount worker-preservation regression and extend it for request-epoch rotation and JoinPending. Normal worker cancellation/gate failure occurs after completed unmount, not as a blanket pre-unmount daemon shutdown change.
- [ ] Run all five Rust FUSE gates through the supervisor, then ordinary daemon/FUSE tests and selected restarts. Require F4/F5 to cancel without test-side `mark_failed`/hydrator stop, F3 to return actual EBUSY then genuinely remove the mount on retry, and no timeout/leftover mount. For synthetic stuck OS/join helpers, require a bounded error plus retained ownership, not impossible forced success.
- [ ] Commit lifecycle/daemon integration as `fix: preserve and drain FUSE sessions across unmount attempts`.

### F4: Measure the Go counterparts before closing attribution

**Files:** `internal/fusefs/reliability_linux_test.go`, supervisor manifest; no Go production fix in this task.

- [ ] Add `TestReliabilityClosedReadinessPreservesRootMetadataProgress`, `TestReliabilityBlockedHydrationPreservesMetadataAndReleaseProgress`, `TestReliabilityUnmountCancelsClosedReadinessRequests`, `TestReliabilityUnmountCancelsBlockedHydrationRequests`, and `TestReliabilityFailedUnmountRetainsRetryableSession`. Canonical `model.Hydrator` fakes implement the whole interface.
- [ ] Reuse the evidence standard: actual mounted clients, 32 confirmed kernel-pending requests, explicit callback entry/cancellation, root EBUSY semantics, independent cleanup and external deadlines. Go unit readiness/fake mount passes do not substitute for these gates.
- [ ] Run each exact parent through F0, retain raw results, then run all Rust/Go FUSE gates together. Require full inventory coverage even if some Go cases newly fail. Update the failure map from observations; do not assume source-inferred Go passes.
- [ ] If Go cancellation/retry fails, author a Go-only repair task with the reproduced state transition and the same acceptance assertions before changing Go. That task belongs to the reference repair branch; it must pass before overall migration acceptance, while Rust completion remains separately reportable.
- [ ] Commit paired tests and attribution as `test: compare mounted Go and Rust FUSE lifecycle faults`.

## Final Verification

Run focused tests before full suites. Rebuild then run `checks`, `selected`, `reliability`; after correctness passes run release `stress` and `benchmark`. Keep queue/thread/resource observations to detect accidental unbounded concurrency. Native Linux/macFUSE acceptance and any unimplemented per-kernel INTERRUPT semantics remain explicit separate evidence; mount-epoch cancellation alone does not prove every cancellation source.
