mod inflight;

use crate::{
    logging::Logger,
    model::{
        self, BaseNode, Error, ErrorKind, HydrationTask, OpContext, RepoConfig, RepoId, SizeState,
    },
};
use std::{
    collections::{HashSet, VecDeque},
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, SystemTime},
};

#[derive(Clone)]
struct Completion(Result<(PathBuf, i64), Error>);
#[derive(Clone)]
struct VerifyCompletion(Result<bool, Error>);
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key(RepoId, String);
#[derive(Clone)]
struct Queued {
    task: HydrationTask,
    serial: u64,
}
struct VerifyJob {
    key: Key,
    key_text: String,
    repo: RepoConfig,
    oid: String,
    path: PathBuf,
    file_identity: Identity,
}
type HydratedCallback = Arc<dyn Fn(RepoId, String, i64) + Send + Sync>;
const VERIFY_WORKERS: usize = 2;
struct State {
    stopped: bool,
    started: bool,
    serial: u64,
    queue: Vec<Queued>,
    active: HashSet<Key>,
    fetch_waiters: inflight::Inflight<Completion>,
    verify_waiters: inflight::Inflight<VerifyCompletion>,
    verify_jobs: VecDeque<VerifyJob>,
    configs: std::collections::HashMap<RepoId, RepoConfig>,
    verified: std::collections::HashMap<Key, Identity>,
    callback: Option<HydratedCallback>,
}
struct Inner {
    git: Arc<dyn model::GitStore>,
    _logger: Logger,
    state: Mutex<State>,
    wake: Condvar,
    stop: OpContext,
    lifecycle: Mutex<()>,
    joins: Mutex<Vec<JoinHandle<()>>>,
}
/// Per-runtime hydration queue with verified, pinned cache reads.
pub struct Service {
    inner: Arc<Inner>,
}
impl Service {
    pub fn new(git: Arc<dyn model::GitStore>, logger: Logger) -> Self {
        let inner = Arc::new(Inner {
            git,
            _logger: logger,
            state: Mutex::new(State {
                stopped: false,
                started: false,
                serial: 0,
                queue: Vec::new(),
                active: HashSet::new(),
                fetch_waiters: Default::default(),
                verify_waiters: Default::default(),
                verify_jobs: VecDeque::new(),
                configs: Default::default(),
                verified: Default::default(),
                callback: None,
            }),
            wake: Condvar::new(),
            stop: OpContext::background(),
            lifecycle: Mutex::new(()),
            joins: Mutex::new(Vec::new()),
        });
        let service = Self { inner };
        let mut joins = service.inner.joins.lock().unwrap();
        for _ in 0..VERIFY_WORKERS {
            let inner = service.inner.clone();
            joins.push(thread::spawn(move || verification_worker(inner)));
        }
        drop(joins);
        service
    }
    /// Register configuration for prefetch jobs; explicit reads do this automatically.
    pub fn register_repo(&self, repo: RepoConfig) {
        self.inner
            .state
            .lock()
            .unwrap()
            .configs
            .insert(repo.id.clone(), repo);
        self.inner.wake.notify_all();
    }
    pub fn set_on_hydrated(&self, callback: HydratedCallback) {
        self.inner.state.lock().unwrap().callback = Some(callback);
    }
    pub fn start(&self, workers: usize) {
        let _lifecycle = self.inner.lifecycle.lock().unwrap();
        let mut state = self.inner.state.lock().unwrap();
        if state.started || state.stopped {
            return;
        }
        state.started = true;
        drop(state);
        let mut joins = self.inner.joins.lock().unwrap();
        for _ in 0..workers {
            let inner = self.inner.clone();
            joins.push(thread::spawn(move || worker(inner)));
        }
    }
    pub fn stop(&self) {
        let _lifecycle = self.inner.lifecycle.lock().unwrap();
        {
            let mut state = self.inner.state.lock().unwrap();
            if state.stopped {
            } else {
                state.stopped = true;
                state.queue.clear();
                state.verify_jobs.clear();
                state
                    .fetch_waiters
                    .close_all(Completion(Err(Error::stopped())));
                state
                    .verify_waiters
                    .close_all(VerifyCompletion(Err(Error::stopped())));
            }
        }
        self.inner.stop.cancel();
        self.inner.wake.notify_all();
        for join in std::mem::take(&mut *self.inner.joins.lock().unwrap()) {
            let _ = join.join();
        }
    }
    pub fn enqueue(&self, task: HydrationTask) {
        self.enqueue_batch(vec![task]);
    }
    pub fn enqueue_batch(&self, tasks: Vec<HydrationTask>) {
        if tasks.is_empty() {
            return;
        }
        let mut state = self.inner.state.lock().unwrap();
        if state.stopped {
            return;
        }
        for task in tasks {
            enqueue_locked(&mut state, task);
        }
        drop(state);
        self.inner.wake.notify_all();
    }
    pub fn queue_depth(&self, repo_id: &RepoId) -> isize {
        self.inner
            .state
            .lock()
            .unwrap()
            .queue
            .iter()
            .filter(|q| &q.task.repo_id == repo_id)
            .count() as isize
    }
    fn ensure(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        node: &BaseNode,
    ) -> Result<(PathBuf, i64), Error> {
        ctx.check()?;
        let key = Key(repo.id.clone(), node.object_oid.clone());
        let keystr = key_string(&key);
        let path = cache_path_for(repo, &node.object_oid);
        {
            let mut state = self.inner.state.lock().unwrap();
            if state.stopped {
                return Err(Error::stopped());
            }
            state.configs.insert(repo.id.clone(), repo.clone());
            if state.active.contains(&key) || state.fetch_waiters.contains_key(&keystr) {
                let (tx, rx) = mpsc::channel();
                let (id, _) = state.fetch_waiters.add(keystr.clone(), tx);
                drop(state);
                return await_fetch(&self.inner, ctx, &keystr, id, rx);
            }
        }
        if let Some(size) = self.validate_cache(ctx, repo, node, &path)? {
            return Ok((path, size));
        }
        let (tx, rx) = mpsc::channel();
        let id;
        {
            let mut state = self.inner.state.lock().unwrap();
            if state.stopped {
                return Err(Error::stopped());
            }
            let (waiter, first) = state.fetch_waiters.add(keystr.clone(), tx);
            id = waiter;
            if first && !state.active.contains(&key) {
                enqueue_locked(&mut state, explicit_task(&repo.id, node));
            }
        }
        self.inner.wake.notify_all();
        await_fetch(&self.inner, ctx, &keystr, id, rx)
    }
    fn validate_cache(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        node: &BaseNode,
        path: &Path,
    ) -> Result<Option<i64>, Error> {
        validate_cache_inner(&self.inner, ctx, repo, node, path)
    }
    fn is_verified(&self, key: &Key, file: &File) -> Result<bool, Error> {
        Ok(is_verified_inner(&self.inner, key, identity(file)?))
    }
}
fn validate_cache_inner(
    inner: &Arc<Inner>,
    ctx: &OpContext,
    repo: &RepoConfig,
    node: &BaseNode,
    path: &Path,
) -> Result<Option<i64>, Error> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    if node.size_state == SizeState::Known && meta.len() as i64 != node.size_bytes {
        clear_verified_inner(inner, &Key(repo.id.clone(), node.object_oid.clone()));
        return Ok(None);
    }
    let key = Key(repo.id.clone(), node.object_oid.clone());
    let file_identity = identity(&file)?;
    if is_verified_inner(inner, &key, file_identity) {
        return Ok(Some(meta.len() as i64));
    }
    let valid = match verify_once_inner(inner, ctx, repo, node, path, file_identity) {
        Ok(valid) => valid,
        Err(e)
            if e.is_cancelled()
                || e.is_deadline_exceeded()
                || matches!(e.kind(), ErrorKind::Stopped) =>
        {
            return Err(e);
        }
        Err(_) => return Ok(None),
    };
    if !valid {
        return Ok(None);
    }
    let after_file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let after = after_file.metadata()?;
    let after_identity = identity(&after_file)?;
    if after_identity != file_identity {
        clear_verified_inner(inner, &key);
        return Ok(None);
    }
    inner
        .state
        .lock()
        .unwrap()
        .verified
        .insert(key, after_identity);
    Ok(Some(after.len() as i64))
}
fn verify_once_inner(
    inner: &Arc<Inner>,
    ctx: &OpContext,
    repo: &RepoConfig,
    node: &BaseNode,
    path: &Path,
    file_id: Identity,
) -> Result<bool, Error> {
    let key = Key(repo.id.clone(), node.object_oid.clone());
    let keystr = key_string(&key);
    let (tx, rx) = mpsc::channel();
    let id = {
        let mut state = inner.state.lock().unwrap();
        if state.stopped {
            return Err(Error::stopped());
        }
        let (id, leader) = state.verify_waiters.add(keystr.clone(), tx);
        if leader {
            state.verify_jobs.push_back(VerifyJob {
                key,
                key_text: keystr.clone(),
                repo: repo.clone(),
                oid: node.object_oid.clone(),
                path: path.to_path_buf(),
                file_identity: file_id,
            });
        }
        id
    };
    inner.wake.notify_all();
    await_verify(inner, ctx, &keystr, id, rx)
}
fn clear_verified_inner(inner: &Inner, key: &Key) {
    inner.state.lock().unwrap().verified.remove(key);
}
fn is_verified_inner(inner: &Inner, key: &Key, current: Identity) -> bool {
    let mut state = inner.state.lock().unwrap();
    match state.verified.get(key) {
        Some(previous) if *previous == current => true,
        Some(_) => {
            state.verified.remove(key);
            false
        }
        None => false,
    }
}
fn verification_worker(inner: Arc<Inner>) {
    loop {
        let job = {
            let mut state = inner.state.lock().unwrap();
            loop {
                if state.stopped {
                    return;
                }
                if let Some(job) = state.verify_jobs.pop_front() {
                    break job;
                }
                state = inner.wake.wait(state).unwrap();
            }
        };
        let ctx = inner.stop.with_timeout(Duration::from_secs(120));
        let result = inner
            .git
            .verify_blob(&ctx, &job.repo, &job.oid, &job.path)
            .and_then(|ok| {
                if ok {
                    let current = File::open(&job.path)?;
                    if identity(&current)? != job.file_identity {
                        return Ok(false);
                    }
                }
                Ok(ok)
            });
        let waiters = {
            let mut state = inner.state.lock().unwrap();
            if matches!(result, Ok(true)) && !state.stopped {
                state.verified.insert(job.key.clone(), job.file_identity);
            }
            state.verify_waiters.take(&job.key_text)
        };
        for waiter in waiters {
            let _ = waiter.send(VerifyCompletion(result.clone()));
        }
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        self.stop();
    }
}
impl model::Hydrator for Service {
    fn enqueue(&self, t: HydrationTask) {
        Service::enqueue(self, t)
    }
    fn enqueue_batch(&self, t: Vec<HydrationTask>) {
        Service::enqueue_batch(self, t)
    }
    fn ensure_hydrated(
        &self,
        c: &OpContext,
        r: &RepoConfig,
        n: &BaseNode,
    ) -> Result<(PathBuf, i64), Error> {
        self.ensure(c, r, n)
    }
    fn open_hydrated(
        &self,
        c: &OpContext,
        r: &RepoConfig,
        n: &BaseNode,
    ) -> Result<(File, i64), Error> {
        let key = Key(r.id.clone(), n.object_oid.clone());
        loop {
            let (path, size) = self.ensure(c, r, n)?;
            let file = File::open(path)?;
            if self.is_verified(&key, &file)? {
                return Ok((file, size));
            }
            drop(file);
            c.check()?;
        }
    }
    fn read_blob(
        &self,
        c: &OpContext,
        r: &RepoConfig,
        n: &BaseNode,
        max: i64,
    ) -> Result<Vec<u8>, Error> {
        if max < 0 {
            return Err(Error::new(ErrorKind::Other, "negative max bytes"));
        }
        if n.size_state == SizeState::Known && n.size_bytes > max {
            return Err(Error::blob_too_large());
        }
        let path = cache_path_for(r, &n.object_oid);
        if let Ok(meta) = fs::metadata(&path) {
            if meta.len() as i64 > max {
                return self.inner.git.read_blob(c, r, &n.object_oid, max);
            }
        }
        let key = Key(r.id.clone(), n.object_oid.clone());
        loop {
            let Some(size) = self.validate_cache(c, r, n, &path)? else {
                return self.inner.git.read_blob(c, r, &n.object_oid, max);
            };
            let mut file = File::open(&path)?;
            if !self.is_verified(&key, &file)? {
                continue;
            }
            return read_bounded(&mut file, size, max);
        }
    }
    fn queue_depth(&self, id: &RepoId) -> isize {
        Service::queue_depth(self, id)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    len: u64,
    modified: Option<SystemTime>,
    platform: (u64, u64),
}
fn identity(file: &File) -> std::io::Result<Identity> {
    let metadata = file.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(Identity {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            platform: (metadata.dev(), metadata.ino()),
        })
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };

        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let result = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
        if result == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let file_index = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
        Ok(Identity {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            platform: (info.dwVolumeSerialNumber as u64, file_index),
        })
    }
    #[cfg(not(any(unix, windows)))]
    {
        Ok(Identity {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            platform: (0, 0),
        })
    }
}

