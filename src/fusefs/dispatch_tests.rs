//! Explicitly supervised fault tests. Each client is a separate process so a
//! blocked syscall cannot prevent the controller from releasing its barriers.
//! Run each `reliability_*` test with --exact --ignored and an outer watchdog.

use super::*;
use crate::{
    gitstore::Store as GitStore,
    hydrator::Service as HydratorService,
    logging::Logger,
    model::{BaseNode, GitStore as _, HydrationTask, Hydrator, RepoId, SnapshotStore},
    overlay, snapshot,
    test_support::git_fixture::GitFixture,
};
use std::{
    fs::{self, File},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Condvar,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Instant,
};

const CLIENTS: usize = 32;
const DEADLINE: Duration = Duration::from_secs(2);
const CLEANUP_DEADLINE: Duration = Duration::from_secs(5);
const CONTENTS: &[u8] = b"dispatch contents\n";
const CLIENT_TEST: &str = "fusefs::adapter::dispatch_tests::dispatch_client_process_helper";

#[derive(Clone, Copy, PartialEq, Eq)]
enum BarrierState {
    Blocked,
    Released,
    Stopped,
}

struct BlockingHydrator {
    inner: Arc<HydratorService>,
    state: Mutex<BarrierState>,
    changed: Condvar,
    entered: mpsc::Sender<model::RepoPath>,
    cancelled: AtomicUsize,
}

impl BlockingHydrator {
    fn wait(&self, ctx: &OpContext, node: &BaseNode) -> Result<(), Error> {
        if !node.path.as_bytes().starts_with(b"slow-") {
            return Ok(());
        }
        let mut state = self.state.lock().unwrap();
        if *state == BarrierState::Blocked {
            self.entered.send(node.path.clone()).unwrap();
        }
        loop {
            if let Err(error) = ctx.check() {
                self.cancelled.fetch_add(1, Ordering::AcqRel);
                return Err(error);
            }
            match *state {
                BarrierState::Released => return Ok(()),
                BarrierState::Stopped => return Err(Error::stopped()),
                BarrierState::Blocked => {
                    state = self
                        .changed
                        .wait_timeout(state, Duration::from_millis(10))
                        .unwrap()
                        .0;
                }
            }
        }
    }
    fn set(&self, state: BarrierState) {
        *self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = state;
        self.changed.notify_all();
    }
}

impl Hydrator for BlockingHydrator {
    fn enqueue(&self, task: HydrationTask) {
        self.inner.enqueue(task);
    }
    fn enqueue_batch(&self, tasks: Vec<HydrationTask>) {
        self.inner.enqueue_batch(tasks);
    }
    fn ensure_hydrated(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        node: &BaseNode,
    ) -> Result<(PathBuf, i64), Error> {
        self.wait(ctx, node)?;
        self.inner.ensure_hydrated(ctx, repo, node)
    }
    fn open_hydrated(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        node: &BaseNode,
    ) -> Result<(File, i64), Error> {
        self.wait(ctx, node)?;
        self.inner.open_hydrated(ctx, repo, node)
    }
    fn read_blob(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        node: &BaseNode,
        limit: i64,
    ) -> Result<Vec<u8>, Error> {
        self.wait(ctx, node)?;
        self.inner.read_blob(ctx, repo, node, limit)
    }
    fn queue_depth(&self, id: &RepoId) -> isize {
        self.inner.queue_depth(id)
    }
}

