//! Repository lifecycle service.

use crate::{
    gitstore,
    logging::Logger,
    model::{self, Error, OpContext, Registry},
    registry,
};
#[cfg(unix)]
use std::path::Path;
use std::time::Duration;
use std::{
    path::PathBuf,
    sync::{
        RwLock,
        atomic::{AtomicUsize, Ordering},
    },
};

pub const DEFAULT_HYDRATION_CONCURRENCY: usize = 4;
#[cfg(unix)]
const REPO_LOCK_RETRY: Duration = Duration::from_millis(25);

/// Owns persistent configuration and the Git command service for repository lifecycles.
pub struct Service {
    root: PathBuf,
    mount_root: RwLock<PathBuf>,
    hydration_concurrency: AtomicUsize,
    pub(crate) registry: registry::Store,
    git: gitstore::Store,
}

impl Service {
    pub fn new(ctx: &OpContext, root: PathBuf, logger: Logger) -> Result<Self, Error> {
        let registry = registry::Store::open(ctx, &root.join("config").join("repos.sqlite"))?;
        let git = gitstore::Store::new(logger);
        git.set_batch_pool_size(DEFAULT_HYDRATION_CONCURRENCY as i64);
        Ok(Self {
            root,
            mount_root: RwLock::new(PathBuf::new()),
            hydration_concurrency: AtomicUsize::new(0),
            registry,
            git,
        })
    }

    pub fn set_mount_root(&self, root: PathBuf) {
        if !root.as_os_str().is_empty() {
            *self
                .mount_root
                .write()
                .unwrap_or_else(|poison| poison.into_inner()) = root;
        }
    }

    pub fn set_hydration_concurrency(&self, workers: usize) {
        if workers > 0 {
            self.hydration_concurrency.store(workers, Ordering::Release);
            self.git.set_batch_pool_size(workers as i64);
        }
    }

    pub fn hydration_workers(&self) -> usize {
        let configured = self.hydration_concurrency.load(Ordering::Acquire);
        if configured > 0 {
            configured
        } else {
            DEFAULT_HYDRATION_CONCURRENCY
        }
    }

    pub fn list_repos(&self, ctx: &OpContext) -> Result<Vec<model::RepoConfig>, Error> {
        self.registry.list_repos(ctx)
    }

    pub fn fill_paths(&self, cfg: &mut model::RepoConfig) {
        if cfg.mount_root.as_os_str().is_empty() {
            let configured = self
                .mount_root
                .read()
                .unwrap_or_else(|poison| poison.into_inner());
            cfg.mount_root = if configured.as_os_str().is_empty() {
                self.root.join("mnt")
            } else {
                configured.clone()
            };
        }
        if cfg.mount_path.as_os_str().is_empty() {
            cfg.mount_path = cfg.mount_root.join(&cfg.name);
        }
        if cfg.git_dir.as_os_str().is_empty() {
            cfg.git_dir = self.root.join("repos").join(&cfg.id.0).join("git");
        }
        if cfg.overlay_dir.as_os_str().is_empty() {
            cfg.overlay_dir = self.root.join("overlays").join(&cfg.id.0);
        }
        if cfg.blob_cache_dir.as_os_str().is_empty() {
            cfg.blob_cache_dir = self.root.join("cache").join("blobs").join(&cfg.id.0);
        }
        if cfg.meta_db_path.as_os_str().is_empty() {
            cfg.meta_db_path = self.root.join("meta").join(format!("{}.sqlite", cfg.id.0));
        }
        if cfg.overlay_db_path.as_os_str().is_empty() {
            cfg.overlay_db_path = cfg.overlay_dir.join("meta.sqlite");
        }
    }

    /// Apply source-compatible registration defaults before storing a repository.
    pub fn prepare_config_defaults(&self, cfg: &mut model::RepoConfig) -> Result<(), Error> {
        model::validate_repo_name(&cfg.name)?;
        normalize_source_config(cfg)?;
        if cfg.id.0.is_empty() {
            cfg.id = model::RepoId(cfg.name.clone());
        }
        if cfg.refresh_interval.is_zero() {
            cfg.refresh_interval = Duration::from_secs(30);
        }
        self.fill_paths(cfg);
        Ok(())
    }

    #[allow(dead_code)] // Used by the preparation lifecycle slice in M6 Task 2.
    pub(crate) fn with_repo_config_lock<T>(
        &self,
        ctx: &OpContext,
        repo_name: &str,
        operation: impl FnOnce() -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.with_repo_lock(ctx, repo_name, ".lock", operation)
    }

