//! Repository lifecycle service.

#[cfg(unix)]
use crate::registry::LifecycleAction;
use crate::{
    auth, gitstore,
    logging::Logger,
    model::{self, Error, OpContext, Registry},
    registry,
};
#[cfg(unix)]
use crate::{
    fusefs, hydrator,
    model::{OverlayStore, SnapshotStore},
};
use std::path::Path;
#[cfg(unix)]
use std::sync::Mutex;
#[cfg(unix)]
use std::sync::atomic::AtomicBool;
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
#[cfg(unix)]
const LIFECYCLE_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(unix)]
const LIFECYCLE_REQUEST_TTL: Duration = Duration::from_secs(90);
#[cfg(unix)]
const LIFECYCLE_COMMAND_TIMEOUT: Duration = Duration::from_secs(25);
#[cfg(unix)]
const LIFECYCLE_COMMAND_LEASE: Duration = Duration::from_secs(30);
#[cfg(unix)]
const LIFECYCLE_POLL_INTERVAL: Duration = Duration::from_millis(100);
#[cfg(unix)]
const ASYNC_PREPARE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
static CONFIG_VERSION_SEQUENCE: AtomicU64 = AtomicU64::new(0);
#[cfg(unix)]
const REPO_LOCK_RETRY: Duration = Duration::from_millis(25);

/// Owns persistent configuration and the Git command service for repository lifecycles.
pub struct Service {
    root: PathBuf,
    mount_root: RwLock<PathBuf>,
    hydration_concurrency: AtomicUsize,
    pub(crate) registry: registry::Store,
    git: std::sync::Arc<gitstore::Store>,
    #[cfg(unix)]
    logger: Logger,
    #[cfg(unix)]
    runtimes: Mutex<std::collections::HashMap<model::RepoId, std::sync::Arc<RepoRuntime>>>,
    #[cfg(unix)]
    mount_failures: Mutex<std::collections::HashMap<model::RepoId, MountFailure>>,
}

#[cfg(unix)]
struct RepoRuntime {
    config: RwLock<model::RepoConfig>,
    gate: std::sync::Arc<fusefs::ReadyGate>,
    mounted: std::sync::Arc<fusefs::MountedSession>,
    hydrator: std::sync::Arc<hydrator::Service>,
    resolver: std::sync::Arc<fusefs::Resolver>,
    snapshot: std::sync::Arc<crate::snapshot::Store>,
    overlay: std::sync::Arc<crate::overlay::Store>,
    sizes: std::sync::Arc<crate::daemon::size_update_batcher::SizeUpdateBatcher>,
    status: Mutex<model::RepoRuntimeState>,
    head_lock: Mutex<()>,
    background_started: AtomicBool,
    background: Mutex<Vec<std::thread::JoinHandle<()>>>,
    worker_context: OpContext,
    worker: Mutex<Option<std::thread::JoinHandle<Result<(), Error>>>>,
}

#[cfg(unix)]
struct MountFailure {
    last_attempt: std::time::Instant,
    backoff: Duration,
}

