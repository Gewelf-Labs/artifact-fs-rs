//! Persistent, per-repository `git cat-file --batch` workers.

use crate::model::{Error, ErrorKind, OpContext};
use std::sync::atomic::AtomicUsize;
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use super::{process, unique_sibling, valid_oid};

static NEXT_WORKER_ID: AtomicUsize = AtomicUsize::new(1);

pub(super) struct PoolManager {
    state: Mutex<ManagerState>,
}

struct ManagerState {
    max_size: usize,
    closed: bool,
    pools: HashMap<PathBuf, Arc<BatchPool>>,
}

impl PoolManager {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(ManagerState {
                max_size: 4,
                closed: false,
                pools: HashMap::new(),
            }),
        }
    }

    pub(super) fn get(&self, git_dir: &Path) -> Result<Arc<BatchPool>, Error> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.closed {
            return Err(Error::new(ErrorKind::Other, "git store closed"));
        }
        let max_size = state.max_size;
        Ok(state
            .pools
            .entry(git_dir.to_owned())
            .or_insert_with(|| Arc::new(BatchPool::new(git_dir.to_owned(), max_size)))
            .clone())
    }

    pub(super) fn set_max_size(&self, n: i64) {
        if n <= 0 {
            return;
        }
        let pools = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if state.closed {
                return;
            }
            state.max_size = n as usize;
            state.pools.values().cloned().collect::<Vec<_>>()
        };
        for pool in pools {
            pool.set_max_size(n as usize);
        }
    }

    pub(super) fn invalidate(&self, git_dir: &Path) {
        let pool = self
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pools
            .remove(git_dir);
        if let Some(pool) = pool {
            pool.close_all();
        }
    }

    pub(super) fn close(&self) {
        let pools = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if state.closed {
                return;
            }
            state.closed = true;
            std::mem::take(&mut state.pools)
                .into_values()
                .collect::<Vec<_>>()
        };
        for pool in pools {
            pool.close_all();
        }
    }
}

impl Drop for PoolManager {
    fn drop(&mut self) {
        self.close();
    }
}

pub(super) struct BatchPool {
    git_dir: PathBuf,
    state: Mutex<PoolState>,
    changed: Condvar,
}

struct PoolState {
    max_size: usize,
    creating: usize,
    closed: bool,
    all: HashMap<usize, Arc<BatchWorker>>,
    free: Vec<Arc<BatchWorker>>,
}

impl BatchPool {
    fn new(git_dir: PathBuf, max_size: usize) -> Self {
        Self {
            git_dir,
            state: Mutex::new(PoolState {
                max_size,
                creating: 0,
                closed: false,
                all: HashMap::new(),
                free: Vec::new(),
            }),
            changed: Condvar::new(),
        }
    }

    fn acquire(self: &Arc<Self>, ctx: &OpContext) -> Result<BatchLease, Error> {
        loop {
            ctx.check()?;
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if state.closed {
                return Err(Error::new(ErrorKind::Other, "git batch pool closed"));
            }
            if let Some(worker) = state.free.pop() {
                drop(state);
                if worker.alive() {
                    return Ok(BatchLease::new(self.clone(), worker));
                }
                self.discard(worker);
                continue;
            }
            if state.all.len() + state.creating < state.max_size {
                state.creating += 1;
                drop(state);
                let result = BatchWorker::start(&self.git_dir);
                let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
                state.creating -= 1;
                match result {
                    Ok(worker) if !state.closed => {
                        state.all.insert(worker.id(), worker.clone());
                        self.changed.notify_all();
                        return Ok(BatchLease::new(self.clone(), worker));
                    }
                    Ok(worker) => {
                        self.changed.notify_all();
                        drop(state);
                        let _ = worker.kill();
                        return Err(Error::new(ErrorKind::Other, "git batch pool closed"));
                    }
                    Err(error) => {
                        self.changed.notify_all();
                        return Err(error);
                    }
                }
            }
            let (next, _) = self
                .changed
                .wait_timeout(state, Duration::from_millis(25))
                .unwrap_or_else(|p| p.into_inner());
            drop(next);
        }
    }