struct Client {
    child: Child,
    entered: PathBuf,
    resume: PathBuf,
    result: PathBuf,
}
impl Client {
    fn outcome(&self, timeout: Duration) -> Option<serde_json::Value> {
        wait_until(timeout, || self.result.exists())
            .then(|| serde_json::from_slice(&fs::read(&self.result).unwrap()).unwrap())
    }
    fn resume(&self) {
        fs::write(&self.resume, []).unwrap();
    }
    fn kernel_waits(&self) -> Vec<String> {
        let Ok(tasks) = fs::read_dir(format!("/proc/{}/task", self.child.id())) else {
            return Vec::new();
        };
        tasks
            .filter_map(Result::ok)
            .filter_map(|task| fs::read_to_string(task.path().join("wchan")).ok())
            .collect()
    }
    fn waiting_in_fuse(&self) -> bool {
        self.kernel_waits()
            .iter()
            .any(|name| name.contains("fuse") || name.contains("request_wait_answer"))
    }
    fn reap_until(&mut self, deadline: Instant) -> std::io::Result<bool> {
        loop {
            if self.child.try_wait()?.is_some() {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

struct MountedFixture {
    root: Option<tempfile::TempDir>,
    _source: GitFixture,
    repo: RepoConfig,
    gate: Arc<ReadyGate>,
    hydrator: Arc<BlockingHydrator>,
    entered: mpsc::Receiver<model::RepoPath>,
    git: Arc<GitStore>,
    session: Arc<MountedSession>,
    clients: Vec<Client>,
    cleaned: bool,
}
impl MountedFixture {
    fn new(ready: bool, blocked: bool) -> Self {
        let source = GitFixture::new();
        source.write("fast.txt", CONTENTS);
        for index in 0..CLIENTS {
            source.write(format!("slow-{index}.txt"), CONTENTS);
        }
        source.commit_all("bounded dispatch fixtures");
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("mnt");
        fs::create_dir(&mount).unwrap();
        let repo = super::mounted_tests::test_repo(root.path(), &source.git_dir, &mount);
        let ctx = OpContext::background();
        let logger = Logger::new(Box::new(std::io::sink()));
        let git = Arc::new(GitStore::new(logger.clone()));
        let (head, reference) = git.resolve_head(&ctx, &repo).unwrap();
        let mut nodes = git.build_tree_index(&ctx, &repo, &head).unwrap();
        for node in &mut nodes {
            if node.node_type == model::NodeType::File {
                node.size_state = model::SizeState::Known;
                node.size_bytes = CONTENTS.len() as i64;
            }
        }
        let snapshot = Arc::new(snapshot::Store::open(&ctx, &repo.meta_db_path).unwrap());
        let generation = snapshot
            .publish_generation(&ctx, &head, &reference, &nodes)
            .unwrap();
        let overlay = Arc::new(overlay::Store::open(&ctx, &repo).unwrap());
        let inner = Arc::new(HydratorService::new(git.clone(), logger));
        inner.register_repo(repo.clone());
        inner.start(1);
        let (entered_tx, entered_rx) = mpsc::channel();
        let hydrator = Arc::new(BlockingHydrator {
            inner,
            state: Mutex::new(if blocked {
                BarrierState::Blocked
            } else {
                BarrierState::Released
            }),
            changed: Condvar::new(),
            entered: entered_tx,
            cancelled: AtomicUsize::new(0),
        });
        let resolver = Arc::new(Resolver::new(snapshot, overlay.clone(), generation, 0));
        let engine = Arc::new(Engine::new(
            resolver.clone(),
            repo.clone(),
            overlay,
            hydrator.clone(),
        ));
        let gate = Arc::new(ReadyGate::new(ready));
        let session = Arc::new(
            mount_repo_with_gate(repo.clone(), resolver, engine, gate.clone())
                .expect("real Linux FUSE mount is required"),
        );
        Self {
            root: Some(root),
            _source: source,
            repo,
            gate,
            hydrator,
            entered: entered_rx,
            git,
            session,
            clients: Vec::new(),
            cleaned: false,
        }
    }
    fn client(&mut self, operation: &str, name: &str) -> usize {
        let id = self.clients.len();
        let control = self
            .root
            .as_ref()
            .unwrap()
            .path()
            .join(format!("client-{id}"));
        fs::create_dir(&control).unwrap();
        let entered = control.join("entered");
        let resume = control.join("resume");
        let result = control.join("result.json");
        let specification = serde_json::json!({
            "operation": operation, "path": self.repo.mount_path.join(name),
            "entered": entered, "resume": resume, "result": result,
        });
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CLIENT_TEST, "--ignored", "--nocapture"])
            .env("AFS_DISPATCH_TEST_CLIENT", specification.to_string())
            .stdout(Stdio::null())
            .stderr(File::create(control.join("stderr.log")).unwrap())
            .spawn()
            .unwrap();
        self.clients.push(Client {
            child,
            entered,
            resume,
            result,
        });
        assert!(
            wait_until(DEADLINE, || self.clients[id].entered.exists()),
            "client {id} did not acknowledge entry"
        );
        id
    }
    fn offer_read_requests(&mut self) -> Vec<usize> {
        let clients = (0..CLIENTS)
            .map(|index| self.client("read", &format!("slow-{index}.txt")))
            .collect::<Vec<_>>();
        assert!(
            wait_until(DEADLINE, || clients
                .iter()
                .all(|&index| self.clients[index].waiting_in_fuse())),
            "offered {CLIENTS} reads but could not confirm every client in a kernel FUSE wait: {:?}",
            clients
                .iter()
                .map(|&index| (
                    self.clients[index].child.id(),
                    self.clients[index].kernel_waits()
                ))
                .collect::<Vec<_>>()
        );
        clients
    }
    fn fail_readiness(&self) {
        self.gate.mark_failed(Some(Error::stopped()));
    }
    fn all_failed(&self, clients: &[usize]) -> bool {
        let deadline = Instant::now() + CLEANUP_DEADLINE;
        clients.iter().all(|&index| {
            self.clients[index]
                .outcome(deadline.saturating_duration_since(Instant::now()))
                .is_some_and(|result| result["ok"] == false)
        })
    }
    fn begin_unmount(&self) -> mpsc::Receiver<Result<(), Error>> {
        self.try_begin_unmount()
            .expect("start bounded unmount operation")
    }
    fn try_begin_unmount(&self) -> std::io::Result<mpsc::Receiver<Result<(), Error>>> {
        let session = self.session.clone();
        let (sent, received) = mpsc::channel();
        thread::Builder::new()
            .name("fault-unmount".into())
            .spawn(move || {
                let _ = sent.send(session.unmount());
            })?;
        Ok(received)
    }
    fn is_mounted(&self) -> bool {
        self.mount_present().expect("inspect this fixture's mount")
    }
    fn mount_present(&self) -> std::io::Result<bool> {
        Ok(fs::read_to_string("/proc/self/mountinfo")?
            .lines()
            .any(|line| line.split_whitespace().nth(4) == self.repo.mount_path.to_str()))
    }
    fn cleanup(&mut self) -> Vec<String> {
        if self.cleaned {
            return Vec::new();
        }
        self.cleaned = true;
        let mut issues = Vec::new();
        self.hydrator.set(BarrierState::Stopped);
        self.fail_readiness();
        for client in &self.clients {
            let _ = fs::write(&client.resume, []);
        }
        // One deadline covers all clients; a failed client cannot prevent the
        // mount cleanup below or multiply the cleanup duration by CLIENTS.
        let deadline = Instant::now() + CLEANUP_DEADLINE;
        let mut survivors = Vec::new();
        for (index, client) in self.clients.iter_mut().enumerate() {
            match client.reap_until(deadline) {
                Ok(true) => {}
                Ok(false) => survivors.push(index),
                Err(error) => {
                    issues.push(format!("client {} reap failed: {error}", client.child.id()));
                    survivors.push(index);
                }
            }
        }
        for &index in &survivors {
            let _ = self.clients[index].child.kill();
        }
        let unmounted = match self.try_begin_unmount() {
            Ok(cleanup) => matches!(cleanup.recv_timeout(CLEANUP_DEADLINE), Ok(Ok(()))),
            Err(error) => {
                issues.push(format!("could not start unmount cleanup: {error}"));
                false
            }
        };
        if !unmounted || !matches!(self.mount_present(), Ok(false)) {
            match std::ffi::CString::new(self.repo.mount_path.as_os_str().as_bytes()) {
                Ok(path) => unsafe {
                    libc::umount2(path.as_ptr(), libc::MNT_DETACH);
                },
                Err(error) => issues.push(format!("mount path could not be detached: {error}")),
            }
        }
        let deadline = Instant::now() + CLEANUP_DEADLINE;
        for index in survivors {
            let client = &mut self.clients[index];
            match client.reap_until(deadline) {
                Ok(true) => {}
                outcome => issues.push(format!(
                    "surviving client pid={} after mount detach: {outcome:?}",
                    client.child.id()
                )),
            }
        }
        match self.mount_present() {
            Ok(false) => {}
            outcome => issues.push(format!(
                "mount cleanup not confirmed for {}: {outcome:?}",
                self.repo.mount_path.display()
            )),
        }
        if !issues.is_empty() {
            if let Some(root) = self.root.take() {
                let _ = root.keep();
            }
        }
        self.hydrator.inner.stop();
        self.git.close();
        issues
    }
    fn assert_cleanup(&mut self) {
        let issues = self.cleanup();
        assert!(
            issues.is_empty(),
            "fault fixture cleanup failed: {issues:?}"
        );
    }
}
impl Drop for MountedFixture {
    fn drop(&mut self) {
        use std::io::Write;
        for issue in self.cleanup() {
            let _ = writeln!(std::io::stderr(), "DISPATCH_CLEANUP_FAILURE: {issue}");
        }
    }
}

fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "internal subprocess helper; run only with AFS_DISPATCH_TEST_CLIENT"]
fn dispatch_client_process_helper() {
    let spec: serde_json::Value = serde_json::from_str(
        &std::env::var("AFS_DISPATCH_TEST_CLIENT").expect("helper requires a client specification"),
    )
    .unwrap();
    let path = PathBuf::from(spec["path"].as_str().unwrap());
    let entered = spec["entered"].as_str().unwrap();
    let operation = spec["operation"].as_str().unwrap();
    let result = if operation == "hold" {
        let file = File::open(path);
        fs::write(entered, []).unwrap();
        file.map(|file| {
            assert!(wait_until(Duration::from_secs(20), || Path::new(
                spec["resume"].as_str().unwrap()
            )
            .exists()));
            drop(file);
        })
    } else {
        fs::write(entered, []).unwrap();
        match operation {
            "read" => fs::read(path).map(|bytes| assert_eq!(bytes, CONTENTS)),
            "metadata" => fs::metadata(path).map(|_| ()),
            other => panic!("unknown client operation: {other}"),
        }
    };
    let result = serde_json::json!({"ok": result.is_ok(), "errno": result.err().and_then(|error| error.raw_os_error())});
    let output = PathBuf::from(spec["result"].as_str().unwrap());
    let staging = output.with_extension("tmp");
    fs::write(&staging, result.to_string()).unwrap();
    fs::rename(staging, output).unwrap();
}

#[test]
#[ignore = "requires supervised fault runner; blocked readiness currently starves dispatch"]
fn reliability_closed_readiness_preserves_root_metadata_progress() {
    let mut fixture = MountedFixture::new(false, false);
    let blocked = fixture.offer_read_requests();
    assert!(
        wait_until(DEADLINE, || fixture.gate.waiting_count() > 0),
        "no actual FUSE callback entered the readiness gate"
    );
    assert!(
        blocked
            .iter()
            .all(|&index| fixture.clients[index].outcome(Duration::ZERO).is_none())
    );
    thread::sleep(ATTR_TTL + Duration::from_millis(100));
    let root = fixture.client("metadata", ".");
    let metadata = fixture.clients[root].outcome(DEADLINE);
    fixture.fail_readiness();
    let stopped = fixture.all_failed(&blocked);
    fixture.gate.mark_ready();
    let retry = fixture.client("read", "fast.txt");
    assert_eq!(
        fixture.clients[retry].outcome(DEADLINE).unwrap()["ok"],
        true,
        "readiness retry must recover"
    );
    assert!(stopped, "mark_failed must release every queued client");
    fixture.assert_cleanup();
    assert!(
        metadata.is_some_and(|result| result["ok"] == true),
        "root GETATTR starved with {CLIENTS} confirmed kernel-pending reads and at least one callback inside readiness"
    );
}

#[test]
#[ignore = "requires supervised fault runner; synchronous hydration currently starves dispatch"]
fn reliability_blocked_hydration_preserves_metadata_and_release_progress() {
    let mut fixture = MountedFixture::new(true, true);
    let held = fixture.client("hold", "fast.txt");
    let releases_before = fixture.session.release_count.load(Ordering::Acquire);
    let blocked = fixture.offer_read_requests();
    fixture
        .entered
        .recv_timeout(DEADLINE)
        .expect("hydration callback did not acknowledge entry");
    thread::sleep(ATTR_TTL + Duration::from_millis(100));
    fixture.clients[held].resume();
    let metadata = fixture.client("metadata", "fast.txt");
    let metadata_result = fixture.clients[metadata].outcome(DEADLINE);
    let released = fixture.session.release_count.load(Ordering::Acquire) > releases_before;
    fixture.hydrator.set(BarrierState::Stopped);
    let stopped = fixture.all_failed(&blocked);
    assert!(
        stopped,
        "stopping hydration must release every queued client"
    );
    fixture.assert_cleanup();
    assert!(
        metadata_result
            .as_ref()
            .is_some_and(|result| result["ok"] == true)
            && released,
        "hydration-blocked dispatch starved unrelated metadata or RELEASE: metadata={metadata_result:?}, released={released}"
    );
}

#[test]
#[ignore = "requires supervised fault runner; unmount currently cannot cancel a readiness wait"]
fn reliability_unmount_cancels_closed_readiness_requests() {
    let mut fixture = MountedFixture::new(false, false);
    let blocked = fixture.offer_read_requests();
    assert!(wait_until(DEADLINE, || fixture.gate.waiting_count() > 0));
    let unmount = fixture.begin_unmount();
    let result = unmount.recv_timeout(DEADLINE);
    let cancelled_without_test_help = fixture.gate.waiting_count() == 0;
    fixture.fail_readiness();
    if result.is_err() {
        let _ = unmount.recv_timeout(CLEANUP_DEADLINE);
    }
    assert!(
        fixture.all_failed(&blocked),
        "unmount must release blocked client syscalls"
    );
    fixture.assert_cleanup();
    assert!(
        matches!(result, Ok(Ok(()))) && cancelled_without_test_help,
        "unmount did not cancel blocked readiness before cleanup: result={result:?}, gate_released={cancelled_without_test_help}"
    );
}

#[test]
#[ignore = "requires supervised fault runner; unmount currently cannot cancel a hydration wait"]
fn reliability_unmount_cancels_blocked_hydration_requests() {
    let mut fixture = MountedFixture::new(true, true);
    let blocked = fixture.offer_read_requests();
    fixture
        .entered
        .recv_timeout(DEADLINE)
        .expect("hydration callback did not acknowledge entry");
    let unmount = fixture.begin_unmount();
    let result = unmount.recv_timeout(DEADLINE);
    let cancelled = fixture.hydrator.cancelled.load(Ordering::Acquire);
    fixture.hydrator.set(BarrierState::Stopped);
    if result.is_err() {
        let _ = unmount.recv_timeout(CLEANUP_DEADLINE);
    }
    assert!(
        fixture.all_failed(&blocked),
        "unmount must release blocked client syscalls"
    );
    fixture.assert_cleanup();
    assert!(
        matches!(result, Ok(Ok(()))) && cancelled > 0,
        "unmount did not cancel active hydration contexts before cleanup: result={result:?}, cancelled={cancelled}"
    );
}

#[test]
#[ignore = "requires supervised fault runner; failed unmount currently consumes the session handle"]
fn reliability_failed_unmount_retains_retryable_session() {
    let mut fixture = MountedFixture::new(true, false);
    let held = fixture.client("hold", "fast.txt");
    let first = fixture
        .begin_unmount()
        .recv_timeout(DEADLINE)
        .expect("busy unmount exceeded its deadline");
    assert!(
        matches!(first, Err(ref error) if matches!(error.kind(), ErrorKind::Filesystem { errno: Some(libc::EBUSY) })),
        "expected an actual busy mount, got {first:?}"
    );
    assert!(
        fixture.is_mounted(),
        "busy failure unexpectedly detached the mount"
    );
    fixture.clients[held].resume();
    assert_eq!(fixture.clients[held].outcome(DEADLINE).unwrap()["ok"], true);
    assert!(wait_until(DEADLINE, || fixture
        .session
        .release_count
        .load(Ordering::Acquire)
        > 0));
    let retry = fixture
        .begin_unmount()
        .recv_timeout(DEADLINE)
        .expect("unmount retry exceeded its deadline");
    let mount_remains = fixture.is_mounted();
    fixture.assert_cleanup();
    assert!(
        retry.is_ok() && !mount_remains,
        "unmount retry reported {retry:?} but the mount is still present; failed unmount lost the session handle"
    );
}