    #[allow(dead_code)] // Used by the preparation lifecycle slice in M6 Task 2.
    pub(crate) fn with_repo_prepare_lock<T>(
        &self,
        ctx: &OpContext,
        repo_name: &str,
        operation: impl FnOnce() -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.with_repo_lock(ctx, repo_name, ".prepare.lock", operation)
    }

    #[allow(dead_code)] // Shared implementation for the two advisory lock scopes.
    fn with_repo_lock<T>(
        &self,
        ctx: &OpContext,
        repo_name: &str,
        suffix: &str,
        operation: impl FnOnce() -> Result<T, Error>,
    ) -> Result<T, Error> {
        model::validate_repo_name(repo_name)?;
        #[cfg(unix)]
        {
            let lock_dir = self.root.join("config").join("locks");
            std::fs::create_dir_all(&lock_dir)?;
            let path = lock_dir.join(format!("{repo_name}{suffix}"));
            let _lock = acquire_advisory_lock(ctx, &path)?;
            operation()
        }
        #[cfg(not(unix))]
        {
            let _ = (ctx, operation, suffix);
            Err(Error::new(
                model::ErrorKind::Other,
                "advisory repository locks are unsupported on this platform",
            ))
        }
    }

    pub fn close(&self) -> Result<(), Error> {
        self.git.close();
        self.registry.close()
    }
}

fn normalize_source_config(cfg: &mut model::RepoConfig) -> Result<(), Error> {
    cfg.branch = cfg.branch.trim().to_owned();
    if cfg.branch.is_empty() {
        cfg.branch = "refs/heads/main".to_owned();
    } else if !cfg.branch.starts_with("refs/") {
        cfg.branch = format!("refs/heads/{}", cfg.branch);
    }
    cfg.required_commit = cfg.required_commit.trim().to_ascii_lowercase();
    if cfg.history_depth < 0 {
        return Err(Error::new(
            model::ErrorKind::Other,
            "--depth must not be negative",
        ));
    }
    if cfg.required_commit.is_empty() {
        return Ok(());
    }
    if !matches!(cfg.required_commit.len(), 40 | 64) {
        return Err(Error::new(
            model::ErrorKind::Other,
            "--require-commit must be a full 40- or 64-character commit OID",
        ));
    }
    if !cfg
        .required_commit
        .bytes()
        .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(Error::new(
            model::ErrorKind::Other,
            "--require-commit must be hexadecimal",
        ));
    }
    Ok(())
}

#[cfg(unix)]
struct AdvisoryLock(std::fs::File);

#[cfg(unix)]
impl Drop for AdvisoryLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // Closing also releases flock, but explicit unlock makes the scope clear.
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

