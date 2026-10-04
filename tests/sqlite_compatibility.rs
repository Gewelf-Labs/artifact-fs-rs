//! Exchanges actual Go- and Rust-created SQLite databases and overlay files.
//! Requires Go on PATH; missing tooling fails this acceptance test explicitly.
//! Runs on supported FUSE platforms: the Go store cannot open absolute Windows
//! paths because its SQLite URI construction treats the drive as an authority.
#![cfg(unix)]
use artifact_fs::{
    model::{
        self, BaseNode, NodeType, OpContext, OverlayKind, OverlayStore, PreparedSource, Registry,
        RepoConfig, RepoId, SizeState, SnapshotStore,
    },
    overlay, registry, snapshot,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs,
    path::Path,
    process::Command,
    time::{Duration, UNIX_EPOCH},
};

const STAMP: u64 = 1_600_000_000_123_456_789;
const RAW_FILE: &[u8] = b"dir/file-\xff\t\n";
const RENAMED_FILE: &[u8] = b"dir/renamed-\xfe";

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(output, "{byte:02x}").unwrap();
    }
    output
}

fn path_hex(path: &Path) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        hex(path.as_os_str().as_bytes())
    }
    #[cfg(not(unix))]
    {
        hex(path.to_str().expect("portable fixture path").as_bytes())
    }
}

fn config(root: &Path) -> RepoConfig {
    #[cfg(unix)]
    let data = {
        use std::os::unix::ffi::OsStrExt;
        root.join(OsStr::from_bytes(b"state-\xff"))
    };
    #[cfg(not(unix))]
    let data = root.join("state");
    RepoConfig {
        id: RepoId("sqlite-fixture-id".into()),
        name: "sqlite-fixture".into(),
        mount_root: data.join("mounts"),
        mount_path: data.join("mounts/repo"),
        remote_url: "https://example.invalid/repo.git".into(),
        remote_url_redacted: "https://example.invalid/repo.git".into(),
        branch: "fixture".into(),
        refresh_interval: Duration::from_nanos(1_234_567_890),
        git_dir: data.join("repo.git"),
        overlay_dir: data.join("overlay"),
        blob_cache_dir: data.join("blobs"),
        meta_db_path: data.join("snapshot.db"),
        overlay_db_path: data.join("overlay.db"),
        enabled: true,
        prepared_git_dir: false,
        fetch_ref: "refs/tags/fixture".into(),
        prepare_state: "failed".into(),
        prepare_error: "fixture interrupted".into(),
        required_commit: "a".repeat(40),
        history_depth: 7,
        remote_refresh_disabled: true,
        acquired_ref: "refs/tags/fixture".into(),
        acquired_commit: "a".repeat(40),
        acquired_at: Some(UNIX_EPOCH + Duration::from_nanos(STAMP)),
        config_version: "fixture-v1".into(),
    }
}

fn nodes() -> Vec<BaseNode> {
    [
        (
            b".".as_slice(),
            NodeType::Dir,
            0o040755,
            'c',
            SizeState::Known,
            0,
        ),
        (b"dir", NodeType::Dir, 0o040750, 'd', SizeState::Known, 0),
        (
            RAW_FILE,
            NodeType::File,
            0o100755,
            'e',
            SizeState::Known,
            12,
        ),
        (
            b"later",
            NodeType::File,
            0o100644,
            'f',
            SizeState::Unknown,
            0,
        ),
        (
            b"link",
            NodeType::Symlink,
            0o120000,
            'b',
            SizeState::Known,
            11,
        ),
    ]
    .into_iter()
    .map(
        |(path, node_type, mode, oid, size_state, size_bytes)| BaseNode {
            repo_id: RepoId::default(),
            path: model::clean_path(path),
            node_type,
            mode,
            object_oid: oid.to_string().repeat(40),
            size_state,
            size_bytes,
        },
    )
    .collect()
}