#[cfg(all(test, windows))]
mod windows_cache_identity_tests {
    use super::*;
    use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
    use windows_sys::Win32::{Foundation::FILETIME, Storage::FileSystem::SetFileTime};

    fn filetime(value: u64) -> FILETIME {
        FILETIME {
            dwLowDateTime: value as u32,
            dwHighDateTime: (value >> 32) as u32,
        }
    }

    #[test]
    fn replacement_with_matching_timestamps_and_attributes_has_new_identity() {
        let temp = tempfile::tempdir().unwrap();
        let original = temp.path().join("original");
        let replacement = temp.path().join("replacement");
        let displaced = temp.path().join("displaced");
        fs::write(&original, b"same-size").unwrap();
        fs::write(&replacement, b"different").unwrap();

        let original_file = File::open(&original).unwrap();
        let original_meta = fs::metadata(&original).unwrap();
        let original_identity = identity(&original_file).unwrap();
        drop(original_file);
        let replacement_file = std::fs::OpenOptions::new()
            .write(true)
            .open(&replacement)
            .unwrap();
        let created = filetime(original_meta.creation_time());
        let modified = filetime(original_meta.last_write_time());
        let result = unsafe {
            SetFileTime(
                replacement_file.as_raw_handle(),
                &created,
                std::ptr::null(),
                &modified,
            )
        };
        assert_ne!(result, 0, "SetFileTime should preserve source timestamps");
        drop(replacement_file);

        let replacement_meta = fs::metadata(&replacement).unwrap();
        assert_eq!(original_meta.len(), replacement_meta.len());
        assert_eq!(
            original_meta.creation_time(),
            replacement_meta.creation_time()
        );
        assert_eq!(
            original_meta.last_write_time(),
            replacement_meta.last_write_time()
        );
        assert_eq!(
            original_meta.file_attributes(),
            replacement_meta.file_attributes()
        );
        fs::rename(&original, &displaced).unwrap();
        fs::rename(&replacement, &original).unwrap();
        let replacement_file = File::open(&original).unwrap();
        assert_ne!(
            identity(&replacement_file).unwrap(),
            original_identity,
            "distinct same-metadata files must not share a cache identity"
        );
    }
}