#[cfg(unix)]
#[derive(Clone)]
struct PrepareDeps {
    root: PathBuf,
    registry: registry::Store,
    git: std::sync::Arc<gitstore::Store>,
    logger: Logger,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AddRepoOptions {
    pub asynchronous: bool,
}

impl Service {
    pub fn new(ctx: &OpContext, root: PathBuf, logger: Logger) -> Result<Self, Error> {
        let registry = registry::Store::open(ctx, &root.join("config").join("repos.sqlite"))?;
        let git = std::sync::Arc::new(gitstore::Store::new(logger.clone()));
        git.set_batch_pool_size(DEFAULT_HYDRATION_CONCURRENCY as i64);
        Ok(Self {
            root,
            mount_root: RwLock::new(PathBuf::new()),
            hydration_concurrency: AtomicUsize::new(0),
            registry,
            git,
            #[cfg(unix)]
            logger,
            #[cfg(unix)]
            runtimes: Mutex::new(std::collections::HashMap::new()),
            #[cfg(unix)]
            mount_failures: Mutex::new(std::collections::HashMap::new()),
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
        validate_prepared_git_source(&cfg)?;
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
        let prepare_result = self.prepare_sync_repo(&prepare_ctx, &cfg);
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
            if !cfg.required_commit.is_empty() {
                self.prepare_fixed_source(ctx, cfg)?;
            } else if cfg.prepared_git_dir {
                return Err(Error::new(
                    model::ErrorKind::Other,
                    "--prepared-gitdir requires --async",
                ));
            } else if cfg.git_dir.exists() && !cfg.remote_url.trim().is_empty() {
                self.git.configure_remote_with_credentials(ctx, cfg)?;
                self.git
                    .fetch_ref_with_credentials(ctx, cfg, &cfg.fetch_ref)?;
                model::GitStore::prepare_fetched_branch(&*self.git, ctx, cfg, &cfg.fetch_ref)?;
            } else {
                model::GitStore::clone_blobless(&*self.git, ctx, cfg)?;
            }

            let (head_oid, head_ref) = model::GitStore::resolve_head(&*self.git, ctx, cfg)?;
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
                let nodes = model::GitStore::build_tree_index(&*self.git, ctx, cfg, &head_oid)?;
                model::SnapshotStore::publish_generation(
                    &snapshot, ctx, &head_oid, &head_ref, &nodes,
                )?;
                Ok(())
            })?;
            snapshot.close()?;
            Ok(())
        })
    }

    fn prepare_fixed_source(&self, ctx: &OpContext, cfg: &model::RepoConfig) -> Result<(), Error> {
        let source = model::GitStore::prepare_source(
            &*self.git,
            ctx,
            cfg,
            &model::SourceRequirement {
                ref_name: cfg.branch.clone(),
                required_commit: cfg.required_commit.clone(),
                depth: cfg.history_depth,
            },
        )?;
        validate_prepared_source(cfg, &source)?;
        if source.acquired
            || cfg.acquired_ref != source.ref_name
            || !cfg.acquired_commit.eq_ignore_ascii_case(&source.commit)
            || cfg.acquired_at.is_none()
        {
            self.registry.record_acquisition(ctx, cfg, &source)?;
        }
        Ok(())
    }

    /// Mount a closed placeholder and start one cancellable preparation worker.
    pub fn prepare(&self, ctx: &OpContext, name: &str) -> Result<(), Error> {
        #[cfg(not(unix))]
        {
            let _ = (ctx, name);
            Err(Error::new(
                model::ErrorKind::Other,
                "FUSE preparation is unsupported on this platform",
            ))
        }
        #[cfg(unix)]
        {
            ctx.check()?;
            let mut cfg = self.registry.get_repo(ctx, name)?;
            validate_prepared_git_source(&cfg)?;
            if self
                .runtimes
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains_key(&cfg.id)
            {
                return Ok(());
            }

            let next_version = next_config_version();
            self.with_repo_config_lock(ctx, &cfg.name, || {
                self.registry.begin_prepare(
                    ctx,
                    &cfg,
                    model::PREPARE_STATE_PREPARING,
                    &next_version,
                )
            })?;
            cfg.config_version = next_version;
            cfg.prepare_state = model::PREPARE_STATE_PREPARING.to_owned();
            cfg.prepare_error.clear();
            let gate = std::sync::Arc::new(fusefs::ReadyGate::new(false));
            let snapshot = match crate::snapshot::Store::open(ctx, &cfg.meta_db_path) {
                Ok(snapshot) => std::sync::Arc::new(snapshot),
                Err(error) => return self.fail_prepare_setup(ctx, &cfg, error),
            };
            let overlay = match crate::overlay::Store::open(ctx, &cfg) {
                Ok(overlay) => std::sync::Arc::new(overlay),
                Err(error) => {
                    let _ = snapshot.close();
                    return self.fail_prepare_setup(ctx, &cfg, error);
                }
            };
            let (head, _, generation) = match snapshot.read_state(ctx) {
                Ok(state) => state,
                Err(error) => {
                    let _ = snapshot.close();
                    return self.fail_prepare_setup(ctx, &cfg, error);
                }
            };
            let commit_time = if head.is_empty() {
                0
            } else {
                match model::GitStore::commit_timestamp(&*self.git, ctx, &cfg, &head) {
                    Ok(commit_time) => commit_time,
                    Err(error) => {
                        let _ = snapshot.close();
                        return self.fail_prepare_setup(ctx, &cfg, error);
                    }
                }
            };
            let resolver = std::sync::Arc::new(fusefs::Resolver::new(
                snapshot.clone(),
                overlay.clone(),
                generation,
                commit_time,
            ));
            let hydrator = std::sync::Arc::new(hydrator::Service::new(
                self.git.clone(),
                self.logger.clone(),
            ));
            hydrator.register_repo(cfg.clone());
            let sizes =
                std::sync::Arc::new(crate::daemon::size_update_batcher::SizeUpdateBatcher::new(
                    snapshot.clone(),
                    Some(self.logger.clone()),
                    cfg.name.clone(),
                ));
            let callback_sizes = sizes.clone();
            let callback_resolver = resolver.clone();
            hydrator.set_on_hydrated(std::sync::Arc::new(move |_repo_id, object_oid, size| {
                callback_sizes.add(callback_resolver.generation(), &object_oid, size);
            }));
            let hydrator_view: std::sync::Arc<dyn model::Hydrator> = hydrator.clone();
            let engine = std::sync::Arc::new(fusefs::Engine::new(
                resolver.clone(),
                cfg.clone(),
                overlay.clone(),
                hydrator_view,
            ));
            if let Err(error) = std::fs::create_dir_all(&cfg.mount_path) {
                hydrator.stop();
                sizes.stop();
                let _ = snapshot.close();
                return self.fail_prepare_setup(ctx, &cfg, Error::filesystem(error));
            }
            if is_mounted(&cfg.mount_path) {
                hydrator.stop();
                sizes.stop();
                let error = Error::new(
                    model::ErrorKind::Other,
                    "repository mount path is already mounted",
                );
                let _ = snapshot.close();
                return self.fail_prepare_setup(ctx, &cfg, error);
            }
            let mounted = match fusefs::mount_repo_with_gate(
                cfg.clone(),
                resolver.clone(),
                engine,
                gate.clone(),
            ) {
                Ok(mounted) => std::sync::Arc::new(mounted),
                Err(error) => {
                    hydrator.stop();
                    sizes.stop();
                    let _ = snapshot.close();
                    return self.fail_prepare_setup(ctx, &cfg, error);
                }
            };
            let runtime_context = ctx.child();
            let worker_context = runtime_context.with_timeout(ASYNC_PREPARE_TIMEOUT);
            let runtime = std::sync::Arc::new(RepoRuntime {
                config: RwLock::new(cfg.clone()),
                gate,
                mounted,
                hydrator,
                resolver,
                snapshot,
                overlay,
                sizes,
                status: Mutex::new(runtime_status(&cfg, &head, &cfg.branch, generation)),
                head_lock: Mutex::new(()),
                background_started: AtomicBool::new(false),
                background: Mutex::new(Vec::new()),
                worker_context: runtime_context,
                worker: Mutex::new(None),
            });
            self.runtimes
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(cfg.id.clone(), runtime.clone());

            let deps = PrepareDeps {
                root: self.root.clone(),
                registry: self.registry.clone(),
                git: self.git.clone(),
                logger: self.logger.clone(),
            };
            let worker_cfg = cfg.clone();
            let worker_runtime = runtime.clone();
            let workers = self.hydration_workers();
            let worker = match std::thread::Builder::new()
                .name(format!("artifact-fs-prepare-{}", cfg.name))
                .spawn(move || {
                    let result =
                        deps.run_prepare_attempt(&worker_context, &worker_cfg, &worker_runtime);
                    match result {
                        Ok(()) => {
                            worker_runtime.sizes.start(&worker_runtime.worker_context);
                            worker_runtime.hydrator.start(workers);
                            worker_runtime
                                .status
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .state = STATE_MOUNTED.to_owned();
                            worker_runtime.gate.mark_ready();
                            Service::start_runtime_background_inner(
                                worker_runtime.clone(),
                                deps.git.clone(),
                                deps.logger.clone(),
                            );
                            Ok(())
                        }
                        Err(error) => {
                            let status_error = persist_async_prepare_failure(
                                &deps.root,
                                &deps.registry,
                                &worker_cfg,
                                &error,
                            );
                            {
                                let mut status = worker_runtime
                                    .status
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner());
                                status.state = model::PREPARE_STATE_FAILED.to_owned();
                                status.prepare_error = sanitized_prepare_error(&error, &worker_cfg);
                            }
                            worker_runtime.gate.mark_failed(Some(error.clone()));
                            worker_runtime.hydrator.stop();
                            worker_runtime.sizes.stop();
                            match status_error {
                                Some(status) => Err(Error::combine(error, status)),
                                None => Err(error),
                            }
                        }
                    }
                }) {
                Ok(worker) => worker,
                Err(error) => {
                    runtime.gate.mark_failed(Some(Error::filesystem(error)));
                    let unmount_error = runtime.mounted.unmount().err();
                    if unmount_error.is_none() {
                        runtime.hydrator.stop();
                        runtime.sizes.stop();
                        let _ = runtime.snapshot.close();
                        self.runtimes
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .remove(&cfg.id);
                    }
                    let start_error = Error::new(
                        model::ErrorKind::Other,
                        "failed to start repository prepare worker",
                    );
                    let start_error = match unmount_error {
                        Some(unmount_error) => Error::combine(start_error, unmount_error),
                        None => start_error,
                    };
                    return self.fail_prepare_setup(ctx, &cfg, start_error);
                }
            };
            *runtime.worker.lock().unwrap_or_else(|p| p.into_inner()) = Some(worker);
            Ok(())
        }
    }

    /// Wait for the current prepare worker to finish, returning its recorded result.
    pub fn wait_prepare(&self, ctx: &OpContext, name: &str) -> Result<(), Error> {
        #[cfg(not(unix))]
        {
            let _ = (ctx, name);
            Err(Error::new(
                model::ErrorKind::Other,
                "FUSE preparation is unsupported on this platform",
            ))
        }
        #[cfg(unix)]
        {
            let cfg = self.registry.get_repo(ctx, name)?;
            let runtime = self
                .runtimes
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&cfg.id)
                .cloned()
                .ok_or_else(|| Error::new(model::ErrorKind::Other, "repo runtime is not active"))?;
            loop {
                ctx.check()?;
                let finished = runtime
                    .worker
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_ref()
                    .is_none_or(std::thread::JoinHandle::is_finished);
                if finished {
                    let worker = runtime
                        .worker
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .take();
                    if let Some(worker) = worker {
                        return worker.join().unwrap_or_else(|_| {
                            Err(Error::new(
                                model::ErrorKind::Other,
                                "repository prepare worker panicked",
                            ))
                        });
                    }
                    let status = self.status(ctx, name)?;
                    if status.state == model::PREPARE_STATE_FAILED {
                        return Err(Error::new(model::ErrorKind::Other, status.prepare_error));
                    }
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    /// Cancel preparation, join its worker, and unmount the repository session.
    pub fn unmount_repo(&self, ctx: &OpContext, name: &str) -> Result<(), Error> {
        #[cfg(not(unix))]
        {
            let _ = (ctx, name);
            Err(Error::new(
                model::ErrorKind::Other,
                "FUSE unmount is unsupported on this platform",
            ))
        }
        #[cfg(unix)]
        {
            let cfg = self.registry.get_repo(ctx, name)?;
            let runtime = self
                .runtimes
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&cfg.id)
                .cloned();
            if let Some(runtime) = runtime {
                stop_runtime(runtime)?;
                self.runtimes
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&cfg.id);
                self.registry.set_mount_intent(ctx, &cfg, false)
            } else {
                if self.daemon_is_running()? {
                    return self.enqueue_lifecycle_and_wait(ctx, &cfg, LifecycleAction::Unmount);
                }
                if is_mounted(&cfg.mount_path) {
                    return Err(Error::new(
                        model::ErrorKind::Other,
                        "repository mount has no active daemon owner",
                    ));
                }
                self.registry.set_mount_intent(ctx, &cfg, false)
            }
        }
    }

    /// Ask the daemon that owns repository mounts to restart this repo and wait
    /// for a durable acknowledgement of the request.
    pub fn remount_repo(&self, ctx: &OpContext, name: &str) -> Result<(), Error> {
        #[cfg(not(unix))]
        {
            let _ = (ctx, name);
            Err(Error::new(
                model::ErrorKind::Other,
                "FUSE remount is unsupported on this platform",
            ))
        }
        #[cfg(unix)]
        {
            let cfg = self.registry.get_repo(ctx, name)?;
            let managed = self
                .runtimes
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains_key(&cfg.id);
            if !managed {
                return self.enqueue_lifecycle_and_wait(ctx, &cfg, LifecycleAction::Remount);
            }
            self.unmount_runtime_by_id(ctx, &cfg.id)?;
            self.registry.set_mount_intent(ctx, &cfg, true)?;
            if cfg.prepare_state == model::PREPARE_STATE_SYNC_PREPARING {
                return Err(Error::not_ready("repository preparation is in progress"));
            }
            if cfg.prepare_state == model::PREPARE_STATE_PREPARING
                || cfg.prepare_state == model::PREPARE_STATE_FAILED
            {
                self.prepare(ctx, name)
            } else {
                self.mount_ready_repo(ctx, &cfg)
            }
        }
    }

    /// Persist a new prepare request for the daemon to pick up on its next
    /// registry sync. This operation is safe for a short-lived CLI service: it
    /// never starts a worker owned by this process.
    pub fn request_prepare(&self, ctx: &OpContext, name: &str) -> Result<(), Error> {
        ctx.check()?;
        let cfg = self.registry.get_repo(ctx, name)?;
        if auth::has_inline_credentials(&cfg.remote_url) {
            return Err(Error::new(
                model::ErrorKind::Other,
                "async repositories must use ambient credentials; remove credentials from --remote",
            ));
        }
        self.registry.begin_prepare(
            ctx,
            &cfg,
            model::PREPARE_STATE_PREPARING,
            &next_config_version(),
        )
    }

    /// Fetch the configured remote now, matching the Go `FetchNow` checks and
    /// runtime status updates without requiring a daemon-owned runtime.
    pub fn fetch_now(&self, ctx: &OpContext, name: &str) -> Result<(), Error> {
        ctx.check()?;
        let mut cfg = self.registry.get_repo(ctx, name)?;
        if cfg.prepare_state == model::PREPARE_STATE_PREPARING
            || cfg.prepare_state == model::PREPARE_STATE_SYNC_PREPARING
        {
            return Err(Error::not_ready("repository is not ready"));
        }
        if cfg.prepare_state == model::PREPARE_STATE_FAILED {
            return Err(Error::new(
                model::ErrorKind::Other,
                format!("repo prepare failed: {}", cfg.prepare_error),
            ));
        }
        if cfg.remote_refresh_disabled {
            return Err(Error::new(
                model::ErrorKind::Other,
                "remote refresh is disabled for this repository",
            ));
        }
        self.fill_paths(&mut cfg);
        model::GitStore::fetch(&*self.git, ctx, &cfg)?;
        let (ahead, behind, diverged) =
            model::GitStore::compute_ahead_behind(&*self.git, ctx, &cfg)?;

        #[cfg(unix)]
        if let Some(runtime) = self
            .runtimes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&cfg.id)
            .cloned()
        {
            let mut status = runtime.status.lock().unwrap_or_else(|p| p.into_inner());
            status.last_fetch_result = "ok".to_owned();
            status.last_fetch_at = Some(std::time::SystemTime::now());
            status.ahead_count = ahead;
            status.behind_count = behind;
            status.diverged = diverged;
            if status.state == "degraded" && is_mounted(&cfg.mount_path) {
                status.state = STATE_MOUNTED.to_owned();
            }
        }
        #[cfg(not(unix))]
        let _ = (ahead, behind, diverged);
        Ok(())
    }

    #[cfg(unix)]
    fn mount_ready_repo(&self, ctx: &OpContext, cfg: &model::RepoConfig) -> Result<(), Error> {
        self.with_repo_prepare_lock(ctx, &cfg.name, || {
            let current = self.registry.get_repo(ctx, &cfg.name)?;
            if current.config_version != cfg.config_version {
                return Err(Error::repo_changed("repo config changed"));
            }
            if !current.enabled {
                return Err(Error::new(
                    model::ErrorKind::Other,
                    "repository is disabled",
                ));
            }
            self.mount_ready_repo_locked(ctx, &current)
        })
    }

    #[cfg(unix)]
    fn mount_ready_repo_locked(
        &self,
        ctx: &OpContext,
        cfg: &model::RepoConfig,
    ) -> Result<(), Error> {
        validate_prepared_git_source(cfg)?;
        validate_source_receipt(cfg)?;
        let mut cfg = cfg.clone();
        self.fill_paths(&mut cfg);
        if !cfg.required_commit.is_empty() {
            let source = model::GitStore::prepare_source(
                &*self.git,
                ctx,
                &cfg,
                &model::SourceRequirement {
                    ref_name: cfg.branch.clone(),
                    required_commit: cfg.required_commit.clone(),
                    depth: cfg.history_depth,
                },
            )?;
            validate_prepared_source(&cfg, &source)?;
        }
        if is_mounted(&cfg.mount_path) {
            return Err(Error::new(
                model::ErrorKind::Other,
                "repository mount path is already mounted",
            ));
        }
        std::fs::create_dir_all(&cfg.mount_path)?;
        let snapshot = std::sync::Arc::new(crate::snapshot::Store::open(ctx, &cfg.meta_db_path)?);
        let prepared = (|| {
            let (mut head, mut reference, mut generation) = snapshot.read_state(ctx)?;
            if head.is_empty() || generation <= 0 {
                return Err(Error::not_ready("repository snapshot is not prepared"));
            }
            // A one-shot add can finish before the daemon starts, so bring the
            // persisted snapshot up to the current Git HEAD before mounting it.
            let (current_head, current_reference) =
                model::GitStore::resolve_head(&*self.git, ctx, &cfg)?;
            validate_source_head(&cfg, &current_head)?;
            if current_head != head || current_reference != reference {
                if current_head != head {
                    let nodes =
                        model::GitStore::build_tree_index(&*self.git, ctx, &cfg, &current_head)?;
                    generation = snapshot.publish_generation(
                        ctx,
                        &current_head,
                        &current_reference,
                        &nodes,
                    )?;
                } else {
                    snapshot.update_head_ref(ctx, &current_reference)?;
                }
                head = current_head;
                reference = current_reference;
            }
            Ok((head, reference, generation))
        })();
        let (head, reference, generation) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                let _ = snapshot.close();
                return Err(error);
            }
        };
        let overlay = match crate::overlay::Store::open(ctx, &cfg) {
            Ok(overlay) => std::sync::Arc::new(overlay),
            Err(error) => {
                let _ = snapshot.close();
                return Err(error);
            }
        };
        if let Err(error) =
            overlay.reconcile_checked(ctx, &|path| snapshot.lookup_node(ctx, generation, path))
        {
            let _ = overlay.close();
            let _ = snapshot.close();
            return Err(error);
        }
        let commit_time =
            model::GitStore::commit_timestamp(&*self.git, ctx, &cfg, &head).unwrap_or_default();
        let resolver = std::sync::Arc::new(fusefs::Resolver::new(
            snapshot.clone(),
            overlay.clone(),
            generation,
            commit_time,
        ));
        let hydrator = std::sync::Arc::new(hydrator::Service::new(
            self.git.clone(),
            self.logger.clone(),
        ));
        hydrator.register_repo(cfg.clone());
        let sizes =
            std::sync::Arc::new(crate::daemon::size_update_batcher::SizeUpdateBatcher::new(
                snapshot.clone(),
                Some(self.logger.clone()),
                cfg.name.clone(),
            ));
        let callback_sizes = sizes.clone();
        let callback_resolver = resolver.clone();
        hydrator.set_on_hydrated(std::sync::Arc::new(move |_repo_id, object_oid, size| {
            callback_sizes.add(callback_resolver.generation(), &object_oid, size);
        }));
        let hydrator_view: std::sync::Arc<dyn model::Hydrator> = hydrator.clone();
        let engine = std::sync::Arc::new(fusefs::Engine::new(
            resolver.clone(),
            cfg.clone(),
            overlay.clone(),
            hydrator_view,
        ));
        let gate = std::sync::Arc::new(fusefs::ReadyGate::new(true));
        let mounted =
            match fusefs::mount_repo_with_gate(cfg.clone(), resolver.clone(), engine, gate.clone())
            {
                Ok(mounted) => std::sync::Arc::new(mounted),
                Err(error) => {
                    hydrator.stop();
                    sizes.stop();
                    let _ = overlay.close();
                    let _ = snapshot.close();
                    return Err(error);
                }
            };
        let runtime = std::sync::Arc::new(RepoRuntime {
            config: RwLock::new(cfg.clone()),
            gate,
            mounted,
            hydrator: hydrator.clone(),
            resolver,
            snapshot,
            overlay,
            sizes: sizes.clone(),
            status: Mutex::new(runtime_status(&cfg, &head, &reference, generation)),
            head_lock: Mutex::new(()),
            background_started: AtomicBool::new(false),
            background: Mutex::new(Vec::new()),
            worker_context: ctx.child(),
            worker: Mutex::new(None),
        });
        sizes.start(&runtime.worker_context);
        hydrator.start(self.hydration_workers());
        runtime
            .status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .state = STATE_MOUNTED.to_owned();
        self.runtimes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(cfg.id, runtime.clone());
        self.start_runtime_background(runtime);
        Ok(())
    }

    #[cfg(unix)]
    fn persist_prepare_failure(
        &self,
        ctx: &OpContext,
        cfg: &model::RepoConfig,
        error: &Error,
    ) -> Result<(), Error> {
        let status_ctx = OpContext::detached_with_timeout(PREPARE_STATE_WRITE_TIMEOUT);
        let message = sanitized_prepare_error(error, cfg);
        self.registry.update_prepare_state_for_config(
            &status_ctx,
            cfg,
            model::PREPARE_STATE_FAILED,
            &message,
        )?;
        let _ = ctx;
        Ok(())
    }

    #[cfg(unix)]
    fn fail_prepare_setup<T>(
        &self,
        ctx: &OpContext,
        cfg: &model::RepoConfig,
        error: Error,
    ) -> Result<T, Error> {
        self.persist_prepare_failure(ctx, cfg, &error)?;
        Err(error)
    }

    #[cfg(all(test, unix))]
    fn run_prepare_attempt(&self, ctx: &OpContext, cfg: &model::RepoConfig) -> Result<(), Error> {
        let current = self.registry.get_repo(ctx, &cfg.name)?;
        if current.config_version != cfg.config_version {
            return Err(Error::repo_changed("repo config changed"));
        }
        let runtime = self
            .runtimes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&cfg.id)
            .cloned()
            .ok_or_else(|| Error::new(model::ErrorKind::Other, "repo runtime is not active"))?;
        PrepareDeps {
            root: self.root.clone(),
            registry: self.registry.clone(),
            git: self.git.clone(),
            logger: self.logger.clone(),
        }
        .run_prepare_attempt(ctx, cfg, &runtime)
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
        #[cfg(unix)]
        if let Some(runtime) = self
            .runtimes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&cfg.id)
            .cloned()
        {
            let mut status = runtime
                .status
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            if status.state == STATE_MOUNTED && !is_mounted(&cfg.mount_path) {
                status.state = STATE_UNMOUNTED.to_owned();
            }
            apply_blob_cache_stats(&mut status, &cfg.blob_cache_dir);
            apply_overlay_status(ctx, &mut status, &cfg);
            return Ok(status);
        }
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
        if !cfg.remote_refresh_disabled
            && let Ok(fetch_head) = std::fs::metadata(cfg.git_dir.join("FETCH_HEAD"))
            && let Ok(modified) = fetch_head.modified()
            && (cfg.required_commit.is_empty()
                || cfg
                    .acquired_at
                    .is_some_and(|acquired_at| modified > acquired_at))
        {
            status.last_fetch_at = Some(modified);
            status.last_fetch_result = "ok".to_owned();
        }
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
        apply_blob_cache_stats(&mut status, &cfg.blob_cache_dir);
        apply_overlay_status(ctx, &mut status, &cfg);
        Ok(status)
    }

    pub fn remove_repo(&self, ctx: &OpContext, name: &str) -> Result<(), Error> {
        let cfg = self.registry.get_repo(ctx, name)?;
        self.with_repo_prepare_lock(ctx, &cfg.name, || {
            self.with_repo_config_lock(ctx, &cfg.name, || {
                let latest = self.registry.get_repo(ctx, name)?;
                if latest.config_version != cfg.config_version {
                    return Err(Error::repo_changed("repo config changed"));
                }
                #[cfg(unix)]
                {
                    let mut latest = latest;
                    self.fill_paths(&mut latest);
                    let managed_here = self
                        .runtimes
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .contains_key(&latest.id);
                    if managed_here {
                        self.unmount_runtime_by_id(ctx, &latest.id)?;
                    } else if self.daemon_is_running()? {
                        self.enqueue_lifecycle_and_wait(ctx, &latest, LifecycleAction::Unmount)?;
                    } else if is_mounted(&latest.mount_path) {
                        return Err(Error::new(
                            model::ErrorKind::Other,
                            "repository mount has no active daemon owner",
                        ));
                    }
                    if is_mounted(&latest.mount_path) {
                        return Err(Error::new(
                            model::ErrorKind::Other,
                            "repository remains mounted after daemon unmount acknowledgement",
                        ));
                    }
                }
                self.registry.remove_repo(ctx, name)
            })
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

    /// Reconcile registered repositories and keep their runtime workers alive
    /// until cancellation. The CLI owns signal handling and passes its context.
    pub fn run_daemon(&self, ctx: &OpContext) -> Result<(), Error> {
        #[cfg(not(unix))]
        {
            let _ = ctx;
            Err(Error::new(
                model::ErrorKind::Other,
                "daemon FUSE runtime is unsupported on this platform",
            ))
        }
        #[cfg(unix)]
        {
            let _daemon_lock = self.acquire_daemon_lock()?;
            let daemon_id = next_config_version();
            let _shutdown_requests = LifecycleShutdownGuard {
                registry: self.registry.clone(),
                daemon_id: daemon_id.clone(),
            };
            self.registry.recover_lifecycle(ctx, now_unix_nanos())?;
            self.process_lifecycle_commands(ctx, &daemon_id)?;
            self.sync_registered_repos(ctx)?;
            loop {
                let deadline = std::time::Instant::now() + Duration::from_secs(3);
                while std::time::Instant::now() < deadline {
                    if ctx.check().is_err() {
                        break;
                    }
                    std::thread::sleep(LIFECYCLE_POLL_INTERVAL);
                }
                if let Err(error) = ctx.check() {
                    if error.is_cancelled() {
                        let shutdown_ctx =
                            OpContext::detached_with_timeout(PREPARE_STATE_WRITE_TIMEOUT);
                        let status_result = self.registry.fail_daemon_lifecycle(
                            &shutdown_ctx,
                            &daemon_id,
                            "daemon is shutting down before lifecycle command completed",
                        );
                        let cleanup_result = self.unmount_all_runtimes(ctx);
                        return match (status_result, cleanup_result) {
                            (Ok(()), Ok(())) => Ok(()),
                            (Err(status), Ok(())) => Err(status),
                            (Ok(()), Err(cleanup)) => Err(cleanup),
                            (Err(status), Err(cleanup)) => Err(Error::combine(status, cleanup)),
                        };
                    }
                    return Err(error);
                }
                self.process_lifecycle_commands(ctx, &daemon_id)?;
                self.sync_registered_repos(ctx)?;
            }
        }
    }

    #[cfg(unix)]
    fn acquire_daemon_lock(&self) -> Result<AdvisoryLock, Error> {
        use std::{fs::OpenOptions, os::fd::AsRawFd, os::unix::fs::OpenOptionsExt};
        let lock_dir = self.root.join("config");
        std::fs::create_dir_all(&lock_dir)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(lock_dir.join("daemon.lock"))?;
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result == 0 {
            return Ok(AdvisoryLock(file));
        }
        let error = std::io::Error::last_os_error();
        if matches!(error.raw_os_error(), Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN)
        {
            return Err(Error::new(
                model::ErrorKind::Other,
                "daemon is already running for this state root",
            ));
        }
        Err(Error::filesystem(error))
    }

    #[cfg(unix)]
    fn daemon_is_running(&self) -> Result<bool, Error> {
        match self.acquire_daemon_lock() {
            Ok(lock) => {
                drop(lock);
                Ok(false)
            }
            Err(error) if error.message().contains("daemon is already running") => Ok(true),
            Err(error) => Err(error),
        }
    }

    #[cfg(unix)]
    fn process_lifecycle_commands(&self, ctx: &OpContext, daemon_id: &str) -> Result<(), Error> {
        loop {
            ctx.check()?;
            let lease_until = now_unix_nanos()
                .saturating_add(LIFECYCLE_COMMAND_LEASE.as_nanos().min(i64::MAX as u128) as i64);
            let Some(command) = self.registry.claim_lifecycle(ctx, daemon_id, lease_until)? else {
                return Ok(());
            };
            let command_ctx = ctx.with_timeout(LIFECYCLE_COMMAND_TIMEOUT);
            let result = self.execute_lifecycle_command(&command_ctx, &command);
            let failure = result.as_ref().err().map(|error| {
                let cfg = self
                    .registry
                    .get_repo(&command_ctx, &command.repo_name)
                    .ok();
                sanitize_lifecycle_error(error, cfg.as_ref())
            });
            let persist_ctx = OpContext::detached_with_timeout(PREPARE_STATE_WRITE_TIMEOUT);
            self.registry.finish_lifecycle(
                &persist_ctx,
                &command.command_id,
                daemon_id,
                failure.as_deref(),
            )?;
        }
    }

    #[cfg(unix)]
    fn execute_lifecycle_command(
        &self,
        ctx: &OpContext,
        command: &registry::LifecycleCommand,
    ) -> Result<(), Error> {
        let mut cfg = self.registry.get_repo(ctx, &command.repo_name)?;
        if cfg.id != command.repo_id || cfg.config_version != command.config_version {
            return Err(Error::repo_changed("repo config changed"));
        }
        self.fill_paths(&mut cfg);
        match command.action {
            LifecycleAction::Unmount => {
                self.unmount_runtime_by_id(ctx, &cfg.id)?;
                if is_mounted(&cfg.mount_path) {
                    return Err(Error::new(
                        model::ErrorKind::Other,
                        "repository mount is not owned by this daemon",
                    ));
                }
                self.registry.set_mount_intent(ctx, &cfg, false)
            }
            LifecycleAction::Remount => {
                if !cfg.enabled {
                    return Err(Error::new(
                        model::ErrorKind::Other,
                        "repository is disabled",
                    ));
                }
                self.unmount_runtime_by_id(ctx, &cfg.id)?;
                self.registry.set_mount_intent(ctx, &cfg, true)?;
                if cfg.prepare_state == model::PREPARE_STATE_SYNC_PREPARING {
                    return Err(Error::not_ready("repository preparation is in progress"));
                }
                if cfg.prepare_state == model::PREPARE_STATE_PREPARING
                    || cfg.prepare_state == model::PREPARE_STATE_FAILED
                {
                    return self.prepare(ctx, &cfg.name);
                }
                self.mount_ready_repo(ctx, &cfg)
            }
        }
    }

    #[cfg(unix)]
    fn enqueue_lifecycle_and_wait(
        &self,
        ctx: &OpContext,
        cfg: &model::RepoConfig,
        action: LifecycleAction,
    ) -> Result<(), Error> {
        let command_id = next_config_version();
        let expires_at = now_unix_nanos()
            .saturating_add(LIFECYCLE_REQUEST_TTL.as_nanos().min(i64::MAX as u128) as i64);
        self.registry
            .enqueue_lifecycle(ctx, &command_id, cfg, action, expires_at)?;
        let wait_ctx = ctx.with_timeout(LIFECYCLE_WAIT_TIMEOUT);
        loop {
            if let Err(error) = wait_ctx.check() {
                let cancelled = error.is_cancelled();
                let message = if cancelled {
                    "caller cancelled before daemon completed lifecycle request"
                } else {
                    "daemon did not process lifecycle request before timeout (is it running?)"
                };
                let status_ctx = OpContext::detached_with_timeout(PREPARE_STATE_WRITE_TIMEOUT);
                self.registry
                    .fail_lifecycle_timeout(&status_ctx, &command_id, message)?;
                let Some(command) = self.registry.get_lifecycle(&status_ctx, &command_id)? else {
                    return Err(Error::new(
                        model::ErrorKind::Other,
                        "daemon lifecycle request disappeared before completion",
                    ));
                };
                return match command.state.as_str() {
                    "succeeded" => Ok(()),
                    "failed" => Err(Error::new(model::ErrorKind::Other, command.result)),
                    "claimed" => Err(Error::new(
                        model::ErrorKind::Other,
                        "daemon is still processing lifecycle request; the action may complete after the caller stops waiting",
                    )),
                    _ if cancelled => Err(error),
                    _ => Err(Error::new(model::ErrorKind::Other, message)),
                };
            }
            if let Some(command) = self.registry.get_lifecycle(&wait_ctx, &command_id)? {
                match command.state.as_str() {
                    "succeeded" => return Ok(()),
                    "failed" => {
                        return Err(Error::new(model::ErrorKind::Other, command.result));
                    }
                    _ => {}
                }
            } else {
                return Err(Error::new(
                    model::ErrorKind::Other,
                    "daemon lifecycle request disappeared before completion",
                ));
            }
            std::thread::sleep(LIFECYCLE_POLL_INTERVAL);
        }
    }

    #[cfg(unix)]
    fn sync_registered_repos(&self, ctx: &OpContext) -> Result<(), Error> {
        let repos = self.registry.list_repos(ctx)?;
        let registered: std::collections::HashSet<_> =
            repos.iter().map(|repo| repo.id.clone()).collect();
        for cfg in repos {
            if !cfg.enabled {
                if let Err(error) = self.unmount_runtime_by_id(ctx, &cfg.id) {
                    log_service_error(&self.logger, "repo unmount failed", &cfg.name, &error);
                }
                continue;
            }

            if self
                .registry
                .mount_intent(ctx, &cfg.id, &cfg.config_version)?
                == Some(false)
            {
                if let Err(error) = self.unmount_runtime_by_id(ctx, &cfg.id) {
                    log_service_error(
                        &self.logger,
                        "repo unmount intent failed",
                        &cfg.name,
                        &error,
                    );
                }
                continue;
            }

            let runtime = self
                .runtimes
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&cfg.id)
                .cloned();
            if let Some(runtime) = runtime.as_ref() {
                let current = runtime.config.read().unwrap_or_else(|p| p.into_inner());
                if current.config_version != cfg.config_version {
                    drop(current);
                    if let Err(error) = self.unmount_runtime_by_id(ctx, &cfg.id) {
                        log_service_error(
                            &self.logger,
                            "repo config remount unmount failed",
                            &cfg.name,
                            &error,
                        );
                        continue;
                    }
                } else {
                    drop(current);
                    *runtime.config.write().unwrap_or_else(|p| p.into_inner()) = cfg.clone();
                    let status = runtime
                        .status
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .clone();
                    if cfg.prepare_state == model::PREPARE_STATE_READY
                        && status.state == STATE_MOUNTED
                        && !runtime.background_started.load(Ordering::Acquire)
                    {
                        self.start_runtime_background(runtime.clone());
                    }
                    continue;
                }
            }

            if cfg.prepare_state == model::PREPARE_STATE_SYNC_PREPARING {
                continue;
            }
            if cfg.prepare_state == model::PREPARE_STATE_PREPARING {
                if let Err(error) = self.prepare(ctx, &cfg.name) {
                    log_service_error(&self.logger, "repo async prepare failed", &cfg.name, &error);
                }
                continue;
            }
            if cfg.prepare_state == model::PREPARE_STATE_FAILED {
                continue;
            }
            if self.mount_retry_pending(&cfg.id) {
                continue;
            }
            match self.mount_ready_repo(ctx, &cfg) {
                Ok(()) => {
                    self.mount_failures
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&cfg.id);
                }
                Err(error) => {
                    self.record_mount_failure(&cfg.id);
                    log_service_error(&self.logger, "repo mount failed", &cfg.name, &error);
                }
            }
        }

        let active: Vec<_> = self
            .runtimes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .keys()
            .cloned()
            .collect();
        for id in active {
            if !registered.contains(&id) {
                if let Err(error) = self.unmount_runtime_by_id(ctx, &id) {
                    log_service_error(&self.logger, "removed repo unmount failed", &id.0, &error);
                }
            }
        }
        self.mount_failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|id, _| registered.contains(id));
        Ok(())
    }

    #[cfg(unix)]
    fn mount_retry_pending(&self, id: &model::RepoId) -> bool {
        self.mount_failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .is_some_and(|failure| failure.last_attempt.elapsed() < failure.backoff)
    }

    #[cfg(unix)]
    fn record_mount_failure(&self, id: &model::RepoId) {
        let mut failures = self
            .mount_failures
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let failure = failures.entry(id.clone()).or_insert(MountFailure {
            last_attempt: std::time::Instant::now(),
            backoff: Duration::from_secs(30),
        });
        if failure.last_attempt.elapsed() >= failure.backoff {
            failure.backoff = (failure.backoff * 2).min(Duration::from_secs(5 * 60));
        }
        failure.last_attempt = std::time::Instant::now();
    }

    #[cfg(unix)]
    fn unmount_runtime_by_id(&self, _ctx: &OpContext, id: &model::RepoId) -> Result<(), Error> {
        let runtime = self
            .runtimes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .cloned();
        let Some(runtime) = runtime else {
            return Ok(());
        };
        stop_runtime(runtime)?;
        self.runtimes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
        Ok(())
    }

    #[cfg(unix)]
    fn unmount_all_runtimes(&self, ctx: &OpContext) -> Result<(), Error> {
        let ids: Vec<_> = self
            .runtimes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .keys()
            .cloned()
            .collect();
        let mut first_error = None;
        for id in ids {
            if let Err(error) = self.unmount_runtime_by_id(ctx, &id) {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    #[cfg(unix)]
    fn start_runtime_background(&self, runtime: std::sync::Arc<RepoRuntime>) {
        Self::start_runtime_background_inner(runtime, self.git.clone(), self.logger.clone());
    }

    #[cfg(unix)]
    fn start_runtime_background_inner(
        runtime: std::sync::Arc<RepoRuntime>,
        git: std::sync::Arc<gitstore::Store>,
        logger: Logger,
    ) {
        if runtime.background_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let cfg = runtime
            .config
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let watch_context = runtime.worker_context.child();
        let watch_runtime = runtime.clone();
        let watch_git = git.clone();
        let watch_logger = logger.clone();
        let watch_cfg = cfg.clone();
        let watcher = std::thread::Builder::new()
            .name(format!("artifact-fs-watch-{}", cfg.name))
            .spawn(move || {
                let mut poller = crate::watcher::Poller::new(Duration::from_millis(500));
                let mut callback = || {
                    if let Err(error) =
                        on_head_changed(&watch_context, &watch_git, &watch_runtime, &watch_logger)
                    {
                        if !error.is_cancelled() {
                            log_service_error(
                                &watch_logger,
                                "HEAD refresh failed",
                                &watch_cfg.name,
                                &error,
                            );
                        }
                    }
                };
                if let Err(error) = poller.watch(&watch_context, &watch_cfg.git_dir, &mut callback)
                {
                    if !error.is_cancelled() {
                        log_service_error(
                            &watch_logger,
                            "HEAD watcher stopped",
                            &watch_cfg.name,
                            &error,
                        );
                    }
                }
            });
        match watcher {
            Ok(watcher) => runtime
                .background
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(watcher),
            Err(error) => log_service_error(
                &logger,
                "failed to start HEAD watcher",
                &cfg.name,
                &Error::filesystem(error),
            ),
        }

        let refresh_context = runtime.worker_context.child();
        let refresh_runtime = runtime.clone();
        let refresh_git = git;
        let refresh_logger = logger.clone();
        match std::thread::Builder::new()
            .name(format!("artifact-fs-refresh-{}", cfg.name))
            .spawn(move || {
                run_refresh_loop(
                    &refresh_context,
                    &refresh_git,
                    &refresh_runtime,
                    &refresh_logger,
                )
            }) {
            Ok(refresh) => runtime
                .background
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(refresh),
            Err(error) => log_service_error(
                &logger,
                "failed to start remote refresh loop",
                &cfg.name,
                &Error::filesystem(error),
            ),
        }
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
        #[cfg(unix)]
        {
            let runtimes =
                std::mem::take(&mut *self.runtimes.lock().unwrap_or_else(|p| p.into_inner()));
            let mut remaining = std::collections::HashMap::new();
            let mut entries = runtimes.into_iter();
            while let Some((id, runtime)) = entries.next() {
                if let Err(error) = stop_runtime(runtime.clone()) {
                    remaining.insert(id, runtime);
                    remaining.extend(entries);
                    *self.runtimes.lock().unwrap_or_else(|p| p.into_inner()) = remaining;
                    return Err(error);
                }
            }
            self.git.close();
            self.registry.close()
        }
        #[cfg(not(unix))]
        {
            self.git.close();
            self.registry.close()
        }
    }
}

#[cfg(unix)]
fn runtime_status(
    cfg: &model::RepoConfig,
    head: &str,
    reference: &str,
    generation: i64,
) -> model::RepoRuntimeState {
    model::RepoRuntimeState {
        repo_id: cfg.id.clone(),
        current_head_oid: head.to_owned(),
        current_head_ref: reference.to_owned(),
        snapshot_generation: generation,
        last_fetch_result: "never".to_owned(),
        state: cfg.prepare_state.clone(),
        prepare_error: cfg.prepare_error.clone(),
        source_ref: cfg.branch.clone(),
        required_commit: cfg.required_commit.clone(),
        acquisition: if cfg.required_commit.is_empty() {
            "not_required".to_owned()
        } else {
            "pending".to_owned()
        },
        remote_refresh_disabled: cfg.remote_refresh_disabled,
        ..model::RepoRuntimeState::default()
    }
}

fn apply_blob_cache_stats(status: &mut model::RepoRuntimeState, cache_dir: &Path) {
    fn visit(path: &Path, count: &mut i64, bytes: &mut i64) {
        let Ok(entries) = std::fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.is_dir() {
                visit(&path, count, bytes);
            } else if metadata.is_file()
                && matches!(entry.file_name().to_str().map(str::len), Some(40 | 64))
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.bytes().all(|byte| byte.is_ascii_hexdigit()))
            {
                *count += 1;
                *bytes += metadata.len() as i64;
            }
        }
    }

    let mut count = 0;
    let mut bytes = 0;
    visit(cache_dir, &mut count, &mut bytes);
    status.hydrated_blob_count = count;
    status.hydrated_blob_bytes = bytes;
}

