use artifact_fs::{
    gitstore::Store,
    hydrator::Service,
    logging::Logger,
    model::{
        self, BaseNode, Error, ErrorKind, GitStore, HydrationTask, Hydrator, NodeType, OpContext,
        PreparedSource, RepoConfig, RepoId, SizeState, SourceRequirement,
    },
};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

struct CountingAllocator;
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static ALLOCATED_BYTES: AtomicUsize = AtomicUsize::new(0);

// SAFETY: all operations are delegated to System with the original layouts and pointers.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        ALLOCATED_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        // SAFETY: delegated unchanged to the system allocator.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: delegated unchanged to the system allocator.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        ALLOCATED_BYTES.fetch_add(new_size, Ordering::Relaxed);
        // SAFETY: delegated unchanged to the system allocator.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

const PAYLOAD: &[u8] = b"small blob payload\n";
const REPO: &str = "hydrator-bench";
type Benchmark = (&'static str, fn(usize));

fn main() {
    if env::var_os("AFS_RUN_BENCH").as_deref() != Some(std::ffi::OsStr::new("1")) {
        eprintln!("Hydrator benchmarks are opt-in; set AFS_RUN_BENCH=1 to run them.");
        return;
    }
    // Cargo forwards its own `--bench` switch to harness-free targets. Treat the
    // first non-option argument as an optional substring filter.
    let filter = env::args().skip(1).find(|arg| !arg.starts_with('-'));
    let iterations = env::var("AFS_BENCH_ITERS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(3);
    let benches: [Benchmark; 6] = [
        ("BenchmarkAsyncHydration", benchmark_async_hydration),
        (
            "BenchmarkAsyncHydrationDuplicateReads",
            benchmark_duplicate_reads,
        ),
        (
            "BenchmarkQueuedDuplicatePrefetch",
            benchmark_queued_duplicate_prefetch,
        ),
        (
            "BenchmarkQueuedCachedPrefetch",
            benchmark_queued_cached_prefetch,
        ),
        ("BenchmarkQueuedPrefetchWorkerRamp", benchmark_worker_ramp),
        (
            "BenchmarkAsyncHydrationGitStore",
            benchmark_gitstore_hydration,
        ),
    ];
    let mut selected = 0;
    for (name, run) in benches {
        if filter.as_ref().is_some_and(|f| !name.contains(f)) {
            continue;
        }
        selected += 1;
        run(iterations);
    }
    assert!(selected > 0, "no hydrator benchmark matched the filter");
}

fn benchmark_async_hydration(iterations: usize) {
    const OBJECTS: usize = 4096;
    let nodes = (0..OBJECTS)
        .map(|i| node(i, &format!("dir/file-{i:04}.txt"), PAYLOAD.len() as i64))
        .collect::<Vec<_>>();
    measure("4096 nodes / 32 callers / 8 workers", iterations, || {
        let temp = tempfile::tempdir().expect("cache tempdir");
        let mut git = FakeGitStore::new(PAYLOAD, Duration::ZERO);
        git.insert_nodes(&nodes);
        let git = Arc::new(git);
        let repo = repo_config(temp.path(), PathBuf::new());
        let service = Service::new(git, logger());
        service.start(8);
        let result = hydrate_nodes(&service, &repo, &nodes, 32);
        service.stop();
        result.expect("hydrate all benchmark nodes");
        Ok((OBJECTS, None))
    });
}

fn benchmark_duplicate_reads(iterations: usize) {
    const OBJECTS: usize = 512;
    const REPEATS: usize = 8;
    let nodes = (0..OBJECTS)
        .flat_map(|i| {
            (0..REPEATS).map(move |r| {
                node(
                    i,
                    &format!("dir/file-{i:04}-{r:02}.txt"),
                    PAYLOAD.len() as i64,
                )
            })
        })
        .collect::<Vec<_>>();
    measure(
        "512 OIDs x 8 paths / 32 callers / 8 workers",
        iterations,
        || {
            let temp = tempfile::tempdir().expect("cache tempdir");
            let mut fake = FakeGitStore::new(PAYLOAD, Duration::from_micros(100));
            fake.insert_nodes(&nodes);
            let git = Arc::new(fake);
            let repo = repo_config(temp.path(), PathBuf::new());
            let service = Service::new(git.clone(), logger());
            service.start(8);
            let result = hydrate_nodes(&service, &repo, &nodes, 32);
            service.stop();
            result.expect("hydrate duplicate reads");
            let fetches = git.fetches.load(Ordering::Relaxed);
            assert_eq!(fetches, OBJECTS, "duplicate paths must singleflight by OID");
            Ok((nodes.len(), Some(format!("fetches/op={fetches}"))))
        },
    );
}

fn benchmark_queued_duplicate_prefetch(iterations: usize) {
    const OBJECTS: usize = 512;
    const REPEATS: usize = 8;
    let tasks = (0..OBJECTS)
        .flat_map(|i| (0..REPEATS).map(move |r| task(i, &format!("dir/file-{i:04}-{r:02}.txt"))))
        .collect::<Vec<_>>();
    measure(
        "queued duplicate prefetch 512 x 8 / 8 workers",
        iterations,
        || {
            let temp = tempfile::tempdir().expect("cache tempdir");
            let fake = FakeGitStore::new(PAYLOAD, Duration::ZERO);
            for item in &tasks {
                fake.blobs
                    .lock()
                    .unwrap()
                    .insert(item.object_oid.clone(), PAYLOAD.to_vec());
            }
            let git = Arc::new(fake);
            let repo = repo_config(temp.path(), PathBuf::new());
            let service = Service::new(git.clone(), logger());
            service.register_repo(repo);
            service.enqueue_batch(tasks.clone());
            let completed = Arc::new(AtomicUsize::new(0));
            let callback_completed = completed.clone();
            service.set_on_hydrated(Arc::new(move |_, _, _| {
                callback_completed.fetch_add(1, Ordering::Relaxed);
            }));
            service.start(8);
            wait_completed(&completed, OBJECTS);
            service.stop();
            let fetches = git.fetches.load(Ordering::Relaxed);
            assert_eq!(fetches, OBJECTS, "queue must collapse duplicate OIDs");
            Ok((tasks.len(), Some(format!("fetches/op={fetches}"))))
        },
    );
}

fn benchmark_queued_cached_prefetch(iterations: usize) {
    const OBJECTS: usize = 512;
    let tasks = (0..OBJECTS)
        .map(|i| task(i, &format!("dir/file-{i:04}.txt")))
        .collect::<Vec<_>>();
    measure("cached prefetch 512 blobs / 8 workers", iterations, || {
        let temp = tempfile::tempdir().expect("cache tempdir");
        let repo = repo_config(temp.path(), PathBuf::new());
        fs::create_dir_all(&repo.blob_cache_dir).expect("create cache");
        let fake = FakeGitStore::new(PAYLOAD, Duration::ZERO);
        for item in &tasks {
            fake.blobs
                .lock()
                .unwrap()
                .insert(item.object_oid.clone(), PAYLOAD.to_vec());
            fs::write(repo.blob_cache_dir.join(&item.object_oid), PAYLOAD)
                .expect("seed verified cache file");
        }
        let git = Arc::new(fake);
        let service = Service::new(git.clone(), logger());
        service.register_repo(repo);
        service.enqueue_batch(tasks.clone());
        let completed = Arc::new(AtomicUsize::new(0));
        let callback_completed = completed.clone();
        service.set_on_hydrated(Arc::new(move |_, _, _| {
            callback_completed.fetch_add(1, Ordering::Relaxed);
        }));
        service.start(8);
        wait_completed(&completed, OBJECTS);
        service.stop();
        let fetches = git.fetches.load(Ordering::Relaxed);
        let verifies = git.verifies.load(Ordering::Relaxed);
        assert_eq!(fetches, 0, "valid cache files must avoid blob fetches");
        assert_eq!(verifies, OBJECTS, "each cache object is verified");
        Ok((
            OBJECTS,
            Some(format!("fetches/op={fetches} verifies/op={verifies}")),
        ))
    });
}

fn benchmark_worker_ramp(iterations: usize) {
    const OBJECTS: usize = 8;
    let tasks = (0..OBJECTS)
        .map(|i| task(i, &format!("dir/file-{i:04}.txt")))
        .collect::<Vec<_>>();
    measure(
        "worker ramp 8 delayed unique tasks / 8 workers",
        iterations,
        || {
            let temp = tempfile::tempdir().expect("cache tempdir");
            let fake = FakeGitStore::new(PAYLOAD, Duration::from_millis(10));
            for item in &tasks {
                fake.blobs
                    .lock()
                    .unwrap()
                    .insert(item.object_oid.clone(), PAYLOAD.to_vec());
            }
            let git = Arc::new(fake);
            let repo = repo_config(temp.path(), PathBuf::new());
            let service = Service::new(git.clone(), logger());
            service.register_repo(repo);
            service.enqueue_batch(tasks.clone());
            let completed = Arc::new(AtomicUsize::new(0));
            let callback_completed = completed.clone();
            service.set_on_hydrated(Arc::new(move |_, _, _| {
                callback_completed.fetch_add(1, Ordering::Relaxed);
            }));
            service.start(8);
            wait_completed(&completed, OBJECTS);
            service.stop();
            let fetches = git.fetches.load(Ordering::Relaxed);
            assert_eq!(fetches, OBJECTS);
            Ok((OBJECTS, Some(format!("fetches/op={fetches}"))))
        },
    );
}

fn benchmark_gitstore_hydration(iterations: usize) {
    const OBJECTS: usize = 2048;
    const WORKERS: usize = 8;
    const CALLERS: usize = 32;
    let temp = tempfile::tempdir().expect("local Git repo tempdir");
    let root = temp.path().join("repo");
    fs::create_dir_all(&root).expect("create repository directory");
    run_git(&root, &["init", "-q"]);
    run_git(&root, &["config", "user.name", "Hydrator Bench"]);
    run_git(
        &root,
        &["config", "user.email", "hydrator-bench@example.invalid"],
    );
    for i in 0..OBJECTS {
        let dir = root.join(format!("dir-{:02}", i % 16));
        fs::create_dir_all(&dir).expect("create deterministic blob directory");
        fs::write(
            dir.join(format!("file-{i:04}.txt")),
            format!("blob payload {i:04}\n"),
        )
        .expect("write deterministic blob");
    }
    run_git(&root, &["add", "."]);
    run_git(&root, &["commit", "-qm", "add benchmark blobs"]);
    let git_dir = root.join(".git");
    let repo = repo_config(temp.path(), git_dir);
    let git = Arc::new(Store::new(logger()));
    git.set_batch_pool_size(WORKERS as i64);
    let ctx = OpContext::background();
    let (head, _) = git.resolve_head(&ctx, &repo).expect("resolve local HEAD");
    let nodes = git
        .build_tree_index(&ctx, &repo, &head)
        .expect("build local Git tree index")
        .into_iter()
        .filter(|n| n.node_type == NodeType::File && !n.object_oid.is_empty())
        .collect::<Vec<_>>();
    assert_eq!(
        nodes.len(),
        OBJECTS,
        "Git index must yield 2048 file targets"
    );
    measure(
        "local GitStore 2048 blobs / 32 callers / 8 workers",
        iterations,
        || {
            let cache = tempfile::tempdir().expect("fresh hydration cache");
            let repo = repo_config(cache.path(), repo.git_dir.clone());
            let service = Service::new(git.clone(), logger());
            service.start(WORKERS);
            let result = hydrate_nodes(&service, &repo, &nodes, CALLERS);
            service.stop();
            result.expect("hydrate local Git blobs");
            Ok((OBJECTS, None))
        },
    );
    git.close();
}

fn measure(
    name: &str,
    iterations: usize,
    mut run: impl FnMut() -> Result<(usize, Option<String>), String>,
) {
    let mut elapsed = Duration::ZERO;
    let mut allocations = 0usize;
    let mut allocated_bytes = 0usize;
    let mut last_metric = None;
    let mut operations = 0usize;
    for _ in 0..iterations {
        let alloc_before = ALLOCATIONS.load(Ordering::Relaxed);
        let bytes_before = ALLOCATED_BYTES.load(Ordering::Relaxed);
        let start = Instant::now();
        let (ops, metric) = run().unwrap_or_else(|e| panic!("{name}: {e}"));
        elapsed += start.elapsed();
        allocations += ALLOCATIONS.load(Ordering::Relaxed) - alloc_before;
        allocated_bytes += ALLOCATED_BYTES.load(Ordering::Relaxed) - bytes_before;
        operations += ops;
        last_metric = metric.or(last_metric);
    }
    let seconds = elapsed.as_secs_f64();
    let rate = operations as f64 / seconds.max(f64::MIN_POSITIVE);
    println!(
        "{name}: iterations={iterations} elapsed={:.3}s throughput={rate:.1} jobs/s allocations/op={} allocated_bytes/op={}{}",
        seconds,
        allocations / iterations,
        allocated_bytes / iterations,
        last_metric.map(|m| format!(" {m}")).unwrap_or_default()
    );
}

fn hydrate_nodes(
    service: &Service,
    repo: &RepoConfig,
    nodes: &[BaseNode],
    callers: usize,
) -> Result<(), String> {
    let next = AtomicUsize::new(0);
    let failure = Mutex::new(None::<String>);
    thread::scope(|scope| {
        let mut joins = Vec::with_capacity(callers);
        for _ in 0..callers {
            joins.push(scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(node) = nodes.get(index) else { break };
                    if let Err(error) =
                        service.ensure_hydrated(&OpContext::background(), repo, node)
                    {
                        *failure.lock().unwrap() = Some(error.to_string());
                        break;
                    }
                }
            }));
        }
        for join in joins {
            if join.join().is_err() {
                *failure.lock().unwrap() = Some("hydration caller panicked".into());
            }
        }
    });
    failure.lock().unwrap().clone().map_or(Ok(()), Err)
}

