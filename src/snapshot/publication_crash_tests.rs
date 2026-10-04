//! Process-death acceptance at real snapshot transaction publication boundaries.
use super::*;
use std::{
    fs,
    os::unix::process::ExitStatusExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const TEST_NAME: &str =
    "snapshot::publication_crash_tests::reliability_snapshot_publication_crash_is_atomic";

fn nodes(revision: u8) -> Vec<BaseNode> {
    let unique = match revision {
        1 => b"old-only".as_slice(),
        2 => b"new-only",
        _ => b"retry-only",
    };
    [b"common".as_slice(), unique, b"tree", b"tree/raw-\xff"]
        .into_iter()
        .enumerate()
        .map(|(index, path)| BaseNode {
            repo_id: Default::default(),
            path: model::clean_path(path),
            node_type: if path == b"tree" {
                NodeType::Dir
            } else {
                NodeType::File
            },
            mode: if path == b"tree" {
                0o040755
            } else if revision == 1 {
                0o100644
            } else {
                0o100755
            },
            object_oid: format!("{revision:02x}{index:038x}"),
            size_state: if index == 1 {
                SizeState::Unknown
            } else {
                SizeState::Known
            },
            size_bytes: if index == 1 || path == b"tree" {
                0
            } else {
                i64::from(revision) * 100 + index as i64
            },
        })
        .collect()
}

fn assert_generation(store: &Store, generation: i64, expected: &[BaseNode]) {
    let ctx = OpContext::background();
    let mut actual = store
        .list_children(generation, &model::clean_path(b"."))
        .unwrap();
    actual.extend(
        store
            .list_children(generation, &model::clean_path(b"tree"))
            .unwrap(),
    );
    let mut expected = expected.to_vec();
    actual.sort_by(|left, right| left.path.as_bytes().cmp(right.path.as_bytes()));
    expected.sort_by(|left, right| left.path.as_bytes().cmp(right.path.as_bytes()));
    assert_eq!(
        actual, expected,
        "whole node set of generation {generation}"
    );
    for node in &expected {
        assert_eq!(
            store
                .lookup_node(&ctx, generation, &node.path)
                .unwrap()
                .as_ref(),
            Some(node)
        );
    }
    for revision in 1..=3 {
        for node in nodes(revision) {
            if !expected.iter().any(|expected| expected.path == node.path) {
                assert!(
                    store
                        .lookup_node(&ctx, generation, &node.path)
                        .unwrap()
                        .is_none()
                );
            }
        }
    }
}

fn assert_state(store: &Store, generation: i64, head: &str, reference: &str) {
    let ctx = OpContext::background();
    assert_eq!(store.current_generation(&ctx).unwrap(), generation);
    assert_eq!(
        store.read_state(&ctx).unwrap(),
        (head.into(), reference.into(), generation)
    );
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn fixture(phase: &str) -> (PathBuf, Option<tempfile::TempDir>) {
    let mut builder = tempfile::Builder::new();
    let prefix = format!("snapshot-publication-{phase}-");
    builder.prefix(&prefix);
    if let Some(artifacts) = std::env::var_os("AFS_TEST_ARTIFACT_DIR") {
        fs::create_dir_all(&artifacts).unwrap();
        let root = builder.tempdir_in(artifacts).unwrap().keep();
        eprintln!("retained snapshot fixture: {}", root.display());
        (root, None)
    } else {
        let root = builder.tempdir().unwrap();
        (root.path().to_path_buf(), Some(root))
    }
}

#[test]
#[ignore = "explicit SIGKILL snapshot publication acceptance; run the reliability gate"]
fn reliability_snapshot_publication_crash_is_atomic() {
    if let Some(root) = std::env::var_os("AFS_SNAPSHOT_CRASH_ROOT") {
        let phase = std::env::var("AFS_SNAPSHOT_CRASH_PHASE").unwrap();
        let checkpoint = match phase.as_str() {
            "before" => PublicationPoint::BeforeCommit,
            "after" => PublicationPoint::AfterCommit,
            _ => panic!("unknown snapshot publication phase"),
        };
        let mut store = Store::open(
            &OpContext::background(),
            &Path::new(&root).join("snapshot.db"),
        )
        .unwrap();
        let ready = Path::new(&root).join("ready");
        store.publication_hook = Some(Arc::new(move |point| {
            if point == checkpoint {
                let pending = ready.with_extension("pending");
                fs::write(&pending, phase.as_bytes()).unwrap();
                fs::rename(pending, &ready).unwrap();
                loop {
                    thread::park();
                }
            }
        }));
        store
            .publish_generation(
                &OpContext::background(),
                &"b".repeat(40),
                "refs/tags/candidate",
                &nodes(2),
            )
            .unwrap();
        panic!("snapshot publication hook was not reached");
    }

    let started = Instant::now();
    for phase in ["before", "after"] {
        let (root, _cleanup) = fixture(phase);
        let database = root.join("snapshot.db");
        let ctx = OpContext::background();
        let old_head = "a".repeat(40);
        let new_head = "b".repeat(40);
        let store = Store::open(&ctx, &database).unwrap();
        assert_eq!(
            store
                .publish_generation(&ctx, &old_head, "refs/heads/original", &nodes(1))
                .unwrap(),
            1
        );
        drop(store);

        let mut child = ChildGuard(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST_NAME, "--ignored", "--nocapture"])
                .env("AFS_SNAPSHOT_CRASH_ROOT", &root)
                .env("AFS_SNAPSHOT_CRASH_PHASE", phase)
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()
                .unwrap(),
        );
        let ready = root.join("ready");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "child never acknowledged {phase}-commit checkpoint"
            );
            assert!(
                child.0.try_wait().unwrap().is_none(),
                "child exited before snapshot crash checkpoint"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(fs::read(&ready).unwrap(), phase.as_bytes());
        child.0.kill().unwrap();
        let status = child.0.wait().unwrap();
        assert_eq!(
            status.signal(),
            Some(libc::SIGKILL),
            "child must terminate abruptly, without Drop/rollback cleanup"
        );

        let (expected_generation, expected_head, expected_ref) = if phase == "before" {
            (1, old_head.as_str(), "refs/heads/original")
        } else {
            (2, new_head.as_str(), "refs/tags/candidate")
        };
        let expected_candidate = if phase == "before" {
            Vec::new()
        } else {
            nodes(2)
        };
        for _ in 0..2 {
            let reopened = Store::open(&ctx, &database).unwrap();
            assert_state(&reopened, expected_generation, expected_head, expected_ref);
            assert_generation(&reopened, 1, &nodes(1));
            assert_generation(&reopened, 2, &expected_candidate);
            let integrity: String = reopened
                .db
                .get()
                .unwrap()
                .query_row("PRAGMA integrity_check", [], |row| row.get(0))
                .unwrap();
            assert_eq!(integrity, "ok");
        }
        eprintln!(
            "phase={phase} signal=SIGKILL recovered_generation={expected_generation}; two consistent reopens"
        );
        let reopened = Store::open(&ctx, &database).unwrap();
        let retry_head = "c".repeat(40);
        let retry_generation = reopened
            .publish_generation(&ctx, &retry_head, "refs/heads/retry", &nodes(3))
            .unwrap();
        assert_eq!(retry_generation, expected_generation + 1);
        drop(reopened);
        let final_open = Store::open(&ctx, &database).unwrap();
        assert_state(
            &final_open,
            retry_generation,
            &retry_head,
            "refs/heads/retry",
        );
        assert_generation(&final_open, retry_generation, &nodes(3));
        assert_generation(&final_open, 1, &nodes(1));
        if phase == "after" {
            assert_generation(&final_open, 2, &nodes(2));
        }
        assert!(
            started.elapsed() < Duration::from_secs(40),
            "snapshot crash acceptance exceeded parent budget"
        );
    }
}