fn apply_overlay_status(
    ctx: &OpContext,
    status: &mut model::RepoRuntimeState,
    cfg: &model::RepoConfig,
) {
    if !cfg.overlay_db_path.exists() {
        return;
    }
    if let Ok(overlay) = crate::overlay::Store::open(ctx, cfg) {
        status.dirty_overlay = overlay.dirty_count(ctx).is_ok_and(|count| count > 0);
        let _ = overlay.close();
    }
}

#[cfg(unix)]
fn on_head_changed(
    ctx: &OpContext,
    git: &std::sync::Arc<gitstore::Store>,
    runtime: &std::sync::Arc<RepoRuntime>,
    logger: &Logger,
) -> Result<(), Error> {
    let _head = runtime.head_lock.lock().unwrap_or_else(|p| p.into_inner());
    ctx.check()?;
    let cfg = runtime
        .config
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if !cfg.required_commit.is_empty() {
        return Ok(());
    }
    let (head, reference) = model::GitStore::resolve_head(&**git, ctx, &cfg)?;
    let previous = runtime
        .status
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    if head == previous.current_head_oid {
        if reference != previous.current_head_ref {
            runtime.snapshot.update_head_ref(ctx, &reference)?;
            runtime
                .status
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .current_head_ref = reference;
        }
        return Ok(());
    }

    let nodes = model::GitStore::build_tree_index(&**git, ctx, &cfg, &head)?;
    let (stored_head, stored_ref, current_generation) = runtime.snapshot.read_state(ctx)?;
    let generation = if stored_head == head && stored_ref == reference && current_generation > 0 {
        current_generation
    } else {
        runtime
            .snapshot
            .publish_generation(ctx, &head, &reference, &nodes)?
    };
    let commit_time =
        model::GitStore::commit_timestamp(&**git, ctx, &cfg, &head).unwrap_or_default();
    if let Err(error) = runtime.resolver.transition(|| {
        runtime.overlay.reconcile_checked(ctx, &|path| {
            runtime.snapshot.lookup_node(ctx, generation, path)
        })?;
        runtime.resolver.set_commit_time(commit_time);
        runtime.resolver.set_generation(generation);
        Ok(())
    }) {
        if !error.is_cancelled() {
            schedule_head_retry(runtime.clone(), git.clone(), logger.clone());
        }
        return Err(error);
    }
    {
        let mut status = runtime.status.lock().unwrap_or_else(|p| p.into_inner());
        status.current_head_oid = head;
        status.current_head_ref = reference;
        status.snapshot_generation = generation;
    }
    runtime
        .snapshot
        .prune_generations(ctx, (previous.snapshot_generation).min(generation - 1))?;
    Ok(())
}