fn wait_completed(completed: &AtomicUsize, target: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while completed.load(Ordering::Acquire) < target && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        completed.load(Ordering::Acquire),
        target,
        "hydrator did not finish queued benchmark tasks"
    );
}

fn node(i: usize, path: &str, size: i64) -> BaseNode {
    BaseNode {
        repo_id: RepoId(REPO.into()),
        path: model::clean_path(path.as_bytes()),
        node_type: NodeType::File,
        mode: 0o100644,
        object_oid: format!("{i:040x}"),
        size_state: SizeState::Known,
        size_bytes: size,
    }
}

fn task(i: usize, path: &str) -> HydrationTask {
    HydrationTask {
        repo_id: RepoId(REPO.into()),
        path: model::clean_path(path.as_bytes()),
        object_oid: format!("{i:040x}"),
        size_state: SizeState::Unknown,
        size_bytes: 0,
        priority: 10,
        reason: "benchmark prefetch".into(),
        enqueued_at: SystemTime::now(),
    }
}

fn repo_config(root: &Path, git_dir: PathBuf) -> RepoConfig {
    RepoConfig {
        id: RepoId(REPO.into()),
        name: REPO.into(),
        mount_root: PathBuf::new(),
        mount_path: PathBuf::new(),
        remote_url: String::new(),
        remote_url_redacted: String::new(),
        branch: "main".into(),
        refresh_interval: Duration::from_secs(1),
        git_dir,
        overlay_dir: PathBuf::new(),
        blob_cache_dir: root.join("cache"),
        meta_db_path: PathBuf::new(),
        overlay_db_path: PathBuf::new(),
        enabled: true,
        prepared_git_dir: true,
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
    }
}