#[cfg(unix)]
fn acquire_advisory_lock(ctx: &OpContext, path: &Path) -> Result<AdvisoryLock, Error> {
    use std::{fs::OpenOptions, os::fd::AsRawFd, os::unix::fs::OpenOptionsExt};
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    loop {
        ctx.check()?;
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result == 0 {
            return Ok(AdvisoryLock(file));
        }
        let error = std::io::Error::last_os_error();
        if !matches!(error.raw_os_error(), Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN)
        {
            return Err(Error::filesystem(error));
        }
        std::thread::sleep(REPO_LOCK_RETRY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        logging::Logger,
        model::{OpContext, Registry, RepoConfig, RepoId},
    };
    #[cfg(unix)]
    use std::sync::Arc;
    use std::{io, path::PathBuf, time::Duration};

    fn service(root: &std::path::Path) -> Service {
        Service::new(
            &OpContext::background(),
            root.to_path_buf(),
            Logger::new(Box::new(io::sink())),
        )
        .unwrap()
    }
    fn config() -> RepoConfig {
        RepoConfig {
            id: RepoId("repo-id".into()),
            name: "repo".into(),
            mount_root: PathBuf::new(),
            mount_path: PathBuf::new(),
            remote_url: "https://example.test/repo".into(),
            remote_url_redacted: "https://example.test/repo".into(),
            branch: "main".into(),
            refresh_interval: Duration::from_secs(30),
            git_dir: PathBuf::new(),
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
        }
    }

    #[test]
    fn constructor_lists_persisted_repositories_and_fills_distinct_roots() {
        let temp = tempfile::tempdir().unwrap();
        let svc = service(temp.path());
        let mut cfg = config();
        svc.prepare_config_defaults(&mut cfg).unwrap();
        assert_eq!(cfg.mount_root, temp.path().join("mnt"));
        assert_eq!(cfg.mount_path, temp.path().join("mnt").join("repo"));
        assert_eq!(cfg.git_dir, temp.path().join("repos/repo-id/git"));
        assert_eq!(cfg.overlay_dir, temp.path().join("overlays/repo-id"));
        assert_eq!(cfg.blob_cache_dir, temp.path().join("cache/blobs/repo-id"));
        assert_eq!(cfg.meta_db_path, temp.path().join("meta/repo-id.sqlite"));
        assert_eq!(
            cfg.overlay_db_path,
            temp.path().join("overlays/repo-id/meta.sqlite")
        );
        svc.set_mount_root(temp.path().join("separate-mount-root"));
        let mut overridden = config();
        overridden.id = RepoId(String::new());
        overridden.name = "other".into();
        svc.prepare_config_defaults(&mut overridden).unwrap();
        assert_eq!(
            overridden.mount_root,
            temp.path().join("separate-mount-root")
        );
        assert_eq!(overridden.git_dir, temp.path().join("repos/other/git"));

        svc.registry
            .add_repo(&OpContext::background(), cfg.clone())
            .unwrap();
        let reopened = service(temp.path());
        let persisted = reopened.list_repos(&OpContext::background()).unwrap();
        assert_eq!(persisted.len(), 1);
        assert_eq!(persisted[0].id, cfg.id);
        assert_eq!(persisted[0].mount_path, cfg.mount_path);
        assert_eq!(persisted[0].git_dir, cfg.git_dir);
        assert!(!persisted[0].config_version.is_empty());
    }

    #[test]
    fn registration_defaults_validate_name_depth_and_full_oid() {
        let temp = tempfile::tempdir().unwrap();
        let service = service(temp.path());
        let mut cfg = config();
        cfg.id = RepoId(String::new());
        cfg.name = "valid".into();
        cfg.branch = " main ".into();
        cfg.required_commit = "ABCDEF0123456789ABCDEF0123456789ABCDEF01".into();
        cfg.refresh_interval = Duration::ZERO;
        service.prepare_config_defaults(&mut cfg).unwrap();
        assert_eq!(cfg.id, RepoId("valid".into()));
        assert_eq!(cfg.branch, "refs/heads/main");
        assert_eq!(
            cfg.required_commit,
            "abcdef0123456789abcdef0123456789abcdef01"
        );
        assert_eq!(cfg.refresh_interval, Duration::from_secs(30));

        cfg.history_depth = -1;
        assert!(
            service
                .prepare_config_defaults(&mut cfg)
                .unwrap_err()
                .to_string()
                .contains("depth")
        );
        cfg.history_depth = 0;
        cfg.required_commit = "abcd".into();
        assert!(
            service
                .prepare_config_defaults(&mut cfg)
                .unwrap_err()
                .to_string()
                .contains("40- or 64-character")
        );
        cfg.required_commit = String::new();
        cfg.name = "../unsafe".into();
        assert!(service.prepare_config_defaults(&mut cfg).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn repo_locks_serialize_service_instances_and_cancel_waiters() {
        use std::{sync::mpsc, thread, time::Instant};
        let temp = tempfile::tempdir().unwrap();
        let first = Arc::new(service(temp.path()));
        let second = Arc::new(service(temp.path()));
        let (held_tx, held_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let owner = {
            let first = first.clone();
            thread::spawn(move || {
                first
                    .with_repo_config_lock(&OpContext::background(), "repo", || {
                        held_tx.send(()).unwrap();
                        release_rx.recv().unwrap();
                        Ok(())
                    })
                    .unwrap()
            })
        };
        held_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        // The source deliberately has distinct config and prepare lock files.
        let (prepare_tx, prepare_rx) = mpsc::channel();
        let prepare = {
            let second = second.clone();
            thread::spawn(move || {
                let result =
                    second.with_repo_prepare_lock(&OpContext::background(), "repo", || Ok(()));
                prepare_tx.send(result.is_ok()).unwrap();
            })
        };
        assert!(prepare_rx.recv_timeout(Duration::from_millis(500)).unwrap());
        prepare.join().unwrap();

        let waiter_ctx = OpContext::background();
        let cancel = waiter_ctx.clone();
        let (waiter_tx, waiter_rx) = mpsc::channel();
        let waiter = {
            let second = second.clone();
            thread::spawn(move || {
                let started = Instant::now();
                let result = second.with_repo_config_lock(&waiter_ctx, "repo", || Ok(()));
                waiter_tx
                    .send((started.elapsed(), result.is_err()))
                    .unwrap();
            })
        };
        thread::sleep(Duration::from_millis(80));
        cancel.cancel();
        let (elapsed, failed) = waiter_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            failed,
            "cancelled lock waiter unexpectedly acquired the lock"
        );
        assert!(elapsed >= Duration::from_millis(50));
        release_tx.send(()).unwrap();
        owner.join().unwrap();
        waiter.join().unwrap();
    }
}