#[cfg(unix)]
fn schedule_head_retry(
    runtime: std::sync::Arc<RepoRuntime>,
    git: std::sync::Arc<gitstore::Store>,
    logger: Logger,
) {
    if runtime.worker_context.check().is_err() {
        return;
    }
    let retry_runtime = runtime.clone();
    let retry_context = runtime.worker_context.child();
    let name = runtime
        .config
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .name
        .clone();
    let retry = std::thread::Builder::new()
        .name(format!("artifact-fs-head-retry-{name}"))
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(1));
            if retry_context.check().is_err() {
                return;
            }
            if let Err(error) = on_head_changed(&retry_context, &git, &retry_runtime, &logger) {
                if !error.is_cancelled() {
                    log_service_error(&logger, "HEAD retry failed", &name, &error);
                }
            }
        });
    if let Ok(retry) = retry {
        runtime
            .background
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(retry);
    }
}

#[cfg(unix)]
fn run_refresh_loop(
    ctx: &OpContext,
    git: &gitstore::Store,
    runtime: &RepoRuntime,
    logger: &Logger,
) {
    let initial = runtime
        .config
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .refresh_interval;
    let mut interval = if initial.is_zero() {
        Duration::from_secs(30)
    } else {
        initial
    };
    let mut backoff = interval;
    let mut next_fetch = std::time::Instant::now() + interval;
    loop {
        if ctx.check().is_err() {
            return;
        }
        let cfg = runtime
            .config
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let configured = if cfg.refresh_interval.is_zero() {
            Duration::from_secs(30)
        } else {
            cfg.refresh_interval
        };
        if configured != interval {
            interval = configured;
            backoff = interval;
            next_fetch = std::time::Instant::now() + interval;
        }
        let now = std::time::Instant::now();
        if now < next_fetch {
            let wait = (next_fetch - now).min(Duration::from_millis(250));
            let tick = ctx.with_timeout(wait);
            let _ = tick.wait_cancelled();
            continue;
        }
        if cfg.remote_refresh_disabled {
            next_fetch = std::time::Instant::now() + interval;
            continue;
        }
        let fetch_ctx = ctx.with_timeout(Duration::from_secs(30));
        let fetch_result = model::GitStore::fetch(git, &fetch_ctx, &cfg);
        if let Err(error) = fetch_result {
            let message = auth::redact_log_string(error.message(), &[&cfg.remote_url]);
            {
                let mut status = runtime.status.lock().unwrap_or_else(|p| p.into_inner());
                status.state = "degraded".to_owned();
                status.last_fetch_result = message.clone();
                status.last_fetch_at = Some(std::time::SystemTime::now());
            }
            let _ = logger.warn(
                "remote refresh failed",
                &[
                    crate::logging::Field::string("repo", &cfg.name),
                    crate::logging::Field::string("error", message),
                ],
            );
            let max_backoff = Duration::from_secs(10 * 60).max(interval);
            backoff = (backoff * 2).min(max_backoff);
            next_fetch = std::time::Instant::now() + backoff;
            continue;
        }
        let ahead_behind = model::GitStore::compute_ahead_behind(git, &fetch_ctx, &cfg);
        {
            let mut status = runtime.status.lock().unwrap_or_else(|p| p.into_inner());
            status.last_fetch_result = "ok".to_owned();
            status.last_fetch_at = Some(std::time::SystemTime::now());
            if is_mounted(&cfg.mount_path) {
                status.state = STATE_MOUNTED.to_owned();
            }
            if let Ok((ahead, behind, diverged)) = ahead_behind {
                status.ahead_count = ahead;
                status.behind_count = behind;
                status.diverged = diverged;
            }
        }
        backoff = interval;
        next_fetch = std::time::Instant::now() + interval;
    }
}