fn logger() -> Logger {
    Logger::new(Box::new(std::io::sink()))
}

fn run_git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("start local Git {:?}: {e}", args));
    assert!(
        output.status.success(),
        "local Git {:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

struct FakeGitStore {
    payload: Vec<u8>,
    delay: Duration,
    blobs: Mutex<std::collections::HashMap<String, Vec<u8>>>,
    fetches: AtomicUsize,
    verifies: AtomicUsize,
}
impl FakeGitStore {
    fn new(payload: &[u8], delay: Duration) -> Self {
        Self {
            payload: payload.to_vec(),
            delay,
            blobs: Mutex::new(std::collections::HashMap::new()),
            fetches: AtomicUsize::new(0),
            verifies: AtomicUsize::new(0),
        }
    }
    fn insert_nodes(&mut self, nodes: &[BaseNode]) {
        let blobs = self.blobs.get_mut().unwrap();
        for n in nodes {
            blobs.insert(n.object_oid.clone(), self.payload.clone());
        }
    }
    fn unsupported<T>(&self, operation: &str) -> Result<T, Error> {
        Err(Error::new(
            ErrorKind::Other,
            format!("synthetic benchmark GitStore does not support {operation}"),
        ))
    }
    fn blob(&self, oid: &str) -> Result<Vec<u8>, Error> {
        self.blobs
            .lock()
            .unwrap()
            .get(oid)
            .cloned()
            .ok_or_else(|| Error::new(ErrorKind::Other, format!("unknown benchmark OID {oid}")))
    }
}

impl GitStore for FakeGitStore {
    fn clone_blobless(&self, _: &OpContext, _: &RepoConfig) -> Result<(), Error> {
        self.unsupported("clone_blobless")
    }
    fn clone_blobless_noninteractive(&self, _: &OpContext, _: &RepoConfig) -> Result<(), Error> {
        self.unsupported("clone_blobless_noninteractive")
    }
    fn prepare_source(
        &self,
        _: &OpContext,
        _: &RepoConfig,
        _: &SourceRequirement,
    ) -> Result<PreparedSource, Error> {
        self.unsupported("prepare_source")
    }
    fn fetch(&self, _: &OpContext, _: &RepoConfig) -> Result<(), Error> {
        self.unsupported("fetch")
    }
    fn fetch_ref_noninteractive(
        &self,
        _: &OpContext,
        _: &RepoConfig,
        _: &str,
    ) -> Result<(), Error> {
        self.unsupported("fetch_ref_noninteractive")
    }
    fn resolve_head(&self, _: &OpContext, _: &RepoConfig) -> Result<(String, String), Error> {
        self.unsupported("resolve_head")
    }
    fn build_tree_index(
        &self,
        _: &OpContext,
        _: &RepoConfig,
        _: &str,
    ) -> Result<Vec<BaseNode>, Error> {
        self.unsupported("build_tree_index")
    }
    fn blob_to_cache(
        &self,
        ctx: &OpContext,
        _: &RepoConfig,
        oid: &str,
        path: &Path,
    ) -> Result<i64, Error> {
        ctx.check()?;
        self.fetches.fetch_add(1, Ordering::Relaxed);
        if !self.delay.is_zero() {
            thread::sleep(self.delay);
        }
        let payload = self.blob(oid)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, &payload)?;
        Ok(payload.len() as i64)
    }
    fn read_blob(
        &self,
        ctx: &OpContext,
        _: &RepoConfig,
        oid: &str,
        max: i64,
    ) -> Result<Vec<u8>, Error> {
        ctx.check()?;
        let bytes = self.blob(oid)?;
        if bytes.len() as i64 > max {
            return Err(Error::blob_too_large());
        }
        Ok(bytes)
    }
    fn compute_ahead_behind(
        &self,
        _: &OpContext,
        _: &RepoConfig,
    ) -> Result<(isize, isize, bool), Error> {
        self.unsupported("compute_ahead_behind")
    }
    fn commit_timestamp(&self, _: &OpContext, _: &RepoConfig, _: &str) -> Result<i64, Error> {
        self.unsupported("commit_timestamp")
    }
    fn read_tree_head(&self, _: &OpContext, _: &RepoConfig) -> Result<(), Error> {
        self.unsupported("read_tree_head")
    }
    fn prepare_fetched_branch(&self, _: &OpContext, _: &RepoConfig, _: &str) -> Result<(), Error> {
        self.unsupported("prepare_fetched_branch")
    }
    fn validate_prepared_git_dir(&self, _: &OpContext, _: &RepoConfig) -> Result<(), Error> {
        self.unsupported("validate_prepared_git_dir")
    }
    fn verify_blob(
        &self,
        ctx: &OpContext,
        _: &RepoConfig,
        oid: &str,
        path: &Path,
    ) -> Result<bool, Error> {
        ctx.check()?;
        self.verifies.fetch_add(1, Ordering::Relaxed);
        Ok(fs::read(path)? == self.blob(oid)?)
    }
}