fn create(root: &Path) {
    let ctx = OpContext::background();
    let cfg = config(root);
    let registry = registry::Store::open(&ctx, &root.join("registry.db")).unwrap();
    registry.add_repo(&ctx, cfg.clone()).unwrap();
    let snapshot = snapshot::Store::open(&ctx, &cfg.meta_db_path).unwrap();
    assert_eq!(
        snapshot
            .publish_generation(&ctx, &cfg.required_commit, "refs/heads/fixture", &nodes())
            .unwrap(),
        1
    );
    let overlay = overlay::Store::open(&ctx, &cfg).unwrap();
    overlay
        .mkdir(&ctx, &model::clean_path(b"dir"), 0o750)
        .unwrap();
    let path = model::clean_path(RAW_FILE);
    overlay.create_file(&ctx, &path, 0o640).unwrap();
    overlay
        .write_file(&ctx, &path, 0, b"\x00\xffinit\r\n")
        .unwrap();
    overlay
        .set_mtime(&ctx, &path, UNIX_EPOCH + Duration::from_nanos(STAMP))
        .unwrap();
    overlay
        .create_symlink(&ctx, &model::clean_path(b"link"), b"../raw-\xfe/target")
        .unwrap();
    overlay
        .remove(&ctx, &model::clean_path(b"deleted-\xff"))
        .unwrap();
    let source_path = root.join("copy-source");
    fs::write(&source_path, b"\x00\xfebase").unwrap();
    let source = fs::File::open(source_path).unwrap();
    let base = BaseNode {
        repo_id: cfg.id.clone(),
        path: model::clean_path(b"tracked"),
        node_type: NodeType::File,
        mode: 0o100755,
        object_oid: "e".repeat(40),
        size_state: SizeState::Known,
        size_bytes: 6,
    };
    overlay
        .ensure_copy_on_write_from(&ctx, &cfg, &base.path, &base, &source)
        .unwrap();
}

fn mutate(root: &Path) {
    let ctx = OpContext::background();
    let registry = registry::Store::open(&ctx, &root.join("registry.db")).unwrap();
    let cfg = registry.get_repo(&ctx, "sqlite-fixture").unwrap();
    registry
        .update_refresh(&ctx, &cfg.id, Duration::from_nanos(5_000_000_777), false)
        .unwrap();
    registry
        .begin_prepare(&ctx, &cfg, "preparing", "fixture-v2")
        .unwrap();
    let cfg = registry.get_repo(&ctx, &cfg.name).unwrap();
    registry
        .update_prepare_state_for_config(&ctx, &cfg, "ready", "")
        .unwrap();
    registry
        .record_acquisition(
            &ctx,
            &cfg,
            &PreparedSource {
                ref_name: cfg.fetch_ref.clone(),
                commit: cfg.required_commit.clone(),
                verified: true,
                acquired: true,
            },
        )
        .unwrap();
    let snapshot = snapshot::Store::open(&ctx, &cfg.meta_db_path).unwrap();
    snapshot
        .update_sizes(&ctx, 1, &HashMap::from([("f".repeat(40), 987)]))
        .unwrap();
    let mut updated = nodes();
    updated[2].mode = 0o100644;
    assert_eq!(
        snapshot
            .publish_generation(&ctx, &"b".repeat(40), "refs/heads/next", &updated)
            .unwrap(),
        2
    );
    let overlay = overlay::Store::open(&ctx, &cfg).unwrap();
    let renamed = model::clean_path(RENAMED_FILE);
    overlay
        .rename(&ctx, &model::clean_path(RAW_FILE), &renamed)
        .unwrap();
    overlay.truncate(&ctx, &renamed, 0).unwrap();
    overlay
        .write_file(&ctx, &renamed, 0, b"\xff\x00after")
        .unwrap();
    overlay.set_mode(&ctx, &renamed, 0o755).unwrap();
    overlay
        .set_mtime(
            &ctx,
            &renamed,
            UNIX_EPOCH + Duration::from_nanos(STAMP + 123),
        )
        .unwrap();
    overlay
        .remove(&ctx, &model::clean_path(b"tracked"))
        .unwrap();
}

fn config_report(c: &RepoConfig) -> Value {
    json!({
        "id": c.id.0, "name": c.name, "mount_root": path_hex(&c.mount_root), "mount_path": path_hex(&c.mount_path),
        "remote_url": c.remote_url, "remote_url_redacted": c.remote_url_redacted, "branch": c.branch,
        "refresh_interval_ns": c.refresh_interval.as_nanos() as u64, "git_dir": path_hex(&c.git_dir),
        "overlay_dir": path_hex(&c.overlay_dir), "blob_cache_dir": path_hex(&c.blob_cache_dir),
        "meta_db_path": path_hex(&c.meta_db_path), "overlay_db_path": path_hex(&c.overlay_db_path),
        "enabled": c.enabled, "prepared_git_dir": c.prepared_git_dir, "fetch_ref": c.fetch_ref,
        "prepare_state": c.prepare_state, "prepare_error": c.prepare_error, "required_commit": c.required_commit,
        "history_depth": c.history_depth, "remote_refresh_disabled": c.remote_refresh_disabled,
        "acquired_ref": c.acquired_ref, "acquired_commit": c.acquired_commit,
        "acquired_at_ns": c.acquired_at.unwrap().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64,
        "config_version": c.config_version,
    })
}