#[cfg(unix)]
fn log_service_error(logger: &Logger, message: &str, repo: &str, error: &Error) {
    let _ = logger.error(
        message,
        &[
            crate::logging::Field::string("repo", repo),
            crate::logging::Field::string("error", error.to_string()),
        ],
    );
}

#[cfg(unix)]
impl PrepareDeps {
    fn run_prepare_attempt(
        &self,
        ctx: &OpContext,
        cfg: &model::RepoConfig,
        runtime: &RepoRuntime,
    ) -> Result<(), Error> {
        ctx.check()?;
        with_repo_lock_at(&self.root, ctx, &cfg.name, ".prepare.lock", || {
            let current = self.registry.get_repo(ctx, &cfg.name)?;
            if current.config_version != cfg.config_version {
                return Err(Error::repo_changed("repo config changed"));
            }
            if !cfg.required_commit.is_empty() {
                let source = model::GitStore::prepare_source(
                    &*self.git,
                    ctx,
                    cfg,
                    &model::SourceRequirement {
                        ref_name: cfg.branch.clone(),
                        required_commit: cfg.required_commit.clone(),
                        depth: cfg.history_depth,
                    },
                )?;
                validate_prepared_source(cfg, &source)?;
                if source.acquired
                    || cfg.acquired_ref != source.ref_name
                    || !cfg.acquired_commit.eq_ignore_ascii_case(&source.commit)
                    || cfg.acquired_at.is_none()
                {
                    self.registry.record_acquisition(ctx, cfg, &source)?;
                }
            } else if cfg.prepared_git_dir {
                model::GitStore::validate_prepared_git_dir(&*self.git, ctx, cfg)?;
                model::GitStore::fetch_ref_noninteractive(&*self.git, ctx, cfg, &cfg.fetch_ref)?;
                model::GitStore::prepare_fetched_branch(&*self.git, ctx, cfg, &cfg.fetch_ref)?;
                self.git.ensure_index_initialized(ctx, cfg)?;
            } else if cfg.git_dir.exists() && !cfg.remote_url.trim().is_empty() {
                self.git.configure_remote_with_credentials(ctx, cfg)?;
                self.git
                    .fetch_ref_with_credentials(ctx, cfg, &cfg.fetch_ref)?;
                model::GitStore::prepare_fetched_branch(&*self.git, ctx, cfg, &cfg.fetch_ref)?;
            } else {
                model::GitStore::clone_blobless(&*self.git, ctx, cfg)?;
            }
            let (head, reference) = model::GitStore::resolve_head(&*self.git, ctx, cfg)?;
            let nodes = model::GitStore::build_tree_index(&*self.git, ctx, cfg, &head)?;
            let commit_time = model::GitStore::commit_timestamp(&*self.git, ctx, cfg, &head)?;
            with_repo_lock_at(&self.root, ctx, &cfg.name, ".lock", || {
                let latest = self.registry.get_repo(ctx, &cfg.name)?;
                if latest.config_version != cfg.config_version {
                    return Err(Error::repo_changed("repo config changed"));
                }
                let (published_head, published_ref, current_generation) =
                    runtime.snapshot.read_state(ctx)?;
                let generation = if published_head == head
                    && published_ref == reference
                    && current_generation > 0
                {
                    current_generation
                } else {
                    model::SnapshotStore::publish_generation(
                        &*runtime.snapshot,
                        ctx,
                        &head,
                        &reference,
                        &nodes,
                    )?
                };
                runtime.resolver.set_generation(generation);
                runtime.resolver.set_commit_time(commit_time);
                self.registry.update_prepare_state_for_config(
                    ctx,
                    cfg,
                    model::PREPARE_STATE_READY,
                    "",
                )?;
                {
                    let mut status = runtime.status.lock().unwrap_or_else(|p| p.into_inner());
                    status.current_head_oid = head.clone();
                    status.current_head_ref = reference.clone();
                    status.snapshot_generation = generation;
                    status.prepare_error.clear();
                }
                Ok(())
            })
        })
    }
}

#[cfg(unix)]
fn with_repo_lock_at<T>(
    root: &Path,
    ctx: &OpContext,
    repo_name: &str,
    suffix: &str,
    operation: impl FnOnce() -> Result<T, Error>,
) -> Result<T, Error> {
    model::validate_repo_name(repo_name)?;
    let lock_dir = root.join("config").join("locks");
    std::fs::create_dir_all(&lock_dir)?;
    let path = lock_dir.join(format!("{repo_name}{suffix}"));
    let _lock = acquire_advisory_lock(ctx, &path)?;
    operation()
}

