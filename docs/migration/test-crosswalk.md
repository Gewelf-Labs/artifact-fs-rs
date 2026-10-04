# Go to Rust declaration crosswalk

The [machine-readable manifest](test-crosswalk.json) inventories **286 internal Go tests and seven internal benchmarks** across all platform build tags. Every declaration has an explicit disposition. This is an inventory and semantic-review record, not a report of executed Rust tests or replacement acceptance.

The initial review inspected 44 mappings: **14 mapped, 30 partial, 249 unresolved**. `mapped` means the referenced Rust assertion body covers the retained Go declaration's assertions after manual comparison. `partial` records an inspected counterpart with specific missing assertions or workload differences. `unresolved` means no complete assertion-level comparison has been established; it does **not** mean the implementation or a related Rust test is absent. No row was marked mapped merely because names resembled one another.

The inspected set covers watcher, SQLite connection setup, hydration tests/workloads, selected CLI and registry cases, and the synthetic Git tree benchmark. The reasons in partial rows identify such gaps as omitted fetch counters, returned-cache-path assertions, post-stop requests, registry version/error preservation, and the successful bounded-read fallback. These remain acceptance work even when broader tests pass. All seven benchmark workloads have actual Rust references, but matching timing/allocation accounting and paired execution remain partial.

Run from the repository root:

```sh
go test ./tests/crosswalk
go run ./tests/crosswalk
go run ./tests/crosswalk -json crosswalk-report.json
go run ./tests/crosswalk -strict
```

The default check exits zero when inventory and references are consistent, including a consistently recorded unresolved case. It prints gap counts and `Semantic mapping complete: false`; the JSON report includes every partial/unresolved row and its reason. `-json -` sends only JSON to stdout and the summary to stderr. `-strict` exits nonzero until every row is mapped and structurally valid. Even a future strict pass will not certify test execution, performance, platform support, or semantic correctness by itself.

The checker uses Go's parser rather than name-search output to enumerate source functions. It rejects missing, extra, duplicate, or stale rows, invalid statuses, absent explanations, missing Rust references, ordinary helper functions presented as tests, ambiguous Rust names, and changed reviewed bodies. Rust test references require a real adjacent `#[test]` attribute. Comment and string contents cannot satisfy the lexical reference check. Source and Rust function fingerprints normalize CRLF to LF, so the same manifest works on Windows and Linux.

To refresh the source inventory:

```sh
go run ./tests/crosswalk -refresh
```

Refresh adds new declarations as unresolved. It deliberately preserves removed rows and old fingerprints so changed source or Rust assertions still fail review; it never certifies new mappings or silently accepts assertion changes. Review and edit the relevant row after comparing the complete source/Rust tests, their fixture assumptions and subtests. The checker prints the current body fingerprint for a stale row/reference. Copy that fingerprint only after reviewing the change. Remove a stale declaration row only after confirming the source deletion was intentional.

References use a repository-relative Rust file and a function name unique within that file. Workload references must live under `benches/`. The lexical checker does not expand Rust macros or evaluate `cfg`, `ignore`, build success, or runtime skips. Function fingerprints do not cover shared fixtures/helpers or production behavior, so those changes still require normal review. Root mounted E2E/benchmark entrypoints, additional Rust-only regressions, execution logs and native platform gates are outside this internal-declaration inventory and remain separate acceptance evidence.