fn node_report(n: &BaseNode) -> Value {
    json!({"repo_id": n.repo_id.0, "path": hex(n.path.as_bytes()), "type": n.node_type.as_str(),
        "mode": n.mode, "oid": n.object_oid, "size_state": n.size_state.as_str(), "size_bytes": n.size_bytes})
}

fn inspect(root: &Path) -> Value {
    let ctx = OpContext::background();
    let registry = registry::Store::open(&ctx, &root.join("registry.db")).unwrap();
    let cfg = registry.get_repo(&ctx, "sqlite-fixture").unwrap();
    assert_eq!(registry.list_repos(&ctx).unwrap().len(), 1);
    let snapshot = snapshot::Store::open(&ctx, &cfg.meta_db_path).unwrap();
    let (head, reference, generation) = snapshot.read_state(&ctx).unwrap();
    assert_eq!(snapshot.current_generation(&ctx).unwrap(), generation);
    let generations: Vec<_> = (1..=generation)
        .map(|g| {
            let rows: Vec<_> = nodes()
                .into_iter()
                .map(|n| {
                    node_report(
                        &snapshot
                            .lookup_node(&ctx, g, &n.path)
                            .unwrap()
                            .expect("fixture snapshot node"),
                    )
                })
                .collect();
            let children: Vec<_> = snapshot
                .list_children(g, &model::clean_path(b"dir"))
                .unwrap()
                .iter()
                .map(node_report)
                .collect();
            json!({"nodes": rows, "children": children})
        })
        .collect();
    let overlay = overlay::Store::open(&ctx, &cfg).unwrap();
    let entries: Vec<_> = overlay
        .list_all(&ctx)
        .unwrap()
        .into_iter()
        .map(|e| {
            assert_eq!(overlay.lookup(&ctx, &e.path).unwrap().as_ref(), Some(&e));
            let content = if e.backing_path.as_os_str().is_empty() || e.kind == OverlayKind::Mkdir {
                String::new()
            } else {
                hex(&fs::read(&e.backing_path).unwrap())
            };
            json!({"repo_id": e.repo_id.0, "path": hex(e.path.as_bytes()), "kind": e.kind.as_str(),
            "backing_path": path_hex(&e.backing_path), "mode": e.mode, "size_bytes": e.size_bytes,
            "mtime_ns": e.mtime_unix_ns, "ctime_ns": e.ctime_unix_ns, "source_oid": e.source_oid,
            "source_mode": e.source_mode, "target": hex(&e.target_path), "content": content})
        })
        .collect();
    json!({"config": config_report(&cfg), "head": head, "ref": reference, "generation": generation,
        "generations": generations, "overlay": entries, "dirty_count": overlay.dirty_count(&ctx).unwrap()})
}

fn go(executable: &Path, action: &str, root: &Path) -> Value {
    let result = Command::new(executable)
        .args([OsStr::new(action), root.as_os_str()])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "Go fixture {action} failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    serde_json::from_slice(&result.stdout).expect("Go fixture JSON")
}