#[cfg(unix)]
fn stop_runtime(runtime: std::sync::Arc<RepoRuntime>) -> Result<(), Error> {
    // Preserve workers and stores when unmount reports an error. The FUSE
    // adapter currently consumes its session handle before joining, so this
    // retains service state for diagnosis but cannot guarantee unmount retry.
    runtime.mounted.unmount()?;
    runtime.worker_context.cancel();
    runtime.gate.mark_failed(Some(Error::cancelled()));
    if let Some(worker) = runtime
        .worker
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take()
    {
        let _ = worker.join();
    }
    for background in
        std::mem::take(&mut *runtime.background.lock().unwrap_or_else(|p| p.into_inner()))
    {
        let _ = background.join();
    }
    runtime.hydrator.stop();
    runtime.sizes.stop();
    let _ = runtime.snapshot.close();
    let _ = runtime.overlay.close();
    runtime
        .status
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .state = STATE_UNMOUNTED.to_owned();
    Ok(())
}

#[cfg(unix)]
fn persist_async_prepare_failure(
    root: &Path,
    registry: &registry::Store,
    cfg: &model::RepoConfig,
    error: &Error,
) -> Option<Error> {
    let ctx = OpContext::detached_with_timeout(PREPARE_STATE_WRITE_TIMEOUT);
    let message = sanitized_prepare_error(error, cfg);
    with_repo_lock_at(root, &ctx, &cfg.name, ".lock", || {
        registry.update_prepare_state_for_config(&ctx, cfg, model::PREPARE_STATE_FAILED, &message)
    })
    .err()
}

#[cfg(unix)]
fn sanitized_prepare_error(error: &Error, cfg: &model::RepoConfig) -> String {
    let raw = if error.is_deadline_exceeded() {
        "prepare timed out"
    } else if error.is_cancelled() {
        "prepare canceled"
    } else {
        error.message()
    };
    auth::redact_log_string(raw, &[&cfg.remote_url])
}

#[cfg(unix)]
fn sanitize_lifecycle_error(error: &Error, cfg: Option<&model::RepoConfig>) -> String {
    let message = if error.is_deadline_exceeded() {
        "lifecycle operation timed out"
    } else if error.is_cancelled() {
        "daemon is shutting down before lifecycle command completed"
    } else if error.kind() == &model::ErrorKind::RepoChanged {
        "repo config changed"
    } else {
        error.message()
    };
    let remotes: Vec<&str> = cfg
        .map(|config| vec![config.remote_url.as_str()])
        .unwrap_or_default();
    auth::redact_log_string(message, &remotes)
}

#[cfg(unix)]
fn now_unix_nanos() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .min(i64::MAX as u128) as i64
}

fn validate_prepared_source(
    cfg: &model::RepoConfig,
    source: &model::PreparedSource,
) -> Result<(), Error> {
    if !source.verified
        || source.ref_name != cfg.branch
        || !source.commit.eq_ignore_ascii_case(&cfg.required_commit)
    {
        return Err(Error::new(
            model::ErrorKind::Other,
            "fixed source preparation did not verify the required commit",
        ));
    }
    Ok(())
}

// A supplied Git directory may contain local branches and staged changes.
// Fixed-source acquisition replaces the directory, so reject the combination
// both at registration and when reopening configurations saved by older Rust builds.
fn validate_prepared_git_source(cfg: &model::RepoConfig) -> Result<(), Error> {
    if cfg.prepared_git_dir && !cfg.required_commit.is_empty() {
        return Err(Error::new(
            model::ErrorKind::Other,
            "--prepared-gitdir is not supported with --require-commit",
        ));
    }
    Ok(())
}

fn validate_source_receipt(cfg: &model::RepoConfig) -> Result<(), Error> {
    if cfg.required_commit.is_empty() {
        return Ok(());
    }
    if cfg.acquired_ref != cfg.branch
        || !cfg
            .acquired_commit
            .eq_ignore_ascii_case(&cfg.required_commit)
        || cfg.acquired_at.is_none()
    {
        return Err(Error::not_ready(
            "required source commit has no matching acquisition receipt",
        ));
    }
    Ok(())
}

