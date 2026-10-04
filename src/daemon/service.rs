//! Repository lifecycle service.

use crate::{
    auth, gitstore,
    logging::Logger,
    model::{self, Error, OpContext, Registry},
    registry,
};
#[cfg(unix)]
use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::time::Duration;
use std::{
    path::PathBuf,
    sync::{
        RwLock,
        atomic::{AtomicUsize, Ordering},
    },
};

pub const DEFAULT_HYDRATION_CONCURRENCY: usize = 4;
const STATE_MOUNTED: &str = "mounted";
const STATE_UNMOUNTED: &str = "unmounted";
const SYNC_PREPARE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const PREPARE_STATE_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
static CONFIG_VERSION_SEQUENCE: AtomicU64 = AtomicU64::new(0);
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AddRepoOptions {
    pub asynchronous: bool,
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

    pub fn add_repo(&self, ctx: &OpContext, cfg: model::RepoConfig) -> Result<(), Error> {
        self.add_repo_with_options(ctx, cfg, AddRepoOptions::default())
    }

    /// Register an asynchronous prepare request. This function intentionally does
    /// not clone, prepare snapshots, or start workers; daemon runtime wiring is pending.
    pub fn add_repo_with_options(
        &self,
        ctx: &OpContext,
        mut cfg: model::RepoConfig,
        options: AddRepoOptions,
    ) -> Result<(), Error> {
        let explicit_git_dir =
            !cfg.git_dir.as_os_str().is_empty() && !cfg.git_dir.to_string_lossy().trim().is_empty();
        self.prepare_config_defaults(&mut cfg)?;
        cfg.remote_url_redacted = auth::redact_remote_url(&cfg.remote_url);
        if cfg.fetch_ref.trim().is_empty() {
            cfg.fetch_ref = default_fetch_ref(&cfg.branch);
        }

        if cfg.prepared_git_dir && !options.asynchronous {
            return Err(Error::new(
                model::ErrorKind::Other,
                "--prepared-gitdir requires --async",
            ));
        }
        if cfg.prepared_git_dir && !cfg.required_commit.is_empty() {
            return Err(Error::new(
                model::ErrorKind::Other,
                "--prepared-gitdir is not supported with --require-commit",
            ));
        }
        if options.asynchronous {
            if cfg.remote_url.trim().is_empty() && !cfg.prepared_git_dir {
                return Err(Error::new(
                    model::ErrorKind::Other,
                    "--remote is required unless --prepared-gitdir is set",
                ));
            }
            if cfg.prepared_git_dir && !explicit_git_dir {
                return Err(Error::new(
                    model::ErrorKind::Other,
                    "--git-dir is required with --prepared-gitdir",
                ));
            }
            if auth::has_inline_credentials(&cfg.remote_url) {
                return Err(Error::new(
                    model::ErrorKind::Other,
                    "async repositories must use ambient credentials; remove credentials from --remote",
                ));
            }
            cfg.prepare_state = model::PREPARE_STATE_PREPARING.to_owned();
            cfg.prepare_error.clear();
        } else {
            if cfg.remote_url.trim().is_empty() {
                return Err(Error::new(
                    model::ErrorKind::Other,
                    "--remote is required for synchronous repository preparation",
                ));
            }
            cfg.prepare_state = model::PREPARE_STATE_SYNC_PREPARING.to_owned();
            cfg.prepare_error.clear();
        }

        cfg.config_version = next_config_version();
        let repo_name = cfg.name.clone();
        let mut registered_cfg = cfg.clone();
        if !options.asynchronous && auth::has_inline_credentials(&registered_cfg.remote_url) {
            registered_cfg.remote_url.clear();
        }
        self.with_repo_config_lock(ctx, &repo_name, || {
            self.registry.add_repo(ctx, registered_cfg.clone())
        })?;
        if options.asynchronous {
            return Ok(());
        }

        let prepare_ctx = ctx.with_timeout(SYNC_PREPARE_TIMEOUT);
        let prepare_result = if !registered_cfg.required_commit.is_empty() {
            Err(Error::new(
                model::ErrorKind::Other,
                "fixed-commit/source replacement is not implemented; refusing to mutate the configured Git directory",
            ))
        } else {
            self.prepare_sync_repo(&prepare_ctx, &cfg)
        };
        let state_ctx = OpContext::detached_with_timeout(PREPARE_STATE_WRITE_TIMEOUT);
        match prepare_result {
            Ok(()) => {
                self.registry.update_prepare_state_for_config(
                    &state_ctx,
                    &registered_cfg,
                    model::PREPARE_STATE_READY,
                    "",
                )?;
                Ok(())
            }
            Err(error) => {
                let message = auth::redact_log_string(error.message(), &[&cfg.remote_url]);
                if let Err(state_error) = self.registry.update_prepare_state_for_config(
                    &state_ctx,
                    &registered_cfg,
                    model::PREPARE_STATE_FAILED,
                    &message,
                ) {
                    if !matches!(state_error.kind(), model::ErrorKind::RepoChanged) {
                        return Err(Error::combine(error, state_error));
                    }
                }
                Err(error)
            }
        }
    }

    fn prepare_sync_repo(&self, ctx: &OpContext, cfg: &model::RepoConfig) -> Result<(), Error> {
        self.with_repo_prepare_lock(ctx, &cfg.name, || {
            let current = self.registry.get_repo(ctx, &cfg.name)?;
            if current.config_version != cfg.config_version {
                return Err(Error::repo_changed("repo config changed"));
            }
            if cfg.prepared_git_dir {
                return Err(Error::new(
                    model::ErrorKind::Other,
                    "--prepared-gitdir requires --async",
                ));
            }
            if cfg.git_dir.exists() && !cfg.remote_url.trim().is_empty() {
                self.git.configure_remote_with_credentials(ctx, cfg)?;
                self.git
                    .fetch_ref_with_credentials(ctx, cfg, &cfg.fetch_ref)?;
                model::GitStore::prepare_fetched_branch(&self.git, ctx, cfg, &cfg.fetch_ref)?;
            } else {
                model::GitStore::clone_blobless(&self.git, ctx, cfg)?;
            }

            let (head_oid, head_ref) = model::GitStore::resolve_head(&self.git, ctx, cfg)?;
            let snapshot = crate::snapshot::Store::open(ctx, &cfg.meta_db_path)?;
            self.with_repo_config_lock(ctx, &cfg.name, || {
                let latest = self.registry.get_repo(ctx, &cfg.name)?;
                if latest.config_version != cfg.config_version {
                    return Err(Error::repo_changed("repo config changed"));
                }
                let (published_oid, published_ref, _) = snapshot.read_state(ctx)?;
                if published_oid == head_oid && published_ref == head_ref {
                    return Ok(());
                }
                let nodes = model::GitStore::build_tree_index(&self.git, ctx, cfg, &head_oid)?;
                model::SnapshotStore::publish_generation(
                    &snapshot, ctx, &head_oid, &head_ref, &nodes,
                )?;
                Ok(())
            })?;
            snapshot.close()?;
            Ok(())
        })
    }

    pub fn set_refresh(
        &self,
        ctx: &OpContext,
        name: &str,
        interval: Duration,
        disabled: bool,
    ) -> Result<(), Error> {
        if interval.is_zero() && !disabled {
            return Err(Error::new(
                model::ErrorKind::Other,
                "refresh interval must be positive",
            ));
        }
        let cfg = self.registry.get_repo(ctx, name)?;
        self.registry
            .update_refresh(ctx, &cfg.id, interval, disabled)
    }

    /// Return persisted preparation and snapshot status plus mount availability.
    pub fn status(&self, ctx: &OpContext, name: &str) -> Result<model::RepoRuntimeState, Error> {
        let cfg = self.registry.get_repo(ctx, name)?;
        let mut status = model::RepoRuntimeState {
            repo_id: cfg.id.clone(),
            last_fetch_result: "never".to_owned(),
            prepare_error: cfg.prepare_error.clone(),
            source_ref: cfg.branch.clone(),
            required_commit: cfg.required_commit.clone(),
            remote_refresh_disabled: cfg.remote_refresh_disabled,
            ..model::RepoRuntimeState::default()
        };
        status.state = match cfg.prepare_state.as_str() {
            model::PREPARE_STATE_SYNC_PREPARING | model::PREPARE_STATE_PREPARING => {
                model::PREPARE_STATE_PREPARING.to_owned()
            }
            model::PREPARE_STATE_FAILED => model::PREPARE_STATE_FAILED.to_owned(),
            _ if is_mounted(&cfg.mount_path) => STATE_MOUNTED.to_owned(),
            _ => STATE_UNMOUNTED.to_owned(),
        };
        status.acquisition = if cfg.required_commit.is_empty() {
            "not_required".to_owned()
        } else if cfg.acquired_ref == cfg.branch
            && cfg
                .acquired_commit
                .eq_ignore_ascii_case(&cfg.required_commit)
            && cfg.acquired_at.is_some()
        {
            "verified".to_owned()
        } else {
            "pending".to_owned()
        };
        if cfg.meta_db_path.exists() {
            if let Ok(snapshot) = crate::snapshot::Store::open(ctx, &cfg.meta_db_path) {
                if let Ok((head, reference, generation)) = snapshot.read_state(ctx) {
                    status.current_head_oid = head;
                    status.current_head_ref = reference;
                    status.snapshot_generation = generation;
                }
                let _ = snapshot.close();
            }
        }
        Ok(status)
    }

    pub fn remove_repo(&self, ctx: &OpContext, name: &str) -> Result<(), Error> {
        let cfg = self.registry.get_repo(ctx, name)?;
        self.with_repo_config_lock(ctx, &cfg.name, || {
            let latest = self.registry.get_repo(ctx, name)?;
            if latest.config_version != cfg.config_version {
                return Err(Error::repo_changed("repo config changed"));
            }
            if is_mounted(&latest.mount_path) {
                return Err(Error::new(
                    model::ErrorKind::Other,
                    "cannot remove a mounted repository before unmount support is implemented",
                ));
            }
            self.registry.remove_repo(ctx, name)
        })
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

fn default_fetch_ref(source_ref: &str) -> String {
    let value = source_ref.trim();
    if let Some(branch) = branch_ref_name(value) {
        format!("refs/heads/{branch}")
    } else {
        value.to_owned()
    }
}

fn branch_ref_name(value: &str) -> Option<&str> {
    for prefix in ["refs/heads/", "refs/remotes/origin/", "origin/"] {
        if let Some(branch) = value.strip_prefix(prefix) {
            return Some(branch);
        }
    }
    if value.starts_with("refs/") {
        None
    } else {
        Some(value)
    }
}

fn next_config_version() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = CONFIG_VERSION_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{timestamp}-{}-{sequence}", std::process::id())
}

fn is_mounted(path: &std::path::Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        super::mount_check_linux::is_mounted(path)
    }
    #[cfg(target_os = "macos")]
    {
        super::mount_check_darwin::is_mounted(path)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = path;
        false
    }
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
    fn async_add_registers_preparing_state_without_cloning() {
        let temp = tempfile::tempdir().unwrap();
        let service = service(temp.path());
        let mut cfg = config();
        cfg.id = RepoId(String::new());
        cfg.remote_url = "https://example.test/org/repo.git".into();
        service
            .add_repo_with_options(
                &OpContext::background(),
                cfg,
                AddRepoOptions { asynchronous: true },
            )
            .unwrap();

        let repos = service.list_repos(&OpContext::background()).unwrap();
        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].id, RepoId("repo".into()));
        assert_eq!(repos[0].branch, "refs/heads/main");
        assert_eq!(repos[0].fetch_ref, "refs/heads/main");
        assert_eq!(repos[0].prepare_state, model::PREPARE_STATE_PREPARING);
        assert!(repos[0].prepare_error.is_empty());
        assert!(!repos[0].config_version.is_empty());
        assert_eq!(repos[0].remote_url_redacted, repos[0].remote_url);
    }

    #[cfg(unix)]
    #[test]
    fn async_add_rejects_inline_credentials_and_fixed_commit_is_rejected_before_git_mutation() {
        let temp = tempfile::tempdir().unwrap();
        let service = service(temp.path());
        let mut credentialed = config();
        credentialed.remote_url = "https://user:secret@example.test/repo".into();
        let error = service
            .add_repo_with_options(
                &OpContext::background(),
                credentialed,
                AddRepoOptions { asynchronous: true },
            )
            .unwrap_err();
        assert!(error.to_string().contains("ambient credentials"));

        let mut missing_remote = config();
        missing_remote.remote_url.clear();
        let error = service
            .add_repo_with_options(
                &OpContext::background(),
                missing_remote,
                AddRepoOptions { asynchronous: true },
            )
            .unwrap_err();
        assert!(error.to_string().contains("--remote is required"));

        let mut prepared = config();
        prepared.prepared_git_dir = true;
        prepared.required_commit = "0123456789012345678901234567890123456789".into();
        prepared.git_dir = PathBuf::from("explicit-git-dir");
        let error = service
            .add_repo_with_options(
                &OpContext::background(),
                prepared,
                AddRepoOptions { asynchronous: true },
            )
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("not supported with --require-commit")
        );

        let mut fixed = config();
        fixed.remote_url = "https://example.test/org/repo.git".into();
        fixed.required_commit = "0123456789012345678901234567890123456789".into();
        fixed.git_dir = temp.path().join("configured-git-dir");
        let error = service
            .add_repo(&OpContext::background(), fixed.clone())
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("fixed-commit/source replacement"),
            "unexpected fixed-commit error: {error:?}"
        );
        assert!(
            !fixed.git_dir.exists(),
            "fixed-commit rejection mutated git dir"
        );
        let status = service.status(&OpContext::background(), "repo").unwrap();
        assert_eq!(status.state, model::PREPARE_STATE_FAILED);
        assert!(
            status
                .prepare_error
                .contains("fixed-commit/source replacement")
        );
    }

    #[cfg(unix)]
    #[test]
    fn sync_add_clones_publishes_snapshot_and_does_not_mount_or_start_workers() {
        let (temp, remote) = local_bare_remote();
        let state_root = temp.path().join("state");
        let service = service(&state_root);
        let mut cfg = config();
        cfg.remote_url = remote.to_string_lossy().into_owned();
        service.add_repo(&OpContext::background(), cfg).unwrap();

        let stored = service.list_repos(&OpContext::background()).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].prepare_state, model::PREPARE_STATE_READY);
        assert!(stored[0].git_dir.join("index").exists());
        assert!(!stored[0].mount_path.exists());
        let status = service.status(&OpContext::background(), "repo").unwrap();
        assert_eq!(status.state, "unmounted");
        assert!(!status.current_head_oid.is_empty());
        assert!(status.snapshot_generation > 0);

        let snapshot =
            crate::snapshot::Store::open(&OpContext::background(), &stored[0].meta_db_path)
                .unwrap();
        let (head, reference, generation) = snapshot.read_state(&OpContext::background()).unwrap();
        assert_eq!(head, status.current_head_oid);
        assert_eq!(reference, status.current_head_ref);
        assert_eq!(generation, status.snapshot_generation);
        assert!(generation > 0);
    }

    #[cfg(unix)]
    #[test]
    fn sync_add_of_existing_clone_preserves_staged_index_changes() {
        let (temp, remote) = local_bare_remote();
        let state_root = temp.path().join("state");
        let service = service(&state_root);
        let work_dir = temp.path().join("existing-checkout");
        run_git(
            temp.path(),
            &[
                "clone",
                remote.to_str().unwrap(),
                work_dir.to_str().unwrap(),
            ],
        );
        let git_dir = work_dir.join(".git");
        std::fs::write(work_dir.join("tracked.txt"), "staged local version\n").unwrap();
        run_git(&work_dir, &["add", "tracked.txt"]);

        let mut cfg = config();
        cfg.remote_url = remote.to_string_lossy().into_owned();
        cfg.git_dir = git_dir;
        service.add_repo(&OpContext::background(), cfg).unwrap();
        let porcelain = git_output(&work_dir, &["status", "--porcelain"]);
        assert!(
            porcelain.starts_with("M "),
            "staged state was lost: {porcelain:?}"
        );
        assert!(porcelain.contains("tracked.txt"));
    }

    #[cfg(unix)]
    fn local_bare_remote() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let remote = temp.path().join("remote.git");
        let work = temp.path().join("work");
        run_git(
            temp.path(),
            &[
                "init",
                "--bare",
                "--initial-branch=main",
                remote.to_str().unwrap(),
            ],
        );
        run_git(
            temp.path(),
            &["init", "--initial-branch=main", work.to_str().unwrap()],
        );
        run_git(&work, &["config", "user.name", "Migration Test"]);
        run_git(&work, &["config", "user.email", "migration@example.test"]);
        std::fs::write(work.join("tracked.txt"), "remote version\n").unwrap();
        run_git(&work, &["add", "tracked.txt"]);
        run_git(&work, &["commit", "-m", "initial"]);
        run_git(
            &work,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        run_git(&work, &["push", "-u", "origin", "main"]);
        (temp, remote)
    }

    #[cfg(unix)]
    fn run_git(dir: &std::path::Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(unix)]
    fn git_output(dir: &std::path::Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    #[cfg(unix)]
    #[test]
    fn refresh_status_and_remove_operate_on_registry_without_claiming_runtime() {
        let temp = tempfile::tempdir().unwrap();
        let service = service(temp.path());
        let mut cfg = config();
        cfg.remote_url = "https://example.test/org/repo.git".into();
        service
            .add_repo_with_options(
                &OpContext::background(),
                cfg,
                AddRepoOptions { asynchronous: true },
            )
            .unwrap();
        assert!(
            service
                .set_refresh(&OpContext::background(), "repo", Duration::ZERO, false)
                .is_err()
        );
        service
            .set_refresh(&OpContext::background(), "repo", Duration::ZERO, true)
            .unwrap();
        let status = service.status(&OpContext::background(), "repo").unwrap();
        assert_eq!(status.state, model::PREPARE_STATE_PREPARING);
        assert_eq!(status.acquisition, "not_required");
        assert!(status.remote_refresh_disabled);
        service
            .remove_repo(&OpContext::background(), "repo")
            .unwrap();
        assert!(
            service
                .list_repos(&OpContext::background())
                .unwrap()
                .is_empty()
        );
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