// Project a canonical current Go fixture into an exact historical schema. The
// data is created through Go APIs; the checked-in DDL comes verbatim from Git
// history. Both stores must execute their real schema upgrades when reopening.
fn use_historical_overlay_schema(root: &Path, schema: &str) {
    let cfg = config(root);
    let mut db = rusqlite::Connection::open(&cfg.overlay_db_path).unwrap();
    let tx = db.transaction().unwrap();
    tx.execute_batch("ALTER TABLE overlay_entries RENAME TO fixture_current_overlay;")
        .unwrap();
    tx.execute_batch(schema).unwrap();
    let columns: Vec<String> = tx
        .prepare("PRAGMA table_info(overlay_entries)")
        .unwrap()
        .query_map([], |row| row.get(1))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let columns = columns.join(",");
    tx.execute_batch(&format!(
        "INSERT INTO overlay_entries({columns}) SELECT {columns} FROM fixture_current_overlay;
         DROP TABLE fixture_current_overlay;"
    ))
    .unwrap();
    // The old table's index name was occupied until the table was dropped.
    tx.execute_batch(schema).unwrap();
    tx.commit().unwrap();
}
#[test]
fn sqlite_and_overlay_files_round_trip_between_go_and_rust() {
    let helper = tempfile::tempdir().unwrap();
    let executable = helper.path().join(if cfg!(windows) {
        "sqlite-fixture.exe"
    } else {
        "sqlite-fixture"
    });
    let build = Command::new("go").current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["build", "-o"]).arg(&executable).arg("./tests/sqlite-fixture").output()
        .expect("SQLite compatibility acceptance requires Go on PATH (or use tests/docker/Dockerfile.linux-fuse)");
    assert!(
        build.status.success(),
        "Go fixture build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );

    let go_created = tempfile::tempdir().unwrap();
    let before = go(&executable, "create", go_created.path());
    assert_eq!(before["generation"], 1);
    assert_eq!(before["overlay"].as_array().unwrap().len(), 5);
    assert_eq!(
        inspect(go_created.path()),
        before,
        "Go-created state must be readable exactly by Rust"
    );
    mutate(go_created.path());
    let after = inspect(go_created.path());
    assert_eq!(after["generation"], 2);
    assert_eq!(
        go(&executable, "inspect", go_created.path()),
        after,
        "Go must reopen Rust mutations without loss"
    );
    assert_eq!(
        inspect(go_created.path()),
        after,
        "Go reopen must preserve Rust state"
    );

    let rust_created = tempfile::tempdir().unwrap();
    create(rust_created.path());
    let before = inspect(rust_created.path());
    assert_eq!(before["generation"], 1);
    assert_eq!(before["overlay"].as_array().unwrap().len(), 5);
    assert_eq!(
        go(&executable, "inspect", rust_created.path()),
        before,
        "Rust-created state must be readable exactly by Go"
    );
    let after = go(&executable, "mutate", rust_created.path());
    assert_eq!(after["generation"], 2);
    assert_eq!(
        inspect(rust_created.path()),
        after,
        "Rust must reopen Go mutations without loss"
    );
    assert_eq!(
        go(&executable, "inspect", rust_created.path()),
        after,
        "Rust reopen must preserve Go state"
    );
    // These are two concrete schema histories, not an assertion that every
    // historical ArtifactFS release is supported. Test each migration owner.
    for schema in [
        include_str!("fixtures/sqlite/overlay-before-ctime.sql"),
        include_str!("fixtures/sqlite/overlay-before-source-mode.sql"),
    ] {
        for rust_upgrades_first in [true, false] {
            let historical = tempfile::tempdir().unwrap();
            let original = go(&executable, "create", historical.path());
            use_historical_overlay_schema(historical.path(), schema);
            let upgraded = if rust_upgrades_first {
                inspect(historical.path())
            } else {
                go(&executable, "inspect", historical.path())
            };
            let mut expected = original;
            if !schema.contains("ctime_unix_ns") {
                for (entry, migrated) in expected["overlay"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .zip(upgraded["overlay"].as_array().unwrap())
                {
                    // This field did not exist in this exact schema; the store
                    // assigns it during migration. Every other value is retained.
                    entry["ctime_ns"] = migrated["ctime_ns"].clone();
                }
            }
            assert_eq!(
                upgraded, expected,
                "historical schema upgrade must retain existing data"
            );
            assert_eq!(inspect(historical.path()), upgraded);
            assert_eq!(go(&executable, "inspect", historical.path()), upgraded);
            let entries = upgraded["overlay"].as_array().unwrap();
            assert_eq!(entries.len(), 5);
            assert!(
                entries
                    .iter()
                    .all(|entry| entry["ctime_ns"].as_i64().unwrap() > 0)
            );
            let tracked = entries
                .iter()
                .find(|entry| entry["path"] == hex(b"tracked"))
                .unwrap();
            assert_eq!(tracked["source_mode"], 0o100755);
            assert_eq!(tracked["content"], hex(b"\x00\xfebase"));
            if rust_upgrades_first {
                mutate(historical.path());
            } else {
                go(&executable, "mutate", historical.path());
            }
            assert_eq!(
                go(&executable, "inspect", historical.path()),
                inspect(historical.path())
            );
        }
    }
}
