use artifact_fs::{
    gitstore::Store,
    logging::Logger,
    model::{GitStore, OpContext, RepoConfig, RepoId},
};
use std::{fs, path::PathBuf, process::Command, time::Duration};

fn main() {
    const OBJECTS: usize = 4096;
    const DIRECTORIES: usize = 16;
    let temp = tempfile::tempdir().expect("benchmark tempdir");
    let root = temp.path().join("repo");
    fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["config", "user.name", "ArtifactFS Benchmark"]);
    git(
        &root,
        &["config", "user.email", "benchmark@example.invalid"],
    );
    for i in 0..OBJECTS {
        let directory = root.join(format!("dir-{:02}", i % DIRECTORIES));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(format!("file-{i:04}.txt"));
        fs::write(path, format!("blob payload {i:04}\n")).unwrap();
    }
    git(&root, &["add", "."]);
    git(&root, &["commit", "-qm", "synthetic benchmark"]);
    let repo = RepoConfig {
        id: RepoId("benchmark".into()),
        name: "benchmark".into(),
        mount_root: PathBuf::new(),
        mount_path: PathBuf::new(),
        remote_url: String::new(),
        remote_url_redacted: String::new(),
        branch: "main".into(),
        refresh_interval: Duration::from_secs(1),
        git_dir: root.join(".git"),
        overlay_dir: PathBuf::new(),
        blob_cache_dir: PathBuf::new(),
        meta_db_path: PathBuf::new(),
        overlay_db_path: PathBuf::new(),
        enabled: true,
        prepared_git_dir: false,
        fetch_ref: String::new(),
        prepare_state: String::new(),
        prepare_error: String::new(),
        required_commit: String::new(),
        history_depth: 0,
        remote_refresh_disabled: false,
        acquired_ref: String::new(),
        acquired_commit: String::new(),
        acquired_at: None,
        config_version: String::new(),
    };
    let store = Store::new(Logger::new(Box::new(std::io::sink())));
    let ctx = OpContext::background();
    let head = String::from_utf8(git(&root, &["rev-parse", "HEAD"])).unwrap();
    let iterations = std::env::var("AFS_GITSTORE_BENCH_ITERATIONS")
        .unwrap_or_else(|_| "10".into())
        .parse::<usize>()
        .expect("AFS_GITSTORE_BENCH_ITERATIONS must be a positive integer");
    assert!(iterations > 0, "benchmark iterations must be positive");

    let expected_nodes = OBJECTS + DIRECTORIES + 1;
    let start = std::time::Instant::now();
    for _ in 0..iterations {
        let nodes = store
            .build_tree_index(&ctx, &repo, head.trim())
            .expect("build tree index");
        assert_eq!(nodes.len(), expected_nodes, "unexpected tree node count");
        std::hint::black_box(nodes);
    }
    let elapsed = start.elapsed();
    store.close();
    println!(
        "BuildTreeIndexSynthetic: objects={OBJECTS} directories={DIRECTORIES} nodes={expected_nodes} iterations={iterations} elapsed={elapsed:?} ns/op={}",
        elapsed.as_nanos() / iterations as u128
    );
}

fn git(root: &std::path::Path, args: &[&str]) -> Vec<u8> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .expect("run benchmark Git");
    assert!(
        output.status.success(),
        "git {:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}