fn key_string(k: &Key) -> String {
    format!("{}:{}", k.0.0, k.1)
}
fn cache_path_for(r: &RepoConfig, oid: &str) -> PathBuf {
    r.blob_cache_dir.join(oid)
}
fn explicit_task(repo_id: &RepoId, n: &BaseNode) -> HydrationTask {
    HydrationTask {
        repo_id: repo_id.clone(),
        path: n.path.clone(),
        object_oid: n.object_oid.clone(),
        size_state: n.size_state,
        size_bytes: n.size_bytes,
        priority: 1000,
        reason: "explicit read".into(),
        enqueued_at: SystemTime::now(),
    }
}
fn enqueue_locked(s: &mut State, t: HydrationTask) {
    let k = Key(t.repo_id.clone(), t.object_oid.clone());
    if s.active.contains(&k) {
        return;
    }
    if let Some(q) = s
        .queue
        .iter_mut()
        .find(|q| q.task.repo_id == t.repo_id && q.task.object_oid == t.object_oid)
    {
        if t.priority > q.task.priority {
            q.task = t;
        }
        return;
    }
    s.serial = s.serial.wrapping_add(1);
    let serial = s.serial;
    s.queue.push(Queued { task: t, serial });
}
pub const PRIORITY_EXPLICIT_READ: isize = 1000;
pub const PRIORITY_SIBLING: isize = 800;
pub const PRIORITY_BOOTSTRAP: isize = 700;
pub const PRIORITY_LIKELY_TEXT: isize = 500;
pub const PRIORITY_NEARBY_CODE: isize = 400;
pub const PRIORITY_BINARY: isize = 100;
/// Classifies a byte-preserving repository path using the source's case-sensitive extension rules.
pub fn classify_priority(path: &model::RepoPath) -> isize {
    let bytes = path.as_bytes();
    let base = bytes.rsplit(|b| *b == b'/').next().unwrap_or(bytes);
    const BOOTSTRAP: &[&[u8]] = &[
        b"README",
        b"README.md",
        b"LICENSE",
        b"Makefile",
        b".gitignore",
        b"go.mod",
        b"go.sum",
        b"Cargo.toml",
        b"package.json",
        b"pnpm-lock.yaml",
        b"pyproject.toml",
    ];
    if BOOTSTRAP.contains(&base) {
        return PRIORITY_BOOTSTRAP;
    }
    let ext = base
        .iter()
        .rposition(|b| *b == b'.')
        .map(|i| &base[i..])
        .unwrap_or(&[]);
    const CODE: &[&[u8]] = &[
        b".go", b".rs", b".zig", b".py", b".ts", b".tsx", b".js", b".jsx", b".java", b".c", b".cc",
        b".cpp", b".h", b".hpp", b".json", b".yaml", b".yml", b".toml", b".md",
    ];
    if CODE.contains(&ext) {
        return PRIORITY_LIKELY_TEXT;
    }
    const BINARY: &[&[u8]] = &[
        b".png", b".jpg", b".jpeg", b".gif", b".zip", b".pdf", b".tar", b".gz", b".mp4", b".mov",
        b".avi",
    ];
    if BINARY.contains(&ext) {
        PRIORITY_BINARY
    } else {
        PRIORITY_NEARBY_CODE
    }
}
fn task_node(t: &HydrationTask) -> BaseNode {
    BaseNode {
        repo_id: t.repo_id.clone(),
        path: t.path.clone(),
        node_type: model::NodeType::File,
        mode: 0o100644,
        object_oid: t.object_oid.clone(),
        size_state: t.size_state,
        size_bytes: t.size_bytes,
    }
}
fn next_task_index(
    queue: &[Queued],
    configs: &std::collections::HashMap<RepoId, RepoConfig>,
) -> Option<usize> {
    queue
        .iter()
        .enumerate()
        .filter(|(_, queued)| configs.contains_key(&queued.task.repo_id))
        .min_by_key(|(_, queued)| {
            (
                std::cmp::Reverse(queued.task.priority),
                queued.task.enqueued_at,
                queued.serial,
            )
        })
        .map(|(index, _)| index)
}
fn worker(inner: Arc<Inner>) {
    loop {
        let (q, repo) = {
            let mut s = inner.state.lock().unwrap();
            loop {
                if s.stopped {
                    return;
                }
                let best = next_task_index(&s.queue, &s.configs);
                if let Some(i) = best {
                    let q = s.queue.swap_remove(i);
                    let k = Key(q.task.repo_id.clone(), q.task.object_oid.clone());
                    s.active.insert(k);
                    let repo = s.configs.get(&q.task.repo_id).unwrap().clone();
                    break (q, repo);
                }
                s = inner.wake.wait(s).unwrap();
            }
        };
        let task = q.task;
        let key = Key(task.repo_id.clone(), task.object_oid.clone());
        let keystr = key_string(&key);
        let path = cache_path_for(&repo, &task.object_oid);
        let node = task_node(&task);
        let result = (|| -> Result<(PathBuf, i64), Error> {
            if let Some(size) = validate_cache_inner(&inner, &inner.stop, &repo, &node, &path)? {
                return Ok((path.clone(), size));
            }
            fs::create_dir_all(&repo.blob_cache_dir)?;
            let ctx = inner.stop.with_timeout(Duration::from_secs(120));
            let size = inner
                .git
                .blob_to_cache(&ctx, &repo, &task.object_oid, &path)?;
            let file = File::open(&path)?;
            let meta = file.metadata()?;
            if meta.len() as i64 != size {
                return Err(Error::new(ErrorKind::Other, "hydrated blob size mismatch"));
            }
            let file_identity = identity(&file)?;
            inner
                .state
                .lock()
                .unwrap()
                .verified
                .insert(key.clone(), file_identity);
            Ok((path.clone(), size))
        })();
        let (callback, completion, waiters) = {
            let mut s = inner.state.lock().unwrap();
            s.active.remove(&key);
            let stopped = s.stopped;
            let callback = if stopped { None } else { s.callback.clone() };
            let completion = Completion(if stopped {
                Err(Error::stopped())
            } else {
                result.clone()
            });
            let waiters = s.fetch_waiters.take(&keystr);
            (callback, completion, waiters)
        };
        for waiter in waiters {
            let _ = waiter.send(completion.clone());
        }
        if let (Some(callback), Ok((_, size))) = (callback, result) {
            callback(task.repo_id, task.object_oid, size);
        }
    }
}
fn await_fetch(
    inner: &Inner,
    ctx: &OpContext,
    key: &str,
    id: inflight::WaiterId,
    rx: mpsc::Receiver<Completion>,
) -> Result<(PathBuf, i64), Error> {
    loop {
        if let Err(e) = ctx.check() {
            inner.state.lock().unwrap().fetch_waiters.remove(key, id);
            return Err(e);
        }
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(Completion(r)) => return r,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Error::stopped()),
        }
    }
}
fn await_verify(
    inner: &Inner,
    ctx: &OpContext,
    key: &str,
    id: inflight::WaiterId,
    rx: mpsc::Receiver<VerifyCompletion>,
) -> Result<bool, Error> {
    loop {
        if let Err(e) = ctx.check() {
            inner.state.lock().unwrap().verify_waiters.remove(key, id);
            return Err(e);
        }
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(VerifyCompletion(r)) => return r,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Error::stopped()),
        }
    }
}
fn read_bounded(file: &mut File, size: i64, max: i64) -> Result<Vec<u8>, Error> {
    if size > max {
        return Err(Error::blob_too_large());
    }
    let limit = max.saturating_add(1) as u64;
    let mut bytes = Vec::with_capacity((size.max(0) as usize).min(limit as usize));
    file.take(limit).read_to_end(&mut bytes)?;
    if bytes.len() as i64 > max {
        return Err(Error::blob_too_large());
    }
    if bytes.len() as i64 != size {
        return Err(Error::new(
            ErrorKind::Other,
            format!("short cache read: got {}, want {size}", bytes.len()),
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        gitstore::Store,
        logging::Logger,
        model::{Hydrator, NodeType},
    };
    use std::{fs, time::Duration};
    fn logger() -> Logger {
        Logger::new(Box::new(std::io::sink()))
    }
    pub(super) fn repo_config(
        f: &crate::test_support::git_fixture::GitFixture,
        cache: PathBuf,
    ) -> RepoConfig {
        RepoConfig {
            id: RepoId("repo".into()),
            name: "repo".into(),
            mount_root: PathBuf::new(),
            mount_path: PathBuf::new(),
            remote_url: String::new(),
            remote_url_redacted: String::new(),
            branch: "main".into(),
            refresh_interval: Duration::from_secs(1),
            git_dir: f.git_dir.clone(),
            overlay_dir: PathBuf::new(),
            blob_cache_dir: cache,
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
    pub(super) fn fixture() -> (
        crate::test_support::git_fixture::GitFixture,
        tempfile::TempDir,
        RepoConfig,
        BaseNode,
        Arc<Store>,
    ) {
        let f = crate::test_support::git_fixture::GitFixture::new();
        f.write("blob.bin", b"binary\xffcontent");
        f.commit_all("add blob");
        let oid = String::from_utf8(crate::test_support::git_fixture::run(
            &f.root,
            &["rev-parse", "HEAD:blob.bin"],
        ))
        .unwrap()
        .trim()
        .to_owned();
        let temp = tempfile::tempdir().unwrap();
        let repo = repo_config(&f, temp.path().join("cache"));
        fs::create_dir_all(&repo.blob_cache_dir).unwrap();
        let node = BaseNode {
            repo_id: repo.id.clone(),
            path: model::clean_path(b"blob.bin"),
            node_type: NodeType::File,
            mode: 0o100644,
            object_oid: oid,
            size_state: SizeState::Known,
            size_bytes: 14,
        };
        (f, temp, repo, node, Arc::new(Store::new(logger())))
    }
    pub(super) fn task(
        repo: &RepoId,
        path: &[u8],
        oid: &str,
        priority: isize,
        time: u64,
    ) -> HydrationTask {
        HydrationTask {
            repo_id: repo.clone(),
            path: model::clean_path(path),
            object_oid: oid.into(),
            size_state: SizeState::Unknown,
            size_bytes: 0,
            priority,
            reason: String::new(),
            enqueued_at: SystemTime::UNIX_EPOCH + Duration::from_secs(time),
        }
    }
    #[test]
    fn priority_dedup_keeps_highest_metadata_and_one_slot() {
        let (_f, _temp, repo, _node, git) = fixture();
        let service = Service::new(git, logger());
        service.enqueue(task(&repo.id, b"z", "same", 100, 1));
        service.enqueue(task(&repo.id, b"a", "same", 900, 10));
        service.enqueue(task(&repo.id, b"b", "same", 900, 11));
        assert_eq!(service.queue_depth(&repo.id), 1);
        let state = service.inner.state.lock().unwrap();
        let queued = &state.queue[0].task;
        assert_eq!(queued.priority, 900);
        assert_eq!(queued.path.as_bytes(), b"a");
    }
    #[test]
    fn equal_priority_and_timestamp_keep_fifo_serial_order() {
        let (_f, _temp, repo, _node, _git) = fixture();
        let timestamp = SystemTime::UNIX_EPOCH;
        let queue = [
            Queued {
                task: task(&repo.id, b"first", "one", 500, 0),
                serial: 1,
            },
            Queued {
                task: task(&repo.id, b"second", "two", 500, 0),
                serial: 2,
            },
            Queued {
                task: task(&repo.id, b"third", "three", 500, 0),
                serial: 3,
            },
        ];
        assert!(
            queue
                .iter()
                .all(|queued| queued.task.enqueued_at == timestamp)
        );
        let configs = std::collections::HashMap::from([(repo.id.clone(), repo)]);
        assert_eq!(next_task_index(&queue, &configs), Some(0));
    }
    #[test]
    fn ensure_hydrated_verifies_existing_binary_cache_and_open_pins_descriptor() {
        let (_f, _temp, repo, node, git) = fixture();
        let service = Service::new(git.clone(), logger());
        fs::write(
            repo.blob_cache_dir.join(&node.object_oid),
            b"binary\xffcontent",
        )
        .unwrap();
        service.start(1);
        let (file, size) = service
            .open_hydrated(&OpContext::background(), &repo, &node)
            .unwrap();
        assert_eq!(size, 14);
        let cached = repo.blob_cache_dir.join(&node.object_oid);
        let moved = repo.blob_cache_dir.join("old-object");
        fs::rename(&cached, &moved).unwrap();
        fs::write(&cached, b"replaced file").unwrap();
        let mut bytes = Vec::new();
        use std::io::Read;
        let mut file = file;
        file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"binary\xffcontent");
        service.stop();
        git.close();
    }

    #[test]
    fn explicit_hydration_uses_configured_repo_id_when_node_id_is_empty() {
        let (_fixture, _temp, repo, mut node, git) = fixture();
        node.repo_id = RepoId(String::new());
        let service = Service::new(git.clone(), logger());
        service.start(1);

        let (path, size) = service
            .ensure_hydrated(
                &OpContext::background().with_timeout(Duration::from_secs(2)),
                &repo,
                &node,
            )
            .unwrap();

        assert_eq!(size, b"binary\xffcontent".len() as i64);
        assert_eq!(fs::read(path).unwrap(), b"binary\xffcontent");
        assert_eq!(service.queue_depth(&repo.id), 0);
        service.stop();
        git.close();
    }

    #[test]
    fn known_oversized_read_fails_without_fetch_or_queue() {
        let (_f, _temp, repo, mut node, git) = fixture();
        node.size_bytes = 15;
        let service = Service::new(git, logger());
        let err = service
            .read_blob(&OpContext::background(), &repo, &node, 13)
            .unwrap_err();
        assert_eq!(err.kind(), &ErrorKind::BlobTooLarge);
        assert_eq!(service.queue_depth(&repo.id), 0);
    }
}

#[cfg(test)]
mod concurrency_tests {
    use super::*;
    use crate::{
        gitstore::Store,
        logging::Logger,
        model::{PreparedSource, SourceRequirement},
    };
    use std::{
        fs,
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc::{self, Receiver, Sender},
        },
        time::Duration,
    };

    struct Gate {
        entered: Sender<()>,
        release: Mutex<Receiver<()>>,
    }
    impl Gate {
        fn wait(&self) {
            self.entered.send(()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
        }
    }
    pub(super) struct ControlledGit {
        base: Store,
        fetch: Gate,
        verify: Gate,
        pub(super) reads: AtomicUsize,
        pub(super) fail_verify: std::sync::atomic::AtomicBool,
        pub(super) fetches: AtomicUsize,
        pub(super) verifies: AtomicUsize,
    }
    impl model::GitStore for ControlledGit {
        fn clone_blobless(&self, c: &OpContext, r: &RepoConfig) -> Result<(), Error> {
            self.base.clone_blobless(c, r)
        }
        fn clone_blobless_noninteractive(
            &self,
            c: &OpContext,
            r: &RepoConfig,
        ) -> Result<(), Error> {
            self.base.clone_blobless_noninteractive(c, r)
        }
        fn prepare_source(
            &self,
            c: &OpContext,
            r: &RepoConfig,
            s: &SourceRequirement,
        ) -> Result<PreparedSource, Error> {
            self.base.prepare_source(c, r, s)
        }
        fn fetch(&self, c: &OpContext, r: &RepoConfig) -> Result<(), Error> {
            self.base.fetch(c, r)
        }
        fn fetch_ref_noninteractive(
            &self,
            c: &OpContext,
            r: &RepoConfig,
            n: &str,
        ) -> Result<(), Error> {
            self.base.fetch_ref_noninteractive(c, r, n)
        }
        fn resolve_head(&self, c: &OpContext, r: &RepoConfig) -> Result<(String, String), Error> {
            self.base.resolve_head(c, r)
        }
        fn build_tree_index(
            &self,
            c: &OpContext,
            r: &RepoConfig,
            o: &str,
        ) -> Result<Vec<BaseNode>, Error> {
            self.base.build_tree_index(c, r, o)
        }
        fn blob_to_cache(
            &self,
            c: &OpContext,
            r: &RepoConfig,
            o: &str,
            p: &Path,
        ) -> Result<i64, Error> {
            self.fetches.fetch_add(1, Ordering::SeqCst);
            self.fetch.wait();
            self.base.blob_to_cache(c, r, o, p)
        }
        fn read_blob(
            &self,
            c: &OpContext,
            r: &RepoConfig,
            o: &str,
            m: i64,
        ) -> Result<Vec<u8>, Error> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.base.read_blob(c, r, o, m)
        }
        fn compute_ahead_behind(
            &self,
            c: &OpContext,
            r: &RepoConfig,
        ) -> Result<(isize, isize, bool), Error> {
            self.base.compute_ahead_behind(c, r)
        }
        fn commit_timestamp(&self, c: &OpContext, r: &RepoConfig, o: &str) -> Result<i64, Error> {
            self.base.commit_timestamp(c, r, o)
        }
        fn read_tree_head(&self, c: &OpContext, r: &RepoConfig) -> Result<(), Error> {
            self.base.read_tree_head(c, r)
        }
        fn prepare_fetched_branch(
            &self,
            c: &OpContext,
            r: &RepoConfig,
            n: &str,
        ) -> Result<(), Error> {
            self.base.prepare_fetched_branch(c, r, n)
        }
        fn validate_prepared_git_dir(&self, c: &OpContext, r: &RepoConfig) -> Result<(), Error> {
            self.base.validate_prepared_git_dir(c, r)
        }
        fn verify_blob(
            &self,
            c: &OpContext,
            r: &RepoConfig,
            o: &str,
            p: &Path,
        ) -> Result<bool, Error> {
            self.verifies.fetch_add(1, Ordering::SeqCst);
            self.verify.wait();
            if self.fail_verify.load(Ordering::SeqCst) {
                return Err(Error::new(ErrorKind::Other, "temporary verifier failure"));
            }
            self.base.verify_blob(c, r, o, p)
        }
    }
    pub(super) type GatedFixture = (
        crate::test_support::git_fixture::GitFixture,
        tempfile::TempDir,
        RepoConfig,
        BaseNode,
        Arc<ControlledGit>,
        Receiver<()>,
        Sender<()>,
        Receiver<()>,
        Sender<()>,
    );
    pub(super) fn gated_fixture() -> GatedFixture {
        let f = crate::test_support::git_fixture::GitFixture::new();
        f.write("blob.bin", b"bytes");
        f.commit_all("blob");
        let oid = String::from_utf8(crate::test_support::git_fixture::run(
            &f.root,
            &["rev-parse", "HEAD:blob.bin"],
        ))
        .unwrap()
        .trim()
        .to_owned();
        let temp = tempfile::tempdir().unwrap();
        let repo = super::tests::repo_config(&f, temp.path().join("cache"));
        fs::create_dir_all(&repo.blob_cache_dir).unwrap();
        let node = BaseNode {
            repo_id: repo.id.clone(),
            path: model::clean_path(b"blob.bin"),
            node_type: model::NodeType::File,
            mode: 0o100644,
            object_oid: oid,
            size_state: SizeState::Known,
            size_bytes: 5,
        };
        let (ftx, frx) = mpsc::channel();
        let (frel_tx, frel_rx) = mpsc::channel();
        let (vtx, vrx) = mpsc::channel();
        let (vrel_tx, vrel_rx) = mpsc::channel();
        let base = Store::new(Logger::new(Box::new(std::io::sink())));
        let git = Arc::new(ControlledGit {
            base,
            fetch: Gate {
                entered: ftx,
                release: Mutex::new(frel_rx),
            },
            verify: Gate {
                entered: vtx,
                release: Mutex::new(vrel_rx),
            },
            reads: AtomicUsize::new(0),
            fail_verify: std::sync::atomic::AtomicBool::new(false),
            fetches: AtomicUsize::new(0),
            verifies: AtomicUsize::new(0),
        });
        (f, temp, repo, node, git, frx, frel_tx, vrx, vrel_tx)
    }
    fn wait_registered(service: &Service, key: &Key, n: usize) {
        for _ in 0..200 {
            let state = service.inner.state.lock().unwrap();
            if state.fetch_waiters.len(&key_string(key)) >= n {
                return;
            }
            drop(state);
            thread::sleep(Duration::from_millis(5));
        }
        panic!("waiters did not register");
    }

    #[test]
    fn cancelling_one_fetch_waiter_does_not_cancel_shared_fetch() {
        let (_fixture, _temp, repo, node, git, started, release_fetch, _verify, _release_verify) =
            gated_fixture();
        let service = Arc::new(Service::new(
            git.clone(),
            Logger::new(Box::new(std::io::sink())),
        ));
        service.start(1);
        let key = Key(repo.id.clone(), node.object_oid.clone());
        let leader_ctx = OpContext::background().with_timeout(Duration::from_millis(200));
        let one = service.clone();
        let r = repo.clone();
        let n = node.clone();
        let leader = thread::spawn(move || one.ensure(&leader_ctx, &r, &n));
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        let other = service.clone();
        let r = repo.clone();
        let n = node.clone();
        let follower = thread::spawn(move || other.ensure(&OpContext::background(), &r, &n));
        wait_registered(&service, &key, 2);
        assert!(leader.join().unwrap().unwrap_err().is_deadline_exceeded());
        release_fetch.send(()).unwrap();
        let follower_result = follower.join().unwrap();
        assert!(
            follower_result.is_ok(),
            "follower result: {follower_result:?}"
        );
        service.stop();
    }
    #[test]
    fn verification_leader_timeout_does_not_cancel_live_follower() {
        let (_fixture, _temp, repo, node, git, _fs, _fr, started, release_verify) = gated_fixture();
        fs::write(repo.blob_cache_dir.join(&node.object_oid), b"bytes").unwrap();
        let service = Arc::new(Service::new(git, Logger::new(Box::new(std::io::sink()))));
        let key = Key(repo.id.clone(), node.object_oid.clone());
        let first = service.clone();
        let r = repo.clone();
        let n = node.clone();
        let ctx = OpContext::background().with_timeout(Duration::from_millis(200));
        let leader = thread::spawn(move || first.ensure(&ctx, &r, &n));
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        let second = service.clone();
        let r = repo.clone();
        let n = node.clone();
        let follower = thread::spawn(move || second.ensure(&OpContext::background(), &r, &n));
        for _ in 0..200 {
            if service
                .inner
                .state
                .lock()
                .unwrap()
                .verify_waiters
                .len(&key_string(&key))
                >= 2
            {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(leader.join().unwrap().unwrap_err().is_deadline_exceeded());
        release_verify.send(()).unwrap();
        assert!(follower.join().unwrap().is_ok());
    }
    #[test]
    fn concurrent_start_and_stop_never_leave_unjoined_workers() {
        let (_fixture, _temp, _repo, _node, git, _fs, _fr, _vs, _vr) = gated_fixture();
        let service = Arc::new(Service::new(git, Logger::new(Box::new(std::io::sink()))));
        let lifecycle = service.inner.lifecycle.lock().unwrap();
        let (ready_tx, ready_rx) = mpsc::channel();
        let starter = service.clone();
        let start_ready = ready_tx.clone();
        let start = thread::spawn(move || {
            start_ready.send(()).unwrap();
            starter.start(2);
        });
        let stopper = service.clone();
        let stop = thread::spawn(move || {
            ready_tx.send(()).unwrap();
            stopper.stop();
        });
        ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(lifecycle);
        start.join().unwrap();
        stop.join().unwrap();
        assert!(service.inner.state.lock().unwrap().stopped);
        assert!(service.inner.joins.lock().unwrap().is_empty());
    }
    #[test]
    fn replacement_during_verification_is_rejected() {
        let (
            _fixture,
            _temp,
            repo,
            node,
            git,
            _fetch_started,
            _fetch_release,
            verify_started,
            verify_release,
        ) = gated_fixture();
        let cache = repo.blob_cache_dir.join(&node.object_oid);
        fs::write(&cache, b"bytes").unwrap();
        let before = identity(&File::open(&cache).unwrap()).unwrap();
        let service = Arc::new(Service::new(
            git.clone(),
            Logger::new(Box::new(std::io::sink())),
        ));
        let validator = service.clone();
        let r = repo.clone();
        let n = node.clone();
        let p = cache.clone();
        let checking =
            thread::spawn(move || validator.validate_cache(&OpContext::background(), &r, &n, &p));
        verify_started.recv_timeout(Duration::from_secs(2)).unwrap();
        let replacement = repo.blob_cache_dir.join("replacement");
        fs::write(&replacement, b"other").unwrap();
        let future = SystemTime::now() + Duration::from_secs(5);
        let handle = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&replacement)
            .unwrap();
        handle
            .set_times(std::fs::FileTimes::new().set_modified(future))
            .unwrap();
        drop(handle);
        fs::rename(&replacement, &cache).unwrap();
        assert_ne!(identity(&File::open(&cache).unwrap()).unwrap(), before);
        verify_release.send(()).unwrap();
        assert_eq!(checking.join().unwrap().unwrap(), None);
        assert_eq!(git.verifies.load(Ordering::SeqCst), 1);
        service.stop();
    }
    #[test]
    fn stop_completes_waiters_and_joins_blocked_fetch_worker() {
        let (_fixture, _temp, repo, node, git, started, release_fetch, _verify, _release_verify) =
            gated_fixture();
        let service = Arc::new(Service::new(git, Logger::new(Box::new(std::io::sink()))));
        service.start(1);
        let key = Key(repo.id.clone(), node.object_oid.clone());
        let caller = service.clone();
        let r = repo.clone();
        let n = node.clone();
        let ensure = thread::spawn(move || caller.ensure(&OpContext::background(), &r, &n));
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        let second = service.clone();
        let r = repo.clone();
        let n = node.clone();
        let follower = thread::spawn(move || second.ensure(&OpContext::background(), &r, &n));
        wait_registered(&service, &key, 2);
        let stopper = service.clone();
        let (done_tx, done_rx) = mpsc::channel();
        let stop = thread::spawn(move || {
            stopper.stop();
            done_tx.send(()).unwrap();
        });
        assert_eq!(
            ensure.join().unwrap().unwrap_err().kind(),
            &ErrorKind::Stopped
        );
        assert_eq!(
            follower.join().unwrap().unwrap_err().kind(),
            &ErrorKind::Stopped
        );
        assert!(done_rx.recv_timeout(Duration::from_millis(100)).is_err());
        release_fetch.send(()).unwrap();
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        stop.join().unwrap();
        service.enqueue(super::tests::task(&repo.id, b"late", "later", 1, 1));
        assert_eq!(service.queue_depth(&repo.id), 0);
    }
}

#[cfg(test)]
mod boundary_tests {
    use super::*;
    use crate::{logging::Logger, model::Hydrator};
    use std::{
        fs,
        sync::{Arc, Weak, mpsc},
        time::Duration,
    };
    #[test]
    fn classify_priority_preserves_source_tiers_and_case() {
        assert_eq!(
            classify_priority(&model::clean_path(b"README.md")),
            PRIORITY_BOOTSTRAP
        );
        assert_eq!(
            classify_priority(&model::clean_path(b"src/main.rs")),
            PRIORITY_LIKELY_TEXT
        );
        assert_eq!(
            classify_priority(&model::clean_path(b"assets/logo.png")),
            PRIORITY_BINARY
        );
        assert_eq!(
            classify_priority(&model::clean_path(b"assets/logo.PNG")),
            PRIORITY_NEARBY_CODE
        );
    }
    #[test]
    fn unknown_size_cache_reads_are_bounded_and_preserve_oversized_cache() {
        let (_fixture, _temp, mut repo, mut node, git) = super::tests::fixture();
        node.size_state = SizeState::Unknown;
        node.size_bytes = 0;
        let service = Arc::new(Service::new(git, Logger::new(Box::new(std::io::sink()))));
        let path = repo.blob_cache_dir.join(&node.object_oid);
        fs::write(&path, b"cached bytes that exceed the caller bound").unwrap();
        let err = service
            .read_blob(&OpContext::background(), &repo, &node, 4)
            .unwrap_err();
        assert_eq!(err.kind(), &ErrorKind::BlobTooLarge);
        assert!(path.exists());
        fs::write(&path, b"binary\xffcontent").unwrap();
        let bytes = service
            .read_blob(&OpContext::background(), &repo, &node, 14)
            .unwrap();
        assert_eq!(bytes, b"binary\xffcontent");
        repo.blob_cache_dir = PathBuf::new();
    }
    #[test]
    fn queued_cache_hit_callback_can_reenter_queue_depth() {
        let (_fixture, _temp, repo, node, git) = super::tests::fixture();
        let service = Arc::new(Service::new(git, Logger::new(Box::new(std::io::sink()))));
        service.register_repo(repo.clone());
        fs::write(
            repo.blob_cache_dir.join(&node.object_oid),
            b"binary\xffcontent",
        )
        .unwrap();
        let weak: Weak<Service> = Arc::downgrade(&service);
        let (tx, rx) = mpsc::channel();
        service.set_on_hydrated(Arc::new(move |repo_id, oid, size| {
            let active = weak.upgrade().unwrap();
            let depth = active.queue_depth(&repo_id);
            tx.send((oid, size, depth)).unwrap();
        }));
        service.enqueue(super::tests::task(
            &repo.id,
            node.path.as_bytes(),
            &node.object_oid,
            PRIORITY_BOOTSTRAP,
            1,
        ));
        service.start(1);
        let (oid, size, depth) = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(oid, node.object_oid);
        assert_eq!(size, 14);
        assert_eq!(depth, 0);
        service.stop();
    }
}
#[cfg(test)]
mod source_inventory_tests {
    use super::concurrency_tests::gated_fixture;
    use super::*;
    use crate::{logging::Logger, model::Hydrator};
    use std::{fs, sync::Arc, thread, time::Duration};

    fn wait_for_verifiers(service: &Service, key: &Key, count: usize) {
        for _ in 0..400 {
            if service
                .inner
                .state
                .lock()
                .unwrap()
                .verify_waiters
                .len(&key_string(key))
                >= count
            {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("expected {count} verification waiters")
    }

    #[test]
    fn eight_unknown_size_callers_share_one_verification_and_no_fetch() {
        let (
            _fixture,
            _temp,
            repo,
            mut node,
            git,
            _fetch,
            _fetch_release,
            verify_started,
            verify_release,
        ) = gated_fixture();
        node.size_state = SizeState::Unknown;
        node.size_bytes = 0;
        fs::write(repo.blob_cache_dir.join(&node.object_oid), b"bytes").unwrap();
        let service = Arc::new(Service::new(
            git.clone(),
            Logger::new(Box::new(std::io::sink())),
        ));
        let key = Key(repo.id.clone(), node.object_oid.clone());
        let mut callers = Vec::new();
        for _ in 0..8 {
            let s = service.clone();
            let r = repo.clone();
            let n = node.clone();
            callers.push(thread::spawn(move || {
                s.ensure(&OpContext::background(), &r, &n)
            }));
        }
        verify_started.recv_timeout(Duration::from_secs(2)).unwrap();
        wait_for_verifiers(&service, &key, 8);
        verify_release.send(()).unwrap();
        for caller in callers {
            assert_eq!(caller.join().unwrap().unwrap().1, 5);
        }
        assert_eq!(git.verifies.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(git.fetches.load(std::sync::atomic::Ordering::SeqCst), 0);
        service.stop();
    }

    #[test]
    fn verification_error_keeps_cache_then_later_verification_accepts_it() {
        let (
            _fixture,
            _temp,
            repo,
            node,
            git,
            _fetch,
            _fetch_release,
            verify_started,
            verify_release,
        ) = gated_fixture();
        let path = repo.blob_cache_dir.join(&node.object_oid);
        fs::write(&path, b"bytes").unwrap();
        git.fail_verify
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let service = Arc::new(Service::new(
            git.clone(),
            Logger::new(Box::new(std::io::sink())),
        ));
        let first = service.clone();
        let r = repo.clone();
        let n = node.clone();
        let p = path.clone();
        let check =
            thread::spawn(move || first.validate_cache(&OpContext::background(), &r, &n, &p));
        verify_started.recv_timeout(Duration::from_secs(2)).unwrap();
        verify_release.send(()).unwrap();
        assert_eq!(check.join().unwrap().unwrap(), None);
        assert!(path.exists());
        git.fail_verify
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let second = service.clone();
        let r = repo.clone();
        let n = node.clone();
        let p = path.clone();
        let check =
            thread::spawn(move || second.validate_cache(&OpContext::background(), &r, &n, &p));
        verify_started.recv_timeout(Duration::from_secs(2)).unwrap();
        verify_release.send(()).unwrap();
        assert_eq!(check.join().unwrap().unwrap(), Some(5));
        assert!(path.exists());
        assert_eq!(git.verifies.load(std::sync::atomic::Ordering::SeqCst), 2);
        service.stop();
    }

    #[test]
    fn truncated_known_cache_refetches_exact_binary_contents() {
        let (
            _fixture,
            _temp,
            repo,
            node,
            git,
            fetch_started,
            fetch_release,
            _verify,
            _verify_release,
        ) = gated_fixture();
        let path = repo.blob_cache_dir.join(&node.object_oid);
        fs::write(&path, b"by").unwrap();
        let service = Arc::new(Service::new(git, Logger::new(Box::new(std::io::sink()))));
        service.start(1);
        let caller = service.clone();
        let r = repo.clone();
        let n = node.clone();
        let result = thread::spawn(move || caller.ensure(&OpContext::background(), &r, &n));
        fetch_started.recv_timeout(Duration::from_secs(2)).unwrap();
        fetch_release.send(()).unwrap();
        let (_, size) = result.join().unwrap().unwrap();
        assert_eq!(size, 5);
        assert_eq!(fs::read(path).unwrap(), b"bytes");
        service.stop();
    }

    #[test]
    fn invalid_unknown_cache_refetches_instead_of_returning_cache_bytes() {
        let (
            _fixture,
            _temp,
            repo,
            mut node,
            git,
            fetch_started,
            fetch_release,
            verify_started,
            verify_release,
        ) = gated_fixture();
        node.size_state = SizeState::Unknown;
        node.size_bytes = 0;
        let path = repo.blob_cache_dir.join(&node.object_oid);
        fs::write(&path, b"other").unwrap();
        let service = Arc::new(Service::new(
            git.clone(),
            Logger::new(Box::new(std::io::sink())),
        ));
        service.start(1);
        let caller = service.clone();
        let r = repo.clone();
        let n = node.clone();
        let result = thread::spawn(move || caller.ensure(&OpContext::background(), &r, &n));
        for _ in 0..2 {
            verify_started.recv_timeout(Duration::from_secs(2)).unwrap();
            verify_release.send(()).unwrap();
        }
        fetch_started.recv_timeout(Duration::from_secs(2)).unwrap();
        fetch_release.send(()).unwrap();
        assert_eq!(result.join().unwrap().unwrap().1, 5);
        assert_eq!(fs::read(path).unwrap(), b"bytes");
        assert_eq!(git.fetches.load(std::sync::atomic::Ordering::SeqCst), 1);
        service.stop();
    }

    #[test]
    fn changed_cache_identity_is_reverified_and_invalid_identity_refetched() {
        let (
            _fixture,
            _temp,
            repo,
            node,
            git,
            fetch_started,
            fetch_release,
            verify_started,
            verify_release,
        ) = gated_fixture();
        let path = repo.blob_cache_dir.join(&node.object_oid);
        fs::write(&path, b"bytes").unwrap();
        let service = Arc::new(Service::new(
            git.clone(),
            Logger::new(Box::new(std::io::sink())),
        ));
        let first = service.clone();
        let r = repo.clone();
        let n = node.clone();
        let result = thread::spawn(move || first.ensure(&OpContext::background(), &r, &n));
        verify_started.recv_timeout(Duration::from_secs(2)).unwrap();
        verify_release.send(()).unwrap();
        assert_eq!(result.join().unwrap().unwrap().1, 5);
        fs::write(&path, b"other").unwrap();
        let handle = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        handle
            .set_times(
                std::fs::FileTimes::new().set_modified(SystemTime::now() + Duration::from_secs(5)),
            )
            .unwrap();
        drop(handle);
        service.start(1);
        let second = service.clone();
        let r = repo.clone();
        let n = node.clone();
        let result = thread::spawn(move || second.ensure(&OpContext::background(), &r, &n));
        for _ in 0..2 {
            verify_started.recv_timeout(Duration::from_secs(2)).unwrap();
            verify_release.send(()).unwrap();
        }
        fetch_started.recv_timeout(Duration::from_secs(2)).unwrap();
        fetch_release.send(()).unwrap();
        assert_eq!(result.join().unwrap().unwrap().1, 5);
        assert_eq!(fs::read(path).unwrap(), b"bytes");
        assert_eq!(git.verifies.load(std::sync::atomic::Ordering::SeqCst), 3);
        service.stop();
    }

    #[test]
    fn queued_backlog_wakes_workers_until_all_objects_finish() {
        let (f, _temp, repo, _node, git, fetch_started, fetch_release, _vs, _vr) = gated_fixture();
        for i in 0..4 {
            f.write(format!("data-{i}"), format!("payload-{i}").as_bytes());
        }
        f.commit_all("four blobs");
        fs::create_dir_all(&repo.blob_cache_dir).unwrap();
        let service = Service::new(git.clone(), Logger::new(Box::new(std::io::sink())));
        let mut expected = Vec::new();
        for i in 0..4 {
            let file = format!("data-{i}");
            let oid = String::from_utf8(crate::test_support::git_fixture::run(
                &f.root,
                &["rev-parse", &format!("HEAD:{file}")],
            ))
            .unwrap()
            .trim()
            .to_owned();
            expected.push((oid.clone(), format!("payload-{i}").len()));
            service.enqueue(HydrationTask {
                repo_id: repo.id.clone(),
                path: model::clean_path(file.as_bytes()),
                object_oid: oid,
                size_state: SizeState::Known,
                size_bytes: format!("payload-{i}").len() as i64,
                priority: PRIORITY_LIKELY_TEXT,
                reason: String::new(),
                enqueued_at: SystemTime::now(),
            });
        }
        service.register_repo(repo.clone());
        service.start(4);
        for _ in 0..4 {
            fetch_started.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        for _ in 0..4 {
            fetch_release.send(()).unwrap();
        }
        for _ in 0..600 {
            let state = service.inner.state.lock().unwrap();
            if state.queue.is_empty() && state.active.is_empty() {
                break;
            }
            drop(state);
            thread::sleep(Duration::from_millis(10));
        }
        let state = service.inner.state.lock().unwrap();
        assert!(
            state.queue.is_empty() && state.active.is_empty(),
            "workers did not drain the backlog"
        );
        drop(state);
        for (oid, size) in expected {
            assert_eq!(
                fs::metadata(repo.blob_cache_dir.join(oid)).unwrap().len() as usize,
                size
            );
        }
        assert_eq!(git.fetches.load(std::sync::atomic::Ordering::SeqCst), 4);
        service.stop();
    }

    #[test]
    fn short_exact_cache_read_is_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("short");
        fs::write(&path, b"short").unwrap();
        let mut file = fs::File::open(path).unwrap();
        let error = read_bounded(&mut file, 10, 20).unwrap_err();
        assert!(error.to_string().contains("short cache read"));
    }

    #[test]
    fn oversized_cache_bypasses_verify_and_preserves_file() {
        let (
            _fixture,
            _temp,
            repo,
            mut node,
            git,
            _fetch,
            _fetch_release,
            _verify,
            _verify_release,
        ) = gated_fixture();
        node.size_state = SizeState::Unknown;
        node.size_bytes = 0;
        let path = repo.blob_cache_dir.join(&node.object_oid);
        fs::write(&path, b"a cached object larger than the requested bound").unwrap();
        let original = fs::read(&path).unwrap();
        let service = Arc::new(Service::new(
            git.clone(),
            Logger::new(Box::new(std::io::sink())),
        ));
        assert_eq!(
            service
                .read_blob(&OpContext::background(), &repo, &node, 4)
                .unwrap_err()
                .kind(),
            &ErrorKind::BlobTooLarge
        );
        assert_eq!(git.reads.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(git.verifies.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(fs::read(path).unwrap(), original);
        service.stop();
    }
}
#[cfg(test)]
mod source_inventory_extra_tests {
    use super::concurrency_tests::gated_fixture;
    use super::*;
    use crate::model::Hydrator;
    use std::thread;

    #[test]
    fn verifier_pool_keeps_a_fixed_number_of_join_handles() {
        let (
            fixture,
            _temp,
            repo,
            node,
            git,
            _fetch,
            _fetch_release,
            verify_started,
            verify_release,
        ) = gated_fixture();
        for i in 1..3 {
            fixture.write(
                format!("verify-{i}"),
                format!("verify bytes {i}").as_bytes(),
            );
        }
        fixture.commit_all("more verifier blobs");
        let mut nodes = vec![node];
        for i in 1..3 {
            let path = format!("verify-{i}");
            let oid = String::from_utf8(crate::test_support::git_fixture::run(
                &fixture.root,
                &["rev-parse", &format!("HEAD:{path}")],
            ))
            .unwrap()
            .trim()
            .to_owned();
            let bytes = format!("verify bytes {i}");
            nodes.push(BaseNode {
                repo_id: repo.id.clone(),
                path: model::clean_path(path.as_bytes()),
                node_type: model::NodeType::File,
                mode: 0o100644,
                object_oid: oid,
                size_state: SizeState::Known,
                size_bytes: bytes.len() as i64,
            });
        }
        for node in &nodes {
            let bytes = if node.path.as_bytes() == b"blob.bin" {
                b"bytes".to_vec()
            } else {
                let path = std::str::from_utf8(node.path.as_bytes()).unwrap();
                format!("verify bytes {}", path.strip_prefix("verify-").unwrap()).into_bytes()
            };
            fs::write(repo.blob_cache_dir.join(&node.object_oid), bytes).unwrap();
        }
        let service = Arc::new(Service::new(
            git.clone(),
            Logger::new(Box::new(std::io::sink())),
        ));
        let fixed_handles = service.inner.joins.lock().unwrap().len();
        assert_eq!(fixed_handles, VERIFY_WORKERS);

        let callers: Vec<_> = nodes
            .into_iter()
            .map(|node| {
                let caller = service.clone();
                let repo = repo.clone();
                thread::spawn(move || caller.ensure(&OpContext::background(), &repo, &node))
            })
            .collect();
        for _ in 0..VERIFY_WORKERS {
            verify_started.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        thread::sleep(Duration::from_millis(50));
        assert_eq!(
            git.verifies.load(std::sync::atomic::Ordering::SeqCst),
            VERIFY_WORKERS
        );
        assert_eq!(service.inner.joins.lock().unwrap().len(), fixed_handles);

        let (stopped_tx, stopped_rx) = mpsc::channel();
        let stopping = service.clone();
        let stop = thread::spawn(move || {
            stopping.stop();
            stopped_tx.send(()).unwrap();
        });
        for caller in callers {
            assert_eq!(
                caller.join().unwrap().unwrap_err().kind(),
                &ErrorKind::Stopped
            );
        }
        assert!(
            stopped_rx.try_recv().is_err(),
            "stop returned before joining verifiers"
        );
        for _ in 0..VERIFY_WORKERS {
            verify_release.send(()).unwrap();
        }
        stopped_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        stop.join().unwrap();
        assert_eq!(
            git.verifies.load(std::sync::atomic::Ordering::SeqCst),
            VERIFY_WORKERS
        );
        assert!(service.inner.joins.lock().unwrap().is_empty());
    }

    #[test]
    fn valid_known_cache_hit_skips_fetch() {
        let (
            _fixture,
            _temp,
            repo,
            node,
            git,
            _fetch,
            _fetch_release,
            verify_started,
            verify_release,
        ) = gated_fixture();
        let path = repo.blob_cache_dir.join(&node.object_oid);
        fs::write(&path, b"bytes").unwrap();
        let service = Arc::new(Service::new(
            git.clone(),
            Logger::new(Box::new(std::io::sink())),
        ));
        let caller = service.clone();
        let r = repo.clone();
        let n = node.clone();
        let result = thread::spawn(move || caller.ensure(&OpContext::background(), &r, &n));
        verify_started.recv_timeout(Duration::from_secs(2)).unwrap();
        verify_release.send(()).unwrap();
        assert_eq!(result.join().unwrap().unwrap().1, 5);
        assert_eq!(git.fetches.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(fs::read(path).unwrap(), b"bytes");
        service.stop();
    }

    #[test]
    fn missing_unknown_size_blob_uses_bounded_git_read_without_cache_write() {
        let (
            _fixture,
            _temp,
            repo,
            mut node,
            git,
            _fetch,
            _fetch_release,
            _verify,
            _verify_release,
        ) = gated_fixture();
        node.size_state = SizeState::Unknown;
        node.size_bytes = 0;
        let path = repo.blob_cache_dir.join(&node.object_oid);
        let service = Service::new(git.clone(), Logger::new(Box::new(std::io::sink())));
        assert_eq!(
            service
                .read_blob(&OpContext::background(), &repo, &node, 4)
                .unwrap_err()
                .kind(),
            &ErrorKind::BlobTooLarge
        );
        assert_eq!(git.reads.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(!path.exists());
        service.stop();
    }
}