    fn release(&self, worker: Arc<BatchWorker>, discard: bool) {
        if discard || !worker.alive() {
            self.discard(worker);
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if !state.closed && state.all.len() <= state.max_size {
            state.free.push(worker);
            self.changed.notify_all();
            return;
        }
        state.all.remove(&worker.id());
        self.changed.notify_all();
        drop(state);
        let _ = worker.close();
    }

    fn discard(&self, worker: Arc<BatchWorker>) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.all.remove(&worker.id());
        state
            .free
            .retain(|candidate| !Arc::ptr_eq(candidate, &worker));
        self.changed.notify_all();
        drop(state);
        let _ = worker.kill();
    }

    fn close_all(&self) {
        let workers = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if state.closed {
                return;
            }
            state.closed = true;
            state.free.clear();
            self.changed.notify_all();
            state.all.values().cloned().collect::<Vec<_>>()
        };
        for worker in workers {
            let _ = worker.kill();
        }
    }

    fn set_max_size(&self, n: usize) {
        let extras = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.max_size = n;
            let mut extras = Vec::new();
            while state.all.len() > n {
                let Some(worker) = state.free.pop() else {
                    break;
                };
                state.all.remove(&worker.id());
                extras.push(worker);
            }
            self.changed.notify_all();
            extras
        };
        for worker in extras {
            let _ = worker.close();
        }
    }
}

struct BatchLease {
    pool: Arc<BatchPool>,
    worker: Arc<BatchWorker>,
    discard: bool,
}

impl BatchLease {
    fn new(pool: Arc<BatchPool>, worker: Arc<BatchWorker>) -> Self {
        Self {
            pool,
            worker,
            discard: false,
        }
    }
    fn worker(&self) -> Arc<BatchWorker> {
        self.worker.clone()
    }
    fn discard(&mut self) {
        self.discard = true;
    }
}

impl Drop for BatchLease {
    fn drop(&mut self) {
        self.pool.release(self.worker.clone(), self.discard);
    }
}

struct BatchWorker {
    id: usize,
    child: Mutex<Child>,
    io: Mutex<BatchIo>,
    shutdown: Mutex<()>,
    dead: AtomicBool,
}

