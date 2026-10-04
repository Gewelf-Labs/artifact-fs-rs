# Filesystem Semantics Gap Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Close P1/P2 while retaining the already-fixed P3 descriptor contract and on-disk Go compatibility.

**Architecture:** Project native symlink metadata at the kernel boundary. Reuse the adapter's existing detached-inode representation for unlink, retaining each open file description independently from its former pathname. Keep persistent overlay semantics and canonical model interfaces intact.

**Tech Stack:** Rust, fuser 0.18, SQLite overlay, Go selected-executable E2E harness, Docker Linux FUSE.

**Spec:** [Remediation requirements](README.md), [failure map](../../../migration/failure-map.md), existing `AGENTS.md` and `docs/migration/testing.md`.

## Global Constraints

- Preserve staged Git state, local refs, raw-byte paths/targets and binary contents.
- Use existing canonical model traits and `model::clean_path`; no substitute interfaces or path wrappers.
- Stored symlink mode stays `0o120000`; no schema migration is required for a presentation fix.
- Keep directory/file mode semantics and the existing rename-overwrite regression intact.
- No Go production changes in this plan; Go reference repairs have a separate owner/commit boundary.
- Commands below are planned verification, not claimed results. Rebuild the Docker image after source edits.
- Only the filesystem owner edits `src/fusefs/adapter.rs` during these tasks. Hand it off before FUSE lifecycle work.

## Review Focus

- Old Go-created symlink rows must show correct mounted metadata without rewriting shared databases — S1.
- Raw-byte/dangling symlink targets and staged symlink status must survive the attribute change — S1.
- A failed unlink/pin must preserve namespace, bytes and the usable open handle — S2.
- Recreating the same pathname must not reconnect an old descriptor to the new inode — S2.
- Read-only/write-only/O_PATH handles, permission changes, and either RELEASE/FORGET order must preserve access rules and eventually free detached state — S2.

## File Structure and Interfaces

- Modify `src/fusefs/adapter.rs`: existing `attr(...) -> FileAttr`, `ArtifactFuse::unlink`, `pin_destination`, `DetachedInode`, inode/path/handle maps, colocated private tests.
- Modify `e2e_sequence_test.go`: independent unlink scenarios using existing `sequenceOp` and `runFilesystemSequence(t, seed, steps, scenario, operations)`; preserve the complete descriptor sequence.
- Test `src/overlay.rs` and `tests/sqlite_compatibility.rs`: existing canonical stored-mode and bidirectional fixtures remain unchanged unless adding assertions.
- Test `e2e_interchange_test.go`: actual Go/Rust state handoffs remain required.
- Existing `Engine::unlink(&self, ctx: &OpContext, path: &[u8]) -> Result<(), Error>` and model traits remain the boundary. Do not introduce a public filesystem interface.

---

### S1: Correct symlink attributes without changing persistent modes

**Files:** `src/fusefs/adapter.rs`; assertions in `e2e_sequence_test.go` and `tests/sqlite_compatibility.rs` if needed.

**Interfaces:** Consumes canonical node type/mode; produces unchanged `FileAttr` shape with `perm == 0o777` for `FileType::Symlink` on Linux. `RegularFile`/`Directory` continue using existing permission extraction. macOS presentation is validated separately before platform acceptance.

- [ ] Add `symlink_attributes_project_native_permissions_without_changing_git_mode`: `attr(..., FileType::Symlink, 0o120000, ...)` has `perm == 0o777`; regular modes `0o644`/`0o755` and directory mode `0o700` remain exact. Verify a Go-created legacy overlay symlink row remains stored as `0o120000` after Rust reopen/read.
- [ ] Run `cargo test --locked --lib symlink_attributes_project_native_permissions_without_changing_git_mode` inside the current Linux image; require the new assertion to fail on the existing zero permission bits.
- [ ] Update only the central FUSE attribute projection for symlinks. Keep Git modes, overlay rows, target bytes, size, and times untouched; use the same projection for LOOKUP/GETATTR/CREATE responses.
- [ ] Run the new unit test, retained raw-byte symlink tests, `TestE2EFilesystemSequences/symlinks_and_restart`, `TestE2EFilesystemSequences/seeded`, and `TestE2EGitCommitSymlink` with the Rust binary. Exercise uncommitted, committed, dangling and raw-byte target fixtures. Record any newly exposed sequence failure with its seed/operation instead of weakening the oracle.
- [ ] Run `cargo test --locked --test sqlite_compatibility`, then both daemon handoff directions through `selected`. Require identical stored mode/index/status expectations. Go's mounted symlink permission failure remains attributed to the unchanged Go baseline until V2.
- [ ] Review the diff and commit only this task's changes as `fix: project native FUSE symlink permissions` when executing the plan.

