# Rust migration planning brief

## Requested sequence and current scope

The user requested bottom-up migration planning: first an individual Rust implementation plan for every internal Go file, then a cross-file review to simplify boundaries and references, and finally a high-level roadmap. Phase 1 is complete. The user subsequently requested phase 2: evaluate how to join the plans. The [boundary review](phase-2-boundaries.md) and [per-file reconciliation](phase-2-files.md) record that work. The specifically requested regular-speed GPT-6.1 Sol agent review remains unavailable; this pass was performed directly in the parent chat without spawning a priority-tier Sol agent.

This is a planning exercise. Do not implement Rust, modify Go code, install dependencies, or commit changes. Phase-2 decisions supersede contradictory first-pass interfaces; source contracts remain authoritative. The user subsequently requested file ownership and Superpowers milestone plans: the [phase-3 roadmap](roadmap.md) and [ownership register](ownership.md) now define those, with eight linked milestone plans. The proposed architecture still needs its documented compatibility probes.

## Source baseline

- Repository commit at inventory: `2b87a48691ef4ae82d391b7bbe4976c06c7fadf7`.
- `inventory.json` records all 45 `internal/**/*.go` paths, source SHA-256 hashes, physical line counts, and function declarations. Source hashes define the inspected baseline more precisely than the commit alone.
- All 24 internal production files and 21 internal test/benchmark files require separate documents in `files/`. The CLI entrypoint under `cmd/`, root E2E tests, CI, and examples may be cited as consumers or validation dependencies but are outside this per-file inventory.
- The source and repository `AGENTS.md` are the behavioral specification. Source-observed behavior takes precedence over stale README descriptions. Distinguish existing behavior from a proposed improvement.

## Working assumptions and non-negotiable contracts

- Target current Linux/macOS functionality; preserve the existing Windows Git process helper as a separately scoped helper, not a promise of native Windows FUSE support.
- Per the user's 2026-10-03 direction, run Linux FUSE validation in Docker. Follow [Linux FUSE Docker validation](linux-fuse-docker.md); keep mounted state and fixtures on the container's Linux filesystem. macOS FUSE validation remains native. No runtime tests are being executed in this planning pass.
- Keep Git as an external executable and SQLite as storage. Preserve CLI behavior, state paths, schema semantics, persisted data, and compatibility with existing fixtures initially.
- Port canonical `model` interfaces into shared Rust contracts; do not introduce competing subset interfaces. Concrete signatures in local plans remain proposals for the later cross-file review.
- Preserve one canonical path-normalization function with `model.CleanPath()` semantics. Do not scatter local normalizers. Preserve non-UTF-8 OS path/blob bytes where the source supports them; explicitly identify text boundaries.
- Keep credentials out of Git argv and unredacted logs. Preserve environment/helper credential handling and redaction.
- Stream blob bytes without converting them to text. Keep `GIT_NO_LAZY_FETCH=1` on batch size checks and preserve unknown-size behavior.
- Preserve staged Git state; avoid adding redundant index resets after clone or during watcher updates.
- `ARTIFACT_FS_ROOT` is the persistent state root; `daemon --root` is the mount root.
- `add-repo` is one-shot by default. Async registration, gated mounts, preparation retries, readiness publication, worker startup, and shutdown must preserve their distinct contracts.
- Preserve SQLite deletion records (`kind='delete'`), WAL, per-connection settings, transaction boundaries, snapshot generations, overlay reconciliation, and backing file behavior.
- Preserve current HEAD/current-ref watcher behavior including branch switches and packed refs.
- Do not treat retained Go tests against old Go internals as coverage of Rust. Port internal tests, or explicitly describe a process-level adaptation. Retained root E2E assertions need a subprocess harness before testing a replacement executable. Go race instrumentation does not observe Rust code.

## Per-file plan contract

Each document must identify its exact Go source path and source line anchors, proposed Rust destination(s), role, all source functions/types or explicit helper groupings, dependencies and consumers, proposed public/private interface shapes, ownership/concurrency/error decisions, ordered checkable implementation steps, named validation cases with concrete assertions, and cross-file questions reserved for phase 2. Do not use vague "port the logic" instructions or silently drop source behavior.

For test files, inventory every top-level `Test*` and `Benchmark*` declaration and map it to a Rust test/benchmark or a specifically justified harness adaptation. Cover meaningful table-driven/subtest behavior in the assertions. Preserve fixture semantics, environmental requirements, and determinism. For production files, cover every source function via named responsibility groups; not every helper needs a separate Rust function.

Tests that expose an existing limitation must say so. New safety or simplification proposals must be labeled as proposals, not portrayed as existing guarantees. Document meaningful validation, not tests that merely restate a trivial implementation.

The planned Rust crate location is provisionally the repository root (`Cargo.toml`, `src/`, `tests/`, `benches/`) while Go remains available as the reference implementation. It is a location convention for linking these documents, not authorization to scaffold a crate.

## Agent provenance and later stages

Phase 1 authors use `gpt-6-luna` with high reasoning effort through the available agent tool. The interface exposes no independent speed selector. Each agent owns disjoint plan files and must not edit source, another agent's plans, this brief, or the inventory.

The user originally deferred phase 2 because regular-speed GPT-6.1 Sol could not be selected, then requested continuation of the boundary sweep. No unsupported speed setting is claimed: the parent chat performed that pass directly. Phase 3 was then requested explicitly and authored using the Superpowers writing-plans skill, with one primary owner/milestone for each source and a dependency-ordered roadmap. No new implementation agents have been launched for this planning pass.