fn validate_source_head(cfg: &model::RepoConfig, head: &str) -> Result<(), Error> {
    if !cfg.required_commit.is_empty() && !head.eq_ignore_ascii_case(&cfg.required_commit) {
        return Err(Error::new(
            model::ErrorKind::Other,
            "Git HEAD does not match the required source commit",
        ));
    }
    Ok(())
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
struct LifecycleShutdownGuard {
    registry: registry::Store,
    daemon_id: String,
}

#[cfg(unix)]
impl Drop for LifecycleShutdownGuard {
    fn drop(&mut self) {
        let ctx = OpContext::detached_with_timeout(PREPARE_STATE_WRITE_TIMEOUT);
        let _ = self.registry.fail_daemon_lifecycle(
            &ctx,
            &self.daemon_id,
            "daemon shut down before lifecycle command completed",
        );
    }
}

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

    #[cfg(unix)]
    #[test]
    fn remount_request_without_daemon_times_out_and_is_finalized() {
        let temp = tempfile::tempdir().unwrap();
        let service = service(temp.path());
        service
            .add_repo_with_options(
                &OpContext::background(),
                config(),
                AddRepoOptions { asynchronous: true },
            )
            .unwrap();
        let ctx = OpContext::background().with_timeout(Duration::from_millis(150));
        let error = service.remount_repo(&ctx, "repo").unwrap_err();
        assert!(error.message().contains("is it running?"));
        let connection =
            rusqlite::Connection::open(temp.path().join("config/repos.sqlite")).unwrap();
        let state: String = connection
            .query_row(
                "SELECT state FROM daemon_commands ORDER BY created_at_ns DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(state, "failed");
    }

    #[cfg(unix)]
    #[test]
    fn unmount_without_daemon_is_idempotent_when_mount_is_absent() {
        let temp = tempfile::tempdir().unwrap();
        let service = service(temp.path());
        service
            .add_repo_with_options(
                &OpContext::background(),
                config(),
                AddRepoOptions { asynchronous: true },
            )
            .unwrap();
        service
            .unmount_repo(&OpContext::background(), "repo")
            .unwrap();
        let cfg = service
            .list_repos(&OpContext::background())
            .unwrap()
            .remove(0);
        assert_eq!(
            service
                .registry
                .mount_intent(&OpContext::background(), &cfg.id, &cfg.config_version)
                .unwrap(),
            Some(false)
        );
    }

    #[cfg(unix)]
    #[test]
    fn daemon_state_root_lock_rejects_a_second_service_instance() {
        let temp = tempfile::tempdir().unwrap();
        let first = Arc::new(service(temp.path()));
        let second = service(temp.path());
        let daemon_ctx = OpContext::background();
        let cancel = daemon_ctx.clone();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let daemon = {
            let first = first.clone();
            std::thread::spawn(move || {
                started_tx.send(()).unwrap();
                first.run_daemon(&daemon_ctx)
            })
        };
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        // Let the daemon win its one-shot lock acquisition before probing it;
        // otherwise the probe itself can race startup and take the lock first.
        std::thread::sleep(Duration::from_millis(100));
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if daemon.is_finished() {
                let result = daemon.join().unwrap();
                panic!("first daemon exited before lock probe completed: {result:?}");
            }
            match second.acquire_daemon_lock() {
                Ok(lock) => drop(lock),
                Err(error) if error.message().contains("already running") => break,
                Err(error) => panic!("unexpected daemon lock error: {error}"),
            }
            assert!(
                std::time::Instant::now() < deadline,
                "second service did not observe the state-root lock"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        cancel.cancel();
        daemon.join().unwrap().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn queued_lifecycle_action_fails_if_repo_config_was_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let service = service(temp.path());
        service
            .add_repo_with_options(
                &OpContext::background(),
                config(),
                AddRepoOptions { asynchronous: true },
            )
            .unwrap();
        let old = service
            .list_repos(&OpContext::background())
            .unwrap()
            .remove(0);
        let command_id = "stale-config-command";
        service
            .registry
            .enqueue_lifecycle(
                &OpContext::background(),
                command_id,
                &old,
                LifecycleAction::Unmount,
                now_unix_nanos() + LIFECYCLE_REQUEST_TTL.as_nanos() as i64,
            )
            .unwrap();
        let mut replacement = old.clone();
        replacement.config_version = next_config_version();
        service
            .registry
            .add_repo(&OpContext::background(), replacement)
            .unwrap();

        service
            .process_lifecycle_commands(&OpContext::background(), "test-daemon")
            .unwrap();
        let command = service
            .registry
            .get_lifecycle(&OpContext::background(), command_id)
            .unwrap()
            .unwrap();
        assert_eq!(command.state, "failed");
        assert_eq!(command.result, "repo config changed");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn short_lived_service_unmount_and_remount_are_processed_by_daemon() {
        let (temp, remote) = local_bare_remote();
        let root = temp.path().join("state");
        let daemon_service = Arc::new(service(&root));
        let mount_root = temp.path().join("mounts");
        daemon_service.set_mount_root(mount_root.clone());
        let mut cfg = config();
        cfg.remote_url = remote.to_string_lossy().into_owned();
        daemon_service
            .add_repo(&OpContext::background(), cfg)
            .unwrap();
        let command_service = service(&root);
        let run_context = OpContext::background();
        let daemon_context = run_context.clone();
        let daemon = {
            let daemon_service = daemon_service.clone();
            std::thread::spawn(move || daemon_service.run_daemon(&daemon_context))
        };
        let mount = mount_root.join("repo");

        let result = (|| -> Result<(), String> {
            let deadline = std::time::Instant::now() + Duration::from_secs(15);
            while !is_mounted(&mount) {
                if std::time::Instant::now() >= deadline {
                    return Err("daemon did not mount registered repository".into());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            command_service
                .unmount_repo(&OpContext::background(), "repo")
                .map_err(|error| error.to_string())?;
            if is_mounted(&mount) {
                return Err("daemon acknowledged unmount while mount remained active".into());
            }
            std::thread::sleep(Duration::from_millis(3_200));
            if is_mounted(&mount) {
                return Err("daemon sync remounted repository after unmount intent".into());
            }
            command_service
                .remount_repo(&OpContext::background(), "repo")
                .map_err(|error| error.to_string())?;
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !is_mounted(&mount) {
                if std::time::Instant::now() >= deadline {
                    return Err("daemon acknowledged remount before mount became active".into());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if std::fs::read(mount.join("tracked.txt")).map_err(|error| error.to_string())?
                != b"remote version\n"
            {
                return Err("remounted filesystem did not expose snapshot content".into());
            }
            command_service
                .unmount_repo(&OpContext::background(), "repo")
                .map_err(|error| error.to_string())?;
            if is_mounted(&mount) {
                return Err("daemon acknowledged final unmount while mount remained active".into());
            }
            Ok(())
        })();

        run_context.cancel();
        let (daemon_tx, daemon_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = daemon_tx.send(daemon.join());
        });
        let daemon_result = daemon_rx
            .recv_timeout(Duration::from_secs(15))
            .expect("daemon did not shut down within 15s after cancellation");
        let daemon_result = daemon_result.unwrap();
        let close_result = daemon_service.close();
        command_service.close().unwrap();
        result.unwrap();
        daemon_result.unwrap();
        close_result.unwrap();
        assert!(!is_mounted(&mount));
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

    #[test]
    fn request_prepare_persists_fresh_state_without_starting_a_worker() {
        let temp = tempfile::tempdir().unwrap();
        let service = service(temp.path());
        let mut cfg = config();
        cfg.prepare_state = model::PREPARE_STATE_READY.into();
        cfg.prepare_error = "old failure".into();
        service.prepare_config_defaults(&mut cfg).unwrap();
        cfg.config_version = "previous-config-version".into();
        service
            .registry
            .add_repo(&OpContext::background(), cfg.clone())
            .unwrap();

        service
            .request_prepare(&OpContext::background(), "repo")
            .unwrap();

        let requested = service
            .registry
            .get_repo(&OpContext::background(), "repo")
            .unwrap();
        assert_eq!(requested.prepare_state, model::PREPARE_STATE_PREPARING);
        assert!(requested.prepare_error.is_empty());
        assert_ne!(requested.config_version, cfg.config_version);
        assert!(!requested.git_dir.exists());
        #[cfg(unix)]
        assert!(
            service
                .runtimes
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_empty()
        );
        service.close().unwrap();
    }

    #[test]
    fn request_prepare_accepts_fixed_source_and_persists_fresh_state() {
        let temp = tempfile::tempdir().unwrap();
        let service = service(temp.path());
        let mut cfg = config();
        cfg.required_commit = "0123456789012345678901234567890123456789".into();
        service.prepare_config_defaults(&mut cfg).unwrap();
        cfg.prepare_state = model::PREPARE_STATE_READY.into();
        cfg.config_version = "fixed-version".into();
        service
            .registry
            .add_repo(&OpContext::background(), cfg.clone())
            .unwrap();

        service
            .request_prepare(&OpContext::background(), "repo")
            .unwrap();
        let stored = service
            .registry
            .get_repo(&OpContext::background(), "repo")
            .unwrap();
        assert_eq!(stored.prepare_state, model::PREPARE_STATE_PREPARING);
        assert_ne!(stored.config_version, cfg.config_version);
        assert!(!stored.git_dir.exists());
        service.close().unwrap();
    }

    #[test]
    fn fetch_now_matches_prepare_and_refresh_disabled_errors() {
        let temp = tempfile::tempdir().unwrap();
        let service = service(temp.path());
        for (name, state, disabled, expected) in [
            (
                "preparing",
                model::PREPARE_STATE_PREPARING,
                false,
                "not ready",
            ),
            (
                "sync-preparing",
                model::PREPARE_STATE_SYNC_PREPARING,
                false,
                "not ready",
            ),
            (
                "failed",
                model::PREPARE_STATE_FAILED,
                false,
                "repo prepare failed: old failure",
            ),
            (
                "disabled",
                model::PREPARE_STATE_READY,
                true,
                "remote refresh is disabled for this repository",
            ),
        ] {
            let mut cfg = config();
            cfg.id = RepoId(name.into());
            cfg.name = name.into();
            cfg.prepare_state = state.into();
            cfg.prepare_error = if state == model::PREPARE_STATE_FAILED {
                "old failure".into()
            } else {
                String::new()
            };
            cfg.remote_refresh_disabled = disabled;
            service.prepare_config_defaults(&mut cfg).unwrap();
            service
                .registry
                .add_repo(&OpContext::background(), cfg)
                .unwrap();

            let error = service
                .fetch_now(&OpContext::background(), name)
                .unwrap_err();
            assert!(error.to_string().contains(expected), "{name}: {error}");
            if name == "preparing" || name == "sync-preparing" {
                assert_eq!(error.kind(), &model::ErrorKind::NotReady);
            }
        }
        service.close().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn one_shot_fetch_now_is_visible_in_reconstructed_status() {
        let (temp, remote) = local_bare_remote();
        let service = service(&temp.path().join("state"));
        let mut cfg = config();
        cfg.remote_url = remote.to_string_lossy().into_owned();
        service.add_repo(&OpContext::background(), cfg).unwrap();
        let repo = service
            .list_repos(&OpContext::background())
            .unwrap()
            .remove(0);
        let _ = std::fs::remove_file(repo.git_dir.join("FETCH_HEAD"));

        assert_eq!(
            service
                .status(&OpContext::background(), "repo")
                .unwrap()
                .last_fetch_result,
            "never"
        );
        service.fetch_now(&OpContext::background(), "repo").unwrap();
        let status = service.status(&OpContext::background(), "repo").unwrap();
        assert_eq!(status.last_fetch_result, "ok");
        assert!(status.last_fetch_at.is_some());
        service.close().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fetch_now_updates_managed_runtime_status_after_success() {
        let (temp, remote) = local_bare_remote();
        let service = service(&temp.path().join("state"));
        let mount_root = temp.path().join("mounts");
        service.set_mount_root(mount_root);
        let mut cfg = config();
        cfg.remote_url = remote.to_string_lossy().into_owned();
        service
            .add_repo_with_options(
                &OpContext::background(),
                cfg,
                AddRepoOptions { asynchronous: true },
            )
            .unwrap();
        service.prepare(&OpContext::background(), "repo").unwrap();
        service
            .wait_prepare(&OpContext::background(), "repo")
            .unwrap();

        let work = temp.path().join("work");
        std::fs::write(work.join("tracked.txt"), "advanced remote\n").unwrap();
        run_git(&work, &["add", "tracked.txt"]);
        run_git(&work, &["commit", "-m", "advance remote"]);
        run_git(&work, &["push", "origin", "main"]);

        service.fetch_now(&OpContext::background(), "repo").unwrap();

        let status = service.status(&OpContext::background(), "repo").unwrap();
        assert_eq!(status.last_fetch_result, "ok");
        assert!(status.last_fetch_at.is_some());
        assert_eq!(status.ahead_count, 0);
        assert_eq!(status.behind_count, 1);
        assert!(!status.diverged);
        service
            .unmount_repo(&OpContext::background(), "repo")
            .unwrap();
        service.close().unwrap();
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
    fn async_add_rejects_inline_credentials_and_accepts_fixed_sources() {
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

        let mut fixed = config();
        fixed.required_commit = "0123456789012345678901234567890123456789".into();
        service
            .add_repo_with_options(
                &OpContext::background(),
                fixed,
                AddRepoOptions { asynchronous: true },
            )
            .unwrap();
        let stored = service
            .registry
            .get_repo(&OpContext::background(), "repo")
            .unwrap();
        assert_eq!(stored.prepare_state, model::PREPARE_STATE_PREPARING);
        assert_eq!(
            stored.required_commit,
            "0123456789012345678901234567890123456789"
        );

        service.close().unwrap();
    }

    #[cfg(unix)]
    fn prepared_fixed_source_fixture() -> (tempfile::TempDir, RepoConfig) {
        let (temp, remote) = local_bare_remote();
        let work = temp.path().join("work");
        run_git(&work, &["branch", "local-work"]);
        std::fs::write(work.join("tracked.txt"), "staged local version\n").unwrap();
        run_git(&work, &["add", "tracked.txt"]);
        let mut cfg = config();
        cfg.remote_url = remote.to_string_lossy().into_owned();
        cfg.git_dir = work.join(".git");
        cfg.prepared_git_dir = true;
        cfg.required_commit = git_output(&work, &["rev-parse", "HEAD"]).trim().to_owned();
        (temp, cfg)
    }

    #[cfg(unix)]
    #[test]
    fn async_add_rejects_prepared_fixed_source_without_changing_git_state() {
        let (temp, cfg) = prepared_fixed_source_fixture();
        let service = service(&temp.path().join("state"));
        let original_index = std::fs::read(cfg.git_dir.join("index")).unwrap();
        let original_refs = git_output(&cfg.git_dir, &["show-ref"]);
        let result = service.add_repo_with_options(
            &OpContext::background(),
            cfg.clone(),
            AddRepoOptions { asynchronous: true },
        );
        assert_eq!(
            std::fs::read(cfg.git_dir.join("index")).unwrap(),
            original_index
        );
        assert_eq!(git_output(&cfg.git_dir, &["show-ref"]), original_refs);
        assert!(
            service
                .list_repos(&OpContext::background())
                .unwrap()
                .is_empty()
        );
        assert!(
            result
                .unwrap_err()
                .message()
                .contains("not supported with --require-commit")
        );
        service.close().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn persisted_prepared_fixed_source_is_rejected_before_async_preparation() {
        let (temp, mut cfg) = prepared_fixed_source_fixture();
        let service = service(&temp.path().join("state"));
        service.prepare_config_defaults(&mut cfg).unwrap();
        cfg.prepare_state = model::PREPARE_STATE_PREPARING.into();
        cfg.config_version = "old-rust-config".into();
        let ctx = OpContext::background();
        service.registry.add_repo(&ctx, cfg.clone()).unwrap();
        let original_index = std::fs::read(cfg.git_dir.join("index")).unwrap();
        let original_refs = git_output(&cfg.git_dir, &["show-ref"]);

        let result = service.prepare(&ctx, &cfg.name).and_then(|()| {
            service.wait_prepare(&ctx.with_timeout(Duration::from_secs(10)), &cfg.name)
        });
        service.close().unwrap();
        assert_eq!(
            std::fs::read(cfg.git_dir.join("index")).unwrap(),
            original_index
        );
        assert_eq!(git_output(&cfg.git_dir, &["show-ref"]), original_refs);
        assert!(
            result
                .unwrap_err()
                .message()
                .contains("not supported with --require-commit")
        );
    }

    #[cfg(unix)]
    #[test]
    fn persisted_prepared_fixed_source_is_rejected_before_ready_mount() {
        let (temp, mut cfg) = prepared_fixed_source_fixture();
        let service = service(&temp.path().join("state"));
        service.prepare_config_defaults(&mut cfg).unwrap();
        cfg.prepare_state = model::PREPARE_STATE_READY.into();
        cfg.config_version = "old-rust-config".into();
        cfg.acquired_ref = cfg.branch.clone();
        cfg.acquired_commit = cfg.required_commit.clone();
        cfg.acquired_at = Some(std::time::SystemTime::now());
        let ctx = OpContext::background();
        service.registry.add_repo(&ctx, cfg.clone()).unwrap();
        let original_head = std::fs::read(cfg.git_dir.join("HEAD")).unwrap();
        let original_index = std::fs::read(cfg.git_dir.join("index")).unwrap();
        let original_refs = git_output(&cfg.git_dir, &["show-ref"]);

        let result = service.mount_ready_repo(&ctx, &cfg);
        service.close().unwrap();
        assert_eq!(
            std::fs::read(cfg.git_dir.join("HEAD")).unwrap(),
            original_head
        );
        assert_eq!(
            std::fs::read(cfg.git_dir.join("index")).unwrap(),
            original_index
        );
        assert_eq!(git_output(&cfg.git_dir, &["show-ref"]), original_refs);
        assert!(
            result
                .unwrap_err()
                .message()
                .contains("not supported with --require-commit")
        );
    }

    #[cfg(unix)]
    #[test]
    fn sync_add_prepares_fixed_source_and_persists_receipt() {
        let (temp, remote) = local_bare_remote();
        let work = temp.path().join("work");
        let commit = git_output(&work, &["rev-parse", "HEAD"]).trim().to_owned();
        let state_root = temp.path().join("state");
        let service = service(&state_root);
        let mut cfg = config();
        cfg.remote_url = remote.to_string_lossy().into_owned();
        cfg.required_commit = commit.clone();
        service.add_repo(&OpContext::background(), cfg).unwrap();

        let stored = service
            .registry
            .get_repo(&OpContext::background(), "repo")
            .unwrap();
        assert_eq!(stored.prepare_state, model::PREPARE_STATE_READY);
        assert_eq!(stored.acquired_ref, "refs/heads/main");
        assert_eq!(stored.acquired_commit, commit);
        assert!(stored.acquired_at.is_some());
        let (head, reference) =
            model::GitStore::resolve_head(&*service.git, &OpContext::background(), &stored)
                .unwrap();
        assert_eq!(head, stored.required_commit);
        assert_eq!(reference, "refs/heads/main");
        service.close().unwrap();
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

    #[cfg(target_os = "linux")]
    #[test]
    fn async_prepare_publishes_before_opening_gate_and_unmounts_cleanly() {
        let (temp, remote) = local_bare_remote();
        let state_root = temp.path().join("state");
        let service = service(&state_root);
        let mount_root = temp.path().join("mounts");
        service.set_mount_root(mount_root.clone());
        let mut cfg = config();
        cfg.remote_url = remote.to_string_lossy().into_owned();
        service
            .add_repo_with_options(
                &OpContext::background(),
                cfg,
                AddRepoOptions { asynchronous: true },
            )
            .unwrap();

        service.prepare(&OpContext::background(), "repo").unwrap();
        let mount = mount_root.join("repo");
        service
            .wait_prepare(&OpContext::background(), "repo")
            .unwrap();
        assert_eq!(
            std::fs::read(mount.join("tracked.txt")).unwrap(),
            b"remote version\n"
        );
        let status = service.status(&OpContext::background(), "repo").unwrap();
        assert_eq!(status.state, "mounted");
        assert!(status.snapshot_generation > 0);
        service
            .unmount_repo(&OpContext::background(), "repo")
            .unwrap();
        assert!(!super::is_mounted(&mount));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn run_daemon_prepares_mounts_and_cleans_up_on_cancellation() {
        let (temp, remote) = local_bare_remote();
        let state_root = temp.path().join("state");
        let service = Arc::new(service(&state_root));
        let mount_root = temp.path().join("mounts");
        service.set_mount_root(mount_root.clone());
        let mut cfg = config();
        cfg.remote_url = remote.to_string_lossy().into_owned();
        service
            .add_repo_with_options(
                &OpContext::background(),
                cfg,
                AddRepoOptions { asynchronous: true },
            )
            .unwrap();

        let run_context = OpContext::background();
        let daemon_context = run_context.clone();
        let daemon_service = service.clone();
        let daemon = std::thread::spawn(move || daemon_service.run_daemon(&daemon_context));
        let mount = mount_root.join("repo");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let status = service.status(&OpContext::background(), "repo").unwrap();
            if status.state == STATE_MOUNTED && super::is_mounted(&mount) {
                assert_eq!(
                    std::fs::read(mount.join("tracked.txt")).unwrap(),
                    b"remote version\n"
                );
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "daemon did not reach mounted state: {status:?}"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        run_context.cancel();
        daemon.join().unwrap().unwrap();
        assert!(!super::is_mounted(&mount));
        service.close().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn run_daemon_restores_ready_repo_and_unmounts_it_on_cancellation() {
        let (temp, remote) = local_bare_remote();
        let service = Arc::new(service(&temp.path().join("state")));
        let mount_root = temp.path().join("mounts");
        service.set_mount_root(mount_root.clone());
        let mut cfg = config();
        cfg.remote_url = remote.to_string_lossy().into_owned();
        cfg.remote_refresh_disabled = true;
        service.add_repo(&OpContext::background(), cfg).unwrap();

        let run_context = OpContext::background();
        let daemon_context = run_context.clone();
        let daemon_service = service.clone();
        let daemon = std::thread::spawn(move || daemon_service.run_daemon(&daemon_context));
        let mount = mount_root.join("repo");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !super::is_mounted(&mount) {
            assert!(
                std::time::Instant::now() < deadline,
                "daemon did not mount a ready repository"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            std::fs::read(mount.join("tracked.txt")).unwrap(),
            b"remote version\n"
        );
        run_context.cancel();
        daemon.join().unwrap().unwrap();
        assert!(!super::is_mounted(&mount));
        service.close().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn run_daemon_refreshes_snapshot_to_current_local_head_before_mount() {
        let (temp, remote) = local_bare_remote();
        let service = Arc::new(service(&temp.path().join("state")));
        let mount_root = temp.path().join("mounts");
        service.set_mount_root(mount_root.clone());
        let mut cfg = config();
        cfg.remote_url = remote.to_string_lossy().into_owned();
        cfg.remote_refresh_disabled = true;
        service.add_repo(&OpContext::background(), cfg).unwrap();
        let repo = service
            .list_repos(&OpContext::background())
            .unwrap()
            .remove(0);

        let work = temp.path().join("work");
        std::fs::write(work.join("tracked.txt"), "updated before daemon start\n").unwrap();
        run_git(&work, &["add", "tracked.txt"]);
        run_git(&work, &["commit", "-m", "advance before daemon start"]);
        run_git(&work, &["push", "origin", "main"]);
        let new_head = git_output(&work, &["rev-parse", "HEAD"]).trim().to_owned();
        run_git(&repo.git_dir, &["fetch", "origin"]);
        run_git(&repo.git_dir, &["update-ref", "refs/heads/main", &new_head]);

        let run_context = OpContext::background();
        let daemon_context = run_context.clone();
        let daemon_service = service.clone();
        let daemon = std::thread::spawn(move || daemon_service.run_daemon(&daemon_context));
        let mount = mount_root.join("repo");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !super::is_mounted(&mount) {
            assert!(
                std::time::Instant::now() < deadline,
                "daemon did not mount the updated repository"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            std::fs::read(mount.join("tracked.txt")).unwrap(),
            b"updated before daemon start\n"
        );
        let status = service.status(&OpContext::background(), "repo").unwrap();
        assert_eq!(status.current_head_oid, new_head);

        run_context.cancel();
        daemon.join().unwrap().unwrap();
        service.close().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn remove_repo_unmounts_managed_runtime_before_registry_delete() {
        let (temp, remote) = local_bare_remote();
        let service = service(&temp.path().join("state"));
        let mount_root = temp.path().join("mounts");
        service.set_mount_root(mount_root.clone());
        let mut cfg = config();
        cfg.remote_url = remote.to_string_lossy().into_owned();
        service
            .add_repo_with_options(
                &OpContext::background(),
                cfg,
                AddRepoOptions { asynchronous: true },
            )
            .unwrap();
        service.prepare(&OpContext::background(), "repo").unwrap();
        service
            .wait_prepare(&OpContext::background(), "repo")
            .unwrap();
        let mount = mount_root.join("repo");
        assert!(super::is_mounted(&mount));

        service
            .remove_repo(&OpContext::background(), "repo")
            .unwrap();

        assert!(!super::is_mounted(&mount));
        assert!(
            service
                .list_repos(&OpContext::background())
                .unwrap()
                .is_empty()
        );
        service.close().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stale_async_prepare_attempt_cannot_publish_snapshot_or_mark_ready() {
        let (_temp, remote) = local_bare_remote();
        let root = _temp.path().join("state");
        let service = service(&root);
        let mut cfg = config();
        cfg.remote_url = remote.to_string_lossy().into_owned();
        service
            .add_repo_with_options(
                &OpContext::background(),
                cfg.clone(),
                AddRepoOptions { asynchronous: true },
            )
            .unwrap();
        let stale = service.list_repos(&OpContext::background()).unwrap()[0].clone();
        let mut replacement = stale.clone();
        replacement.branch = "refs/heads/other".into();
        service
            .add_repo_with_options(
                &OpContext::background(),
                replacement,
                AddRepoOptions { asynchronous: true },
            )
            .unwrap();

        let error = service
            .run_prepare_attempt(&OpContext::background(), &stale)
            .unwrap_err();
        assert!(matches!(error.kind(), model::ErrorKind::RepoChanged));
        assert!(!stale.git_dir.exists());
        let current = service
            .list_repos(&OpContext::background())
            .unwrap()
            .remove(0);
        assert_eq!(current.branch, "refs/heads/other");
        assert_eq!(
            service
                .status(&OpContext::background(), "repo")
                .unwrap()
                .state,
            model::PREPARE_STATE_PREPARING
        );
        assert!(!super::is_mounted(&current.mount_path));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn failed_async_prepare_persists_redacted_state_and_keeps_closed_placeholder() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("state");
        let service = service(&root);
        let mount_root = temp.path().join("mounts");
        service.set_mount_root(mount_root.clone());
        let secret_remote = temp.path().join("super-secret-remote.git");
        let mut cfg = config();
        cfg.remote_url = secret_remote.to_string_lossy().into_owned();
        service
            .add_repo_with_options(
                &OpContext::background(),
                cfg,
                AddRepoOptions { asynchronous: true },
            )
            .unwrap();

        service.prepare(&OpContext::background(), "repo").unwrap();
        assert!(
            service
                .wait_prepare(&OpContext::background(), "repo")
                .is_err()
        );
        let status = service.status(&OpContext::background(), "repo").unwrap();
        assert_eq!(status.state, model::PREPARE_STATE_FAILED);
        assert!(!status.prepare_error.contains("super-secret-remote"));
        assert!(super::is_mounted(&mount_root.join("repo")));
        assert!(
            std::fs::read_dir(mount_root.join("repo"))
                .unwrap()
                .next()
                .unwrap()
                .is_err()
        );
        service
            .unmount_repo(&OpContext::background(), "repo")
            .unwrap();
        assert!(!super::is_mounted(&mount_root.join("repo")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn gated_mount_blocks_access_until_ready_then_exposes_snapshot() {
        use crate::{
            daemon::service::is_mounted,
            fusefs::{Engine, ReadyGate, Resolver, mount_repo_with_gate},
            hydrator::Service as HydratorService,
            model::{Hydrator, OverlayStore, SnapshotStore},
            overlay, snapshot,
        };
        use std::sync::mpsc;

        let (temp, remote) = local_bare_remote();
        let service = service(&temp.path().join("state"));
        let mut cfg = config();
        cfg.remote_url = remote.to_string_lossy().into_owned();
        service.add_repo(&OpContext::background(), cfg).unwrap();
        let cfg = service
            .list_repos(&OpContext::background())
            .unwrap()
            .remove(0);
        let ctx = OpContext::background();
        let snapshot = Arc::new(snapshot::Store::open(&ctx, &cfg.meta_db_path).unwrap());
        let overlay = Arc::new(overlay::Store::open(&ctx, &cfg).unwrap());
        let hydrator = Arc::new(HydratorService::new(
            service.git.clone(),
            Logger::new(Box::new(io::sink())),
        ));
        hydrator.register_repo(cfg.clone());
        hydrator.start(1);
        let generation = snapshot.read_state(&ctx).unwrap().2;
        let resolver = Arc::new(Resolver::new(
            snapshot.clone() as Arc<dyn SnapshotStore>,
            overlay.clone() as Arc<dyn OverlayStore>,
            generation,
            0,
        ));
        let hydrator_view: Arc<dyn Hydrator> = hydrator.clone();
        let engine = Arc::new(Engine::new(
            resolver.clone(),
            cfg.clone(),
            overlay,
            hydrator_view,
        ));
        let gate = Arc::new(ReadyGate::new(false));
        std::fs::create_dir_all(&cfg.mount_path).unwrap();
        let session =
            Arc::new(mount_repo_with_gate(cfg.clone(), resolver, engine, gate.clone()).unwrap());
        let waiting_gate = gate.clone();
        let (gate_tx, gate_rx) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            gate_tx
                .send(waiting_gate.wait(&OpContext::background()))
                .unwrap();
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !is_mounted(&cfg.mount_path) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(is_mounted(&cfg.mount_path));
        let blocked = gate_rx.recv_timeout(Duration::from_millis(75));
        assert!(matches!(blocked, Err(mpsc::RecvTimeoutError::Timeout)));
        gate.mark_ready();
        gate_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        waiter.join().unwrap();
        assert_eq!(
            std::fs::read(cfg.mount_path.join("tracked.txt")).unwrap(),
            b"remote version\n"
        );
        session.unmount().unwrap();
        hydrator.stop();
        assert!(!is_mounted(&cfg.mount_path));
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