### S2: Keep unlinked inodes alive until kernel and open references end

**Files:** `src/fusefs/adapter.rs`, `e2e_sequence_test.go`; only necessary direct-engine coverage in `src/fusefs/ops.rs`.

**Interfaces:** Reuse `DetachedInode` and existing `Inode::{detached, unlinked_attr}`. Add private `commit_detached_inode(&self, state: DetachedInode)` to publish retained state and remove the path→inode binding only when it still names `state.ino`. Keep existing per-handle backing descriptors, generation and access semantics; no public API/schema change.

- [ ] Promote the temporary attribution probe into independent `unlink_open` and `rename_then_unlink_open` scenarios in `TestE2EFilesystemSequences`. Retain the original descriptor sequence. Assert: old descriptor `fstat` succeeds; old bytes remain readable; permitted writes/truncation/sync work; pathname disappears; recreating it yields separate bytes/inode; old descriptor changes do not change the replacement. The current sequence metadata records only mode/size: add explicit native-versus-mounted `unix.Fstat` assertions for `nlink == 0` on the unlinked descriptor. Compare old/new inode identity within each filesystem, never raw inode numbers across the two filesystems.
- [ ] Add `unlink_retains_inode_until_release_and_forget`, `failed_unlink_preserves_attached_inode`, and mounted `unlink_open_handles_preserve_access_modes` regressions. Cover base/overlay files, read-only/write-only/mixed handles, chmod after open, and Linux O_PATH. Test both RELEASE-before-FORGET and FORGET-before-RELEASE; after the last references end no retained map entry/backing descriptor remains. A directory unlink must return the native error without producing a tombstone.
- [ ] Run the named Rust tests and paired independent selected unlink scenarios before implementation. Confirm the known `ENOENT` failures in both binaries; run native replay tests to verify the fixture itself.
- [ ] In `ArtifactFuse::unlink`, validate the target, capture/pin the same state used for rename displacement before removing its pathname, and publish detachment only after `Engine::unlink` succeeds. A pin/unlink failure leaves the attachment and namespace valid. Use `commit_detached_inode` for both unlink and successful rename displacement so identity cleanup has one implementation. Never remove inode state just because the pathname disappeared.
- [ ] Preserve existing descriptors with their original access modes; do not reopen them with broader rights after chmod. Do not let a saved pathname drive detached reads/writes/attributes. Reuse existing RELEASE/FORGET reclamation and test it rather than add a second reference counter. Avoid table locks around hydration; FUSE task F2 subsequently supplies cancellable operation contexts for all potentially blocking preparation.
- [ ] Rerun targeted tests, the existing `rename_overwrite_keeps_open_destination_descriptors_independent`, the non-root permission variant, and every Rust filesystem sequence. Verify direct/renamed unlink pass and the already-fixed overwrite contract stays green. Repeat both state handoffs and SQLite fixtures.
- [ ] Review inode/path/handle lock ordering with the FUSE lifecycle owner, update the P1 mapping, and commit `fix: retain unlinked FUSE inodes for open references`.

## Verification and Handoff

Use the commands in [testing.md](../../../migration/testing.md). Focused mounted tests require the same Linux container prerequisites, isolated state/local remote and selected absolute binary path as the existing runner; do not run them against a Windows bind-mounted fixture.

```powershell
./tests/docker/run-local.ps1 -Suite checks
./tests/docker/run-local.ps1 -Suite selected -NoBuild
```

At this checkpoint Rust P1/P2/P3 should pass, and Go's known baseline failures must remain visible. A combined selected exit of 1 does not permit marking this Rust task failed without examining per-backend outcomes, nor does a Rust pass establish overall migration acceptance. Record exact image/source hashes and outcomes, then hand the adapter to the FUSE lifecycle owner.