struct BatchIo {
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl BatchWorker {
    fn start(git_dir: &Path) -> Result<Arc<Self>, Error> {
        let mut command = Command::new("git");
        command
            .args(["cat-file", "--batch"])
            .env("GIT_DIR", git_dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        process::configure(&mut command);
        let mut child = command.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| Error::new(ErrorKind::Other, "git batch stdin was not piped"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| Error::new(ErrorKind::Other, "git batch stdout was not piped"))?;
        let worker = Arc::new(Self {
            id: NEXT_WORKER_ID.fetch_add(1, Ordering::Relaxed),
            child: Mutex::new(child),
            io: Mutex::new(BatchIo {
                stdin: Some(stdin),
                stdout: BufReader::with_capacity(256 * 1024, stdout),
            }),
            shutdown: Mutex::new(()),
            dead: AtomicBool::new(false),
        });
        Ok(worker)
    }

    fn id(&self) -> usize {
        self.id
    }

    fn alive(&self) -> bool {
        if self.dead.load(Ordering::Acquire) {
            return false;
        }
        let mut child = self.child.lock().unwrap_or_else(|p| p.into_inner());
        match child.try_wait() {
            Ok(None) => true,
            _ => {
                self.dead.store(true, Ordering::Release);
                false
            }
        }
    }

    fn kill(&self) -> Result<(), Error> {
        let _shutdown = self.shutdown.lock().unwrap_or_else(|p| p.into_inner());
        if self.dead.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut child = self.child.lock().unwrap_or_else(|p| p.into_inner());
        let kill = process::kill_group(&mut child).err().map(Error::filesystem);
        let wait = child.wait().err().map(Error::filesystem);
        self.dead.store(true, Ordering::Release);
        match (kill, wait) {
            (None, None) => Ok(()),
            (Some(error), None) | (None, Some(error)) => Err(error),
            (Some(primary), Some(secondary)) => Err(Error::combine(primary, secondary)),
        }
    }

    fn close(&self) -> Result<(), Error> {
        let _shutdown = self.shutdown.lock().unwrap_or_else(|p| p.into_inner());
        if self.dead.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut io = self.io.lock().unwrap_or_else(|p| p.into_inner());
        io.stdin.take();
        drop(io);
        let mut child = self.child.lock().unwrap_or_else(|p| p.into_inner());
        let result = child.wait().map(|_| ()).map_err(Error::filesystem);
        self.dead.store(true, Ordering::Release);
        result
    }

    fn fetch_to_file(&self, oid: &str, dst: &Path) -> Result<i64, Error> {
        let size = {
            let mut io = self.io.lock().unwrap_or_else(|p| p.into_inner());
            self.request_header(&mut io, oid)?
        };
        let temp = unique_sibling(dst);
        let result = (|| -> Result<i64, Error> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)?;
            let copied = {
                let mut io = self.io.lock().unwrap_or_else(|p| p.into_inner());
                io.stdin.as_mut().ok_or_else(|| {
                    Error::new(ErrorKind::Other, "git batch process is not running")
                })?;
                let mut limited = (&mut io.stdout).take(size);
                let copied = std::io::copy(&mut limited, &mut file)?;
                if copied != size {
                    return Err(Error::new(
                        ErrorKind::Other,
                        format!("short batch read: got {copied}, want {size}"),
                    ));
                }
                let mut delimiter = [0u8; 1];
                io.stdout.read_exact(&mut delimiter)?;
                if delimiter[0] != b'\n' {
                    return Err(Error::new(
                        ErrorKind::Other,
                        "invalid git batch content delimiter",
                    ));
                }
                copied
            };
            file.sync_all()?;
            drop(file);
            fs::rename(&temp, dst)?;
            Ok(copied as i64)
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }

    fn read_blob(&self, oid: &str, max: i64) -> Result<Vec<u8>, Error> {
        let mut io = self.io.lock().unwrap_or_else(|p| p.into_inner());
        let size = self.request_header(&mut io, oid)?;
        if size > max as u64 || size > (i64::MAX - 1) as u64 {
            return Err(Error::blob_too_large());
        }
        let mut data = vec![0u8; size as usize];
        io.stdout.read_exact(&mut data)?;
        let mut delimiter = [0u8; 1];
        io.stdout.read_exact(&mut delimiter)?;
        if delimiter[0] != b'\n' {
            return Err(Error::new(
                ErrorKind::Other,
                "invalid git batch content delimiter",
            ));
        }
        Ok(data)
    }

    fn request_header(&self, io: &mut BatchIo, oid: &str) -> Result<u64, Error> {
        if !valid_oid(oid) {
            return Err(Error::new(ErrorKind::Other, "invalid Git object ID"));
        }
        let stdin = io
            .stdin
            .as_mut()
            .ok_or_else(|| Error::new(ErrorKind::Other, "git batch process is not running"))?;
        stdin.write_all(oid.as_bytes())?;
        stdin.write_all(b"\n")?;
        stdin.flush()?;

        let mut header = Vec::with_capacity(128);
        let read = (&mut io.stdout).take(1024).read_until(b'\n', &mut header)?;
        if read == 0 || header.last() != Some(&b'\n') {
            return Err(Error::new(
                ErrorKind::Other,
                "incomplete git batch response header",
            ));
        }
        header.pop();
        let text = std::str::from_utf8(&header)
            .map_err(|_| Error::new(ErrorKind::Other, "non-UTF-8 git batch response header"))?;
        let fields = text.split_ascii_whitespace().collect::<Vec<_>>();
        if fields.len() >= 2 && fields[1] == "missing" {
            return Err(Error::new(
                ErrorKind::Other,
                format!("Git object {oid} is missing"),
            ));
        }
        if fields.len() != 3 || !fields[0].eq_ignore_ascii_case(oid) || fields[1] != "blob" {
            return Err(Error::new(
                ErrorKind::Other,
                "unexpected git batch response header",
            ));
        }
        fields[2]
            .parse::<u64>()
            .map_err(|_| Error::new(ErrorKind::Other, "invalid git batch object size"))
    }
}

impl Drop for BatchWorker {
    fn drop(&mut self) {
        let _ = self.kill();
    }
}

pub(super) fn blob_to_cache(
    ctx: &OpContext,
    pool: Arc<BatchPool>,
    oid: &str,
    dst: &Path,
) -> Result<i64, Error> {
    run_with_retry(
        ctx,
        pool,
        oid.to_owned(),
        dst.to_owned(),
        |worker, oid, dst| worker.fetch_to_file(oid, dst),
    )
}

pub(super) fn read_blob(
    ctx: &OpContext,
    pool: Arc<BatchPool>,
    oid: &str,
    max: i64,
) -> Result<Vec<u8>, Error> {
    let mut attempt = 0;
    loop {
        let lease = pool.acquire(ctx)?;
        let worker = lease.worker();
        let operation_worker = worker.clone();
        let (send, receive) = mpsc::channel();
        let oid = oid.to_owned();
        thread::spawn(move || {
            let mut lease = lease;
            let result = operation_worker.read_blob(&oid, max);
            if result.is_err() {
                lease.discard();
            }
            let _ = send.send((lease, result));
        });
        match wait_operation(ctx, &worker, receive)? {
            (lease, Ok(data)) => {
                drop(lease);
                return Ok(data);
            }
            (lease, Err(error)) => {
                drop(lease);
                if error.kind() == &ErrorKind::BlobTooLarge || ctx.check().is_err() || attempt >= 1
                {
                    return Err(ctx.check().err().unwrap_or(error));
                }
                attempt += 1;
            }
        }
    }
}

fn run_with_retry<T: Send + 'static>(
    ctx: &OpContext,
    pool: Arc<BatchPool>,
    oid: String,
    dst: PathBuf,
    operation: impl Fn(&BatchWorker, &str, &Path) -> Result<T, Error> + Send + 'static + Copy,
) -> Result<T, Error> {
    let mut attempt = 0;
    loop {
        let lease = pool.acquire(ctx)?;
        let worker = lease.worker();
        let operation_worker = worker.clone();
        let (send, receive) = mpsc::channel();
        let oid = oid.clone();
        let dst = dst.clone();
        thread::spawn(move || {
            let mut lease = lease;
            let result = operation(&operation_worker, &oid, &dst);
            if result.is_err() {
                lease.discard();
            }
            let _ = send.send((lease, result));
        });
        match wait_operation(ctx, &worker, receive)? {
            (lease, Ok(value)) => {
                drop(lease);
                return Ok(value);
            }
            (lease, Err(error)) => {
                drop(lease);
                if ctx.check().is_err() || attempt >= 1 {
                    return Err(ctx.check().err().unwrap_or(error));
                }
                attempt += 1;
            }
        }
    }
}

fn wait_operation<T>(
    ctx: &OpContext,
    worker: &Arc<BatchWorker>,
    receive: mpsc::Receiver<T>,
) -> Result<T, Error> {
    loop {
        match receive.recv_timeout(Duration::from_millis(10)) {
            Ok(result) => return Ok(result),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(Error::new(
                    ErrorKind::Other,
                    "git batch worker exited unexpectedly",
                ));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Err(cancelled) = ctx.check() {
                    let kill = worker.kill().err();
                    // Killing the process closes the batch pipes and wakes the blocked I/O.
                    // Wait for the lease-owning worker thread to relinquish pool capacity.
                    let _ = receive.recv();
                    return Err(
                        kill.map_or(cancelled.clone(), |error| Error::combine(cancelled, error))
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::git_fixture::GitFixture;

    #[test]
    fn pool_enforces_capacity_and_reuses_released_workers() {
        let fixture = GitFixture::new();
        let pool = Arc::new(BatchPool::new(fixture.git_dir.clone(), 2));
        let first = pool.acquire(&OpContext::background()).unwrap();
        let second = pool.acquire(&OpContext::background()).unwrap();
        let first_id = first.worker.id();
        let second_id = second.worker.id();
        assert_ne!(first_id, second_id);

        let (send, receive) = mpsc::channel();
        let waiting_pool = pool.clone();
        let waiter = thread::spawn(move || {
            let lease = waiting_pool.acquire(&OpContext::background()).unwrap();
            send.send(lease.worker.id()).unwrap();
        });
        assert!(receive.recv_timeout(Duration::from_millis(100)).is_err());
        drop(first);
        let reused_id = receive.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(reused_id == first_id || reused_id == second_id);
        drop(second);
        waiter.join().unwrap();
    }

    #[test]
    fn resizing_closes_idle_excess_and_close_rejects_new_acquires() {
        let fixture = GitFixture::new();
        let pool = Arc::new(BatchPool::new(fixture.git_dir.clone(), 3));
        let first = pool.acquire(&OpContext::background()).unwrap();
        let second = pool.acquire(&OpContext::background()).unwrap();
        let third = pool.acquire(&OpContext::background()).unwrap();
        drop(first);
        drop(second);
        pool.set_max_size(1);
        assert_eq!(pool.state.lock().unwrap().all.len(), 1);
        drop(third);
        pool.close_all();
        assert!(pool.acquire(&OpContext::background()).is_err());
    }

    #[test]
    fn close_wakes_waiting_pool_acquisitions() {
        let fixture = GitFixture::new();
        let pool = Arc::new(BatchPool::new(fixture.git_dir.clone(), 1));
        let lease = pool.acquire(&OpContext::background()).unwrap();
        let waiting_pool = pool.clone();
        let waiter = thread::spawn(move || waiting_pool.acquire(&OpContext::background()));
        thread::sleep(Duration::from_millis(50));
        pool.close_all();
        assert!(waiter.join().unwrap().is_err());
        drop(lease);
    }

    #[test]
    fn manager_resizes_existing_pools_and_close_is_idempotent() {
        let fixture = GitFixture::new();
        let manager = PoolManager::new();
        let pool = manager.get(&fixture.git_dir).unwrap();
        let first = pool.acquire(&OpContext::background()).unwrap();
        let second = pool.acquire(&OpContext::background()).unwrap();
        drop(first);
        drop(second);
        manager.set_max_size(1);
        assert_eq!(pool.state.lock().unwrap().max_size, 1);
        assert_eq!(pool.state.lock().unwrap().all.len(), 1);
        manager.close();
        manager.close();
        assert!(manager.get(&fixture.git_dir).is_err());
        manager.set_max_size(8);
        assert_eq!(pool.state.lock().unwrap().max_size, 1);
    }

    #[test]
    fn cancelled_waiter_does_not_steal_a_full_capacity_slot() {
        let fixture = GitFixture::new();
        let pool = Arc::new(BatchPool::new(fixture.git_dir.clone(), 1));
        let held = pool.acquire(&OpContext::background()).unwrap();
        let ctx = OpContext::background().with_timeout(Duration::from_millis(60));
        assert!(matches!(
            pool.acquire(&ctx),
            Err(ref error) if error.is_deadline_exceeded()
        ));
        assert_eq!(pool.state.lock().unwrap().all.len(), 1);
        drop(held);
    }
}
