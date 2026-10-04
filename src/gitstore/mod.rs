//! Git executable boundary. Git owns object storage; this module owns command
//! lifetime, byte-safe tree parsing, and atomic publication of cached objects.

use crate::{
    auth,
    logging::Logger,
    model::{
        self, BaseNode, Error, ErrorKind, NodeType, OpContext, PreparedSource, RepoConfig,
        SizeState, SourceRequirement,
    },
};
use std::{
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    sync::mpsc,
    thread,
    time::Duration,
};

mod batch;
#[cfg(unix)]
#[path = "process_unix.rs"]
mod process;
#[cfg(windows)]
#[path = "process_windows.rs"]
mod process;
#[cfg(all(test, unix))]
mod recovery_tests;

const STDERR_LIMIT: usize = 16 * 1024;
const MAX_READ: i64 = i64::MAX - 1;
static TEMP_ID: AtomicU64 = AtomicU64::new(0);
const VERIFIED_SOURCE_TRACKING_REF: &str = "refs/remotes/artifact-fs/source";

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstallCheckpoint {
    AfterBackupRename,
    AfterCandidateInstall,
}

#[cfg(test)]
type InstallTestCheckpoint = dyn Fn(InstallCheckpoint) + Send + Sync;

pub struct Store {
    logger: Logger,
    batch_pools: batch::PoolManager,
    #[cfg(test)]
    install_checkpoint: Option<Box<InstallTestCheckpoint>>,
}

impl Store {
    pub fn new(logger: Logger) -> Self {
        Self {
            logger,
            batch_pools: batch::PoolManager::new(),
            #[cfg(test)]
            install_checkpoint: None,
        }
    }
    pub fn close(&self) {
        self.batch_pools.close();
    }
    pub fn set_batch_pool_size(&self, n: i64) {
        self.batch_pools.set_max_size(n);
    }

    fn output<A: AsRef<OsStr>>(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        args: &[A],
        env: &[(String, OsString)],
        stdin: Option<&[u8]>,
    ) -> Result<Vec<u8>, Error> {
        let result = run(ctx, &repo.git_dir, args, env, stdin)?;
        if !result.status.success() {
            return Err(git_error(result.status.code(), &result.stderr));
        }
        Ok(result.stdout)
    }
    fn retry<T>(
        &self,
        ctx: &OpContext,
        mut operation: impl FnMut() -> Result<T, Error>,
    ) -> Result<T, Error> {
        let delays = [Duration::from_millis(250), Duration::from_secs(1)];
        let mut attempt = 0usize;
        let mut previous = None;
        loop {
            if let Err(cancelled) = ctx.check() {
                return Err(
                    previous.map_or(cancelled.clone(), |error| Error::combine(error, cancelled))
                );
            }
            match operation() {
                Ok(value) => return Ok(value),
                Err(error) if attempt < delays.len() && retryable(&error) => {
                    let delay = jitter_upper_half(delays[attempt]);
                    attempt += 1;
                    let deadline = std::time::Instant::now() + delay;
                    while std::time::Instant::now() < deadline {
                        if let Err(cancelled) = ctx.check() {
                            return Err(Error::combine(error, cancelled));
                        }
                        thread::sleep(
                            Duration::from_millis(10)
                                .min(deadline.saturating_duration_since(std::time::Instant::now())),
                        );
                    }
                    previous = Some(error);
                }
                Err(error) => {
                    return Err(
                        previous.map_or(error.clone(), |first| Error::combine(first, error))
                    );
                }
            }
        }
    }
    fn clone_inner(
        &self,
        ctx: &OpContext,
        cfg: &RepoConfig,
        noninteractive: bool,
    ) -> Result<(), Error> {
        if cfg.git_dir.exists() {
            return Ok(());
        }
        let (url, mut env) = credentials(&cfg.remote_url)?;
        if noninteractive {
            env.extend(noninteractive_env());
        }
        let parent = cfg
            .git_dir
            .parent()
            .ok_or_else(|| Error::new(ErrorKind::Other, "git directory has no parent"))?;
        fs::create_dir_all(parent)?;
        let result = self.retry(ctx, || {
            if cfg.git_dir.exists() {
                return Ok(());
            }
            let work = unique_sibling(&cfg.git_dir);
            fs::create_dir_all(&work)?;
            let attempt = (|| {
                let work_s = work
                    .to_str()
                    .ok_or_else(|| Error::new(ErrorKind::Other, "clone path is not UTF-8"))?;
                let git_stage = work.join(".git");
                let mut args = vec!["clone", "--filter=blob:none", "--no-checkout", "--no-tags"];
                let depth = cfg.history_depth.to_string();
                if cfg.history_depth > 0 {
                    args.extend(["--depth", depth.as_str()]);
                }
                let branch = cfg
                    .branch
                    .trim()
                    .strip_prefix("refs/heads/")
                    .unwrap_or(cfg.branch.trim());
                if !branch.starts_with("refs/") && !branch.is_empty() {
                    args.extend(["--single-branch", "--branch", branch]);
                }
                args.extend([url.as_str(), work_s]);
                run_checked(ctx, Path::new(""), &args, &env, None)?;
                if branch.starts_with("refs/") && !branch.starts_with("refs/heads/") {
                    let target = fetch_target(branch);
                    run_checked(
                        ctx,
                        &git_stage,
                        &[
                            "fetch",
                            "--filter=blob:none",
                            "--no-tags",
                            &url,
                            &format!("+{branch}:{target}"),
                        ],
                        &env,
                        None,
                    )?;
                    let mut staged_repo = cfg.clone();
                    staged_repo.git_dir = git_stage.clone();
                    <Self as model::GitStore>::prepare_fetched_branch(
                        self,
                        ctx,
                        &staged_repo,
                        branch,
                    )?;
                }
                for (key, value) in [
                    ("core.filemode", "true"),
                    ("core.ignorecase", "false"),
                    ("core.symlinks", "true"),
                ] {
                    run_checked(
                        ctx,
                        &git_stage,
                        &["config", "--local", key, value],
                        &[],
                        None,
                    )?;
                }
                run_checked(ctx, &git_stage, &["read-tree", "HEAD"], &[], None)?;
                fs::rename(&git_stage, &cfg.git_dir)?;
                Ok(())
            })();
            let _ = fs::remove_dir_all(&work);
            attempt
        });
        if result.is_ok() {
            self.batch_pools.invalidate(&cfg.git_dir);
        }
        result
    }
    fn batch_sizes(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        nodes: &mut [BaseNode],
    ) -> Result<(), Error> {
        self.batch_sizes_with(ctx, repo, nodes, |ctx, repo, args, env, input| {
            let result = run(ctx, &repo.git_dir, args, env, Some(input))?;
            if !result.status.success() {
                return Err(git_error(result.status.code(), &result.stderr));
            }
            Ok(result.stdout)
        })
    }
    fn batch_sizes_with(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        nodes: &mut [BaseNode],
        execute: impl FnOnce(
            &OpContext,
            &RepoConfig,
            &[&str],
            &[(String, OsString)],
            &[u8],
        ) -> Result<Vec<u8>, Error>,
    ) -> Result<(), Error> {
        let mut seen = HashSet::new();
        let mut oids = Vec::new();
        let mut indexes = HashMap::<String, Vec<usize>>::new();
        for (i, n) in nodes.iter().enumerate() {
            if n.node_type == NodeType::File && !n.object_oid.is_empty() {
                indexes.entry(n.object_oid.clone()).or_default().push(i);
                if seen.insert(n.object_oid.clone()) {
                    oids.push(n.object_oid.clone());
                }
            }
        }
        if oids.is_empty() {
            return Ok(());
        }
        let input = format!("{}\n", oids.join("\n"));
        let stdout = execute(
            ctx,
            repo,
            &["cat-file", "--batch-check", "--buffer"],
            &[("GIT_NO_LAZY_FETCH".into(), "1".into())],
            input.as_bytes(),
        )?;
        for (oid, line) in oids.iter().zip(stdout.split(|b| *b == b'\n')) {
            let mut f = line.split(|b| *b == b' ');
            if f.next() != Some(oid.as_bytes()) {
                continue;
            }
            let typ = f.next().unwrap_or_default();
            let size = std::str::from_utf8(f.next().unwrap_or_default())
                .ok()
                .and_then(|s| s.parse::<i64>().ok());
            if typ == b"blob" {
                if let Some(size) = size {
                    for i in &indexes[oid] {
                        nodes[*i].size_state = SizeState::Known;
                        nodes[*i].size_bytes = size;
                    }
                }
            }
        }
        Ok(())
    }
    pub fn validate_ambient_remote(&self, repo: &RepoConfig) -> Result<(), Error> {
        let ctx = OpContext::background();
        let bytes = self.output(
            &ctx,
            repo,
            &["config", "--get", "remote.origin.url"],
            &[],
            None,
        )?;
        let remote = String::from_utf8_lossy(&bytes).trim().to_owned();
        if auth::has_inline_credentials(&remote) {
            return Err(Error::new(
                ErrorKind::Other,
                "prepared git dir origin must use ambient credentials",
            ));
        }
        Ok(())
    }
    pub fn configure_remote_noninteractive(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
    ) -> Result<(), Error> {
        self.configure_remote(ctx, repo, true)
    }
    pub fn configure_remote_with_credentials(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
    ) -> Result<(), Error> {
        self.configure_remote(ctx, repo, false)
    }
    fn configure_remote(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        noninteractive: bool,
    ) -> Result<(), Error> {
        let (url, mut env) = credentials(&repo.remote_url)?;
        if noninteractive {
            env.extend(noninteractive_env());
        }
        self.output(
            ctx,
            repo,
            &["remote", "set-url", "origin", &url],
            &env,
            None,
        )?;
        Ok(())
    }
    pub fn fetch_ref_with_credentials(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        reference: &str,
    ) -> Result<(), Error> {
        let (url, env) = credentials(&repo.remote_url)?;
        let target = fetch_target(reference);
        self.retry(ctx, || {
            self.output(
                ctx,
                repo,
                &[
                    "fetch",
                    "--no-tags",
                    &url,
                    &format!("+{reference}:{target}"),
                ],
                &env,
                None,
            )
        })?;
        Ok(())
    }
    pub fn prepare_existing_clone_noninteractive(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
    ) -> Result<(), Error> {
        self.validate_ambient_remote(repo)?;
        self.configure_remote(ctx, repo, true)?;
        <Self as model::GitStore>::fetch_ref_noninteractive(self, ctx, repo, &repo.fetch_ref)?;
        <Self as model::GitStore>::prepare_fetched_branch(self, ctx, repo, &repo.fetch_ref)
    }
    pub fn ensure_index_initialized(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
    ) -> Result<(), Error> {
        ctx.check()?;
        let index = std::env::var_os("GIT_INDEX_FILE").map(PathBuf::from);
        if index.as_ref().is_some_and(|p| p.as_os_str().is_empty()) {
            return Err(Error::new(
                ErrorKind::Other,
                "GIT_INDEX_FILE must not be empty",
            ));
        }
        let path = index.unwrap_or_else(|| repo.git_dir.join("index"));
        let env = vec![("GIT_INDEX_FILE".into(), path.as_os_str().to_owned())];
        if path.exists() {
            run_checked(
                ctx,
                &repo.git_dir,
                &["-c", "core.fsmonitor=false", "ls-files", "--stage", "--"],
                &env,
                None,
            )?;
        } else {
            if let Some(p) = path.parent() {
                fs::create_dir_all(p)?;
            }
            run_checked(ctx, &repo.git_dir, &["read-tree", "HEAD"], &env, None)?;
        }
        Ok(())
    }
    pub fn configure_status_optimization(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        state_root: &Path,
    ) -> Result<(), Error> {
        ctx.check()?;
        if !repo.required_commit.is_empty() && !repo.mount_path.as_os_str().is_empty() {
            if !repo.mount_path.exists() {
                return Ok(());
            }
            let worktree = repo
                .mount_path
                .to_str()
                .ok_or_else(|| Error::new(ErrorKind::Other, "worktree path is not UTF-8"))?;
            self.output(ctx, repo, &["config", "core.worktree", worktree], &[], None)?;
        }
        let executable = std::env::current_exe()?;
        let hook_dir = repo.git_dir.join("hooks");
        fs::create_dir_all(&hook_dir)?;
        let hook = hook_dir.join("artifact-fs-fsmonitor");
        let temp = unique_sibling(&hook);
        let script = format!(
            "#!/bin/sh\nARTIFACT_FS_ROOT={} exec {} fsmonitor-hook --name {} \"$@\"\n",
            shell_script_quote(&state_root.to_string_lossy()),
            shell_script_quote(&executable.to_string_lossy()),
            shell_script_quote(&repo.name),
        );
        write_atomic_source(&temp, script.as_bytes())?;
        fs::rename(&temp, &hook)?;
        let h = hook
            .to_str()
            .ok_or_else(|| Error::new(ErrorKind::Other, "hook path is not UTF-8"))?;
        self.output(ctx, repo, &["config", "core.fsmonitor", h], &[], None)?;
        self.output(
            ctx,
            repo,
            &["config", "fsmonitor.allowRemote", "true"],
            &[],
            None,
        )?;
        Ok(())
    }
}

#[derive(Debug)]
struct Output {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}
fn kill_and_reap(child: &mut std::process::Child) -> Result<(), Error> {
    let kill_error = process::kill_group(child).err().map(Error::filesystem);
    let wait_error = child.wait().err().map(Error::filesystem);
    match (kill_error, wait_error) {
        (None, None) => Ok(()),
        (Some(error), None) | (None, Some(error)) => Err(error),
        (Some(primary), Some(secondary)) => Err(Error::combine(primary, secondary)),
    }
}
fn include_cleanup_error(primary: Error, cleanup: Result<(), Error>) -> Error {
    match cleanup {
        Ok(()) => primary,
        Err(cleanup_error) => Error::combine(primary, cleanup_error),
    }
}
fn run<A: AsRef<OsStr>>(
    ctx: &OpContext,
    git_dir: &Path,
    args: &[A],
    env: &[(String, OsString)],
    stdin: Option<&[u8]>,
) -> Result<Output, Error> {
    ctx.check()?;
    let mut cmd = Command::new("git");
    cmd.args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !git_dir.as_os_str().is_empty() {
        cmd.env("GIT_DIR", git_dir);
    }
    for (k, v) in env {
        cmd.env(k.as_str(), v.as_os_str());
    }
    if stdin.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    process::configure(&mut cmd);
    let mut child = cmd.spawn()?;
    let mut out = child.stdout.take().unwrap();
    let out_thread = thread::spawn(move || {
        let mut v = Vec::new();
        let _ = out.read_to_end(&mut v);
        v
    });
    let mut err = child.stderr.take().unwrap();
    let err_thread = thread::spawn(move || read_bounded(&mut err));
    // Drain both output pipes before feeding stdin. Git can produce enough
    // output to fill stdout while still waiting for more input; writing all
    // input synchronously first deadlocks once both pipes fill.
    let mut writer_thread = stdin.map(|bytes| {
        let mut pipe = child.stdin.take().expect("piped stdin");
        let bytes = bytes.to_vec();
        thread::spawn(move || -> io::Result<()> { pipe.write_all(&bytes) })
    });
    let status = loop {
        if writer_thread
            .as_ref()
            .is_some_and(|writer| writer.is_finished())
        {
            let result = writer_thread
                .take()
                .unwrap()
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("Git stdin writer thread panicked")));
            if let Err(write_error) = result {
                let cleanup = kill_and_reap(&mut child);
                let _ = out_thread.join();
                let _ = err_thread.join();
                let write_error = Error::filesystem(write_error);
                let primary = ctx.check().err().map_or(write_error.clone(), |cancelled| {
                    Error::combine(cancelled, write_error)
                });
                return Err(include_cleanup_error(primary, cleanup));
            }
        }
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {}
            Err(error) => {
                let cleanup = kill_and_reap(&mut child);
                if let Some(writer) = writer_thread.take() {
                    let _ = writer.join();
                }
                let _ = out_thread.join();
                let _ = err_thread.join();
                let wait_error = Error::filesystem(error);
                let primary = ctx.check().err().map_or(wait_error.clone(), |cancelled| {
                    Error::combine(cancelled, wait_error)
                });
                return Err(include_cleanup_error(primary, cleanup));
            }
        }
        if let Err(e) = ctx.check() {
            let cleanup = kill_and_reap(&mut child);
            if let Some(writer) = writer_thread.take() {
                let _ = writer.join();
            }
            let _ = out_thread.join();
            let _ = err_thread.join();
            return Err(include_cleanup_error(e, cleanup));
        }
        thread::sleep(Duration::from_millis(10));
    };
    if let Some(writer) = writer_thread {
        if let Err(write_error) = writer
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("Git stdin writer thread panicked")))
        {
            ctx.check()?;
            return Err(write_error.into());
        }
    }
    while !out_thread.is_finished() || !err_thread.is_finished() {
        if let Err(cancelled) = ctx.check() {
            let cleanup = kill_and_reap(&mut child);
            let _ = out_thread.join();
            let _ = err_thread.join();
            return Err(include_cleanup_error(cancelled, cleanup));
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(Output {
        status,
        stdout: out_thread.join().unwrap_or_default(),
        stderr: err_thread.join().unwrap_or_default(),
    })
}
fn run_checked(
    ctx: &OpContext,
    dir: &Path,
    args: &[&str],
    env: &[(String, OsString)],
    stdin: Option<&[u8]>,
) -> Result<Vec<u8>, Error> {
    let o = run(ctx, dir, args, env, stdin)?;
    if !o.status.success() {
        return Err(git_error(o.status.code(), &o.stderr));
    }
    Ok(o.stdout)
}
fn read_bounded(r: &mut impl Read) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0; 4096];
    while let Ok(n) = r.read(&mut buf) {
        if n == 0 {
            break;
        }
        let keep = (STDERR_LIMIT - out.len()).min(n);
        out.extend_from_slice(&buf[..keep]);
    }
    out
}
fn git_error(code: Option<i32>, stderr: &[u8]) -> Error {
    let s = String::from_utf8_lossy(stderr);
    Error::new(
        ErrorKind::Git {
            exit_code: code,
            signal: None,
        },
        auth::redact_string(s.trim()),
    )
}
fn retryable(error: &Error) -> bool {
    if !matches!(error.kind(), ErrorKind::Git { .. }) {
        return false;
    }
    let text = error.message().to_ascii_lowercase();
    if [
        "permission denied",
        "no space left",
        "index-pack failed",
        "unable to create",
        "read-only file system",
    ]
    .iter()
    .any(|needle| text.contains(needle))
    {
        return false;
    }
    [
        "early eof",
        "connection reset",
        "connection refused",
        "connection timed out",
        "network is unreachable",
        "could not resolve host",
        "remote end hung up",
        "tls connection was non-properly terminated",
        "the remote end hung up unexpectedly",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}
fn jitter_upper_half(delay: Duration) -> Duration {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos() as u64;
    delay / 2 + Duration::from_nanos(nanos % (delay.as_nanos() as u64 / 2).max(1))
}
fn noninteractive_env() -> Vec<(String, OsString)> {
    let existing = std::env::var("GIT_SSH_COMMAND").unwrap_or_default();
    vec![
        ("GIT_TERMINAL_PROMPT".into(), "0".into()),
        (
            "GIT_SSH_COMMAND".into(),
            ssh_batch_mode_command(&existing).into(),
        ),
    ]
}
fn ssh_batch_mode_command(existing: &str) -> String {
    if existing.trim().is_empty() {
        return "ssh -o BatchMode=yes".into();
    }
    let tokens = split_shell_fields(existing);
    let mut filtered = Vec::with_capacity(tokens.len() + 2);
    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        let lower = token.to_ascii_lowercase();
        if lower == "-o"
            && tokens
                .get(index + 1)
                .is_some_and(|next| is_batch_mode_option(next))
        {
            index += 2;
            continue;
        }
        if lower.starts_with("-obatchmode=") {
            index += 1;
            continue;
        }
        filtered.push(token.as_str());
        index += 1;
    }
    if filtered.is_empty() {
        filtered.push("ssh");
    }
    filtered.extend(["-o", "BatchMode=yes"]);
    filtered
        .into_iter()
        .map(shell_quote)
        .collect::<Vec<_>>()
        .join(" ")
}
fn split_shell_fields(input: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut started = false;
    for ch in input.chars() {
        if escaped {
            if ch == '$' {
                current.push('\\');
            }
            current.push(ch);
            escaped = false;
            started = true;
            continue;
        }
        if let Some(active_quote) = quote {
            if ch == active_quote {
                quote = None;
            } else if ch == '$' && active_quote == '\'' {
                current.push('\\');
                current.push(ch);
            } else if ch == '\\' && active_quote == '"' {
                escaped = true;
            } else {
                current.push(ch);
            }
            started = true;
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                started = true;
            }
            '\\' => {
                escaped = true;
                started = true;
            }
            ' ' | '\t' | '\n' => {
                if started {
                    fields.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            _ => {
                current.push(ch);
                started = true;
            }
        }
    }
    if escaped {
        current.push('\\');
    }
    if started {
        fields.push(current);
    }
    fields
}
fn is_batch_mode_option(option: &str) -> bool {
    let lower = option.trim().to_ascii_lowercase();
    let first = lower.split_ascii_whitespace().next().unwrap_or_default();
    first == "batchmode" || first.starts_with("batchmode=")
}
fn shell_quote(token: &str) -> String {
    if token.is_empty() {
        return "''".into();
    }
    if token.contains('$') {
        let mut quoted = String::from("\"");
        let mut chars = token.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\\' && chars.peek() == Some(&'$') {
                quoted.push_str("\\$");
                chars.next();
                continue;
            }
            if matches!(ch, '\\' | '"' | '`') {
                quoted.push('\\');
            }
            quoted.push(ch);
        }
        quoted.push('"');
        return quoted;
    }
    if token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"@%_+=:,./-~".contains(&b))
    {
        return token.to_owned();
    }
    format!("'{}'", token.replace('\'', "'\\''"))
}
fn credentials(raw: &str) -> Result<(String, Vec<(String, OsString)>), Error> {
    if raw.is_empty() {
        return Ok((String::new(), vec![]));
    }
    if raw.contains(['?', '#']) {
        return Err(Error::new(
            ErrorKind::Other,
            "remote URL query or fragment is not supported",
        ));
    }
    if let Ok(mut url) = url::Url::parse(raw) {
        if !matches!(url.scheme(), "http" | "https") {
            if auth::has_inline_credentials(raw) {
                return Err(Error::new(
                    ErrorKind::Other,
                    "credentials are unsupported for this remote protocol",
                ));
            }
            return Ok((raw.into(), vec![]));
        }
        let user = url.username().to_owned();
        let pass = url.password().unwrap_or("").to_owned();
        if user.is_empty() && pass.is_empty() {
            return Ok((raw.into(), vec![]));
        }
        let authority = url
            .host_str()
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::Other,
                    "credentialed HTTP remote requires authority",
                )
            })?
            .to_owned();
        url.set_username("")
            .map_err(|_| Error::new(ErrorKind::Other, "invalid remote username"))?;
        url.set_password(None)
            .map_err(|_| Error::new(ErrorKind::Other, "invalid remote password"))?;
        let credential_password = if pass.is_empty() { user.clone() } else { pass };
        let scope = format!(
            "{}://{}",
            url.scheme().to_ascii_lowercase(),
            authority.to_ascii_lowercase()
        );
        let helper="!f() { printf '%s\\n' \"username=$AFS_GIT_USERNAME\" \"password=$AFS_GIT_PASSWORD\"; }; f".to_string();
        return Ok((
            url.to_string(),
            vec![
                ("GIT_CONFIG_COUNT".into(), "2".into()),
                ("GIT_CONFIG_KEY_0".into(), "credential.helper".into()),
                ("GIT_CONFIG_VALUE_0".into(), OsString::new()),
                (
                    "GIT_CONFIG_KEY_1".into(),
                    format!("credential.{scope}.helper").into(),
                ),
                ("GIT_CONFIG_VALUE_1".into(), helper.into()),
                ("AFS_GIT_USERNAME".into(), user.into()),
                ("AFS_GIT_PASSWORD".into(), credential_password.into()),
            ],
        ));
    }
    if auth::has_inline_credentials(raw) {
        return Err(Error::new(
            ErrorKind::Other,
            "credentialed remote URL is malformed or unsupported",
        ));
    }
    Ok((raw.into(), vec![]))
}
fn fetch_target(r: &str) -> String {
    r.strip_prefix("refs/heads/")
        .map(|b| format!("refs/remotes/origin/{b}"))
        .unwrap_or_else(|| format!("refs/artifact-fs/fetch/{}", r.replace('/', "_")))
}
fn branch_name(reference: &str) -> String {
    let value = reference.trim();
    value
        .strip_prefix("refs/heads/")
        .or_else(|| value.strip_prefix("refs/remotes/origin/"))
        .or_else(|| value.strip_prefix("origin/"))
        .unwrap_or_else(|| {
            if value.starts_with("refs/") {
                ""
            } else {
                value
            }
        })
        .to_owned()
}
fn zero_oid(ctx: &OpContext, repo: &RepoConfig, store: &Store) -> Result<String, Error> {
    let format = store.output(ctx, repo, &["rev-parse", "--show-object-format"], &[], None)?;
    match String::from_utf8_lossy(&format).trim() {
        "sha1" => Ok("0".repeat(40)),
        "sha256" => Ok("0".repeat(64)),
        _ => Err(Error::new(
            ErrorKind::Other,
            "unsupported Git object format",
        )),
    }
}
fn unique_sibling(path: &Path) -> PathBuf {
    let n = TEMP_ID.fetch_add(1, Ordering::Relaxed);
    path.with_file_name(format!(".artifact-fs-tmp-{}-{n}", std::process::id()))
}
fn index_is_initialized(git_dir: &Path) -> bool {
    let mut file = match fs::File::open(git_dir.join("index")) {
        Ok(file) => file,
        Err(_) => return false,
    };
    let mut signature = [0; 4];
    file.read_exact(&mut signature).is_ok() && &signature == b"DIRC"
}
fn shell_script_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@%_+=:,./-~".contains(&b))
    {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}
fn write_atomic_source(path: &Path, data: &[u8]) -> Result<(), Error> {
    let mut f = OpenOptions::new().write(true).create_new(true).open(path)?;
    f.write_all(data)?;
    f.sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

impl model::GitStore for Store {
    fn clone_blobless(&self, c: &OpContext, r: &RepoConfig) -> Result<(), Error> {
        self.clone_inner(c, r, false)
    }
    fn clone_blobless_noninteractive(&self, c: &OpContext, r: &RepoConfig) -> Result<(), Error> {
        self.clone_inner(c, r, true)
    }
    fn prepare_source(
        &self,
        c: &OpContext,
        r: &RepoConfig,
        q: &SourceRequirement,
    ) -> Result<PreparedSource, Error> {
        let ref_name = q.ref_name.trim();
        let commit = q.required_commit.trim().to_ascii_lowercase();
        if !ref_name.starts_with("refs/") || q.depth < 0 || !valid_oid(&commit) {
            return Err(Error::new(ErrorKind::Other, "invalid source requirement"));
        }
        self.output(c, r, &["check-ref-format", ref_name], &[], None)?;
        if r.acquired_ref == ref_name && r.acquired_commit.eq_ignore_ascii_case(&commit) {
            let revision = format!("{commit}^{{commit}}");
            if let Ok(resolved) =
                self.output(c, r, &["rev-parse", "--verify", &revision], &[], None)
                && String::from_utf8_lossy(&resolved)
                    .trim()
                    .eq_ignore_ascii_case(&commit)
                && index_is_initialized(&r.git_dir)
            {
                self.output(
                    c,
                    r,
                    &["update-ref", "--no-deref", "HEAD", &commit],
                    &[],
                    None,
                )?;
                return Ok(PreparedSource {
                    ref_name: ref_name.to_owned(),
                    commit,
                    verified: true,
                    acquired: false,
                });
            }
        }
        let parent = r
            .git_dir
            .parent()
            .ok_or_else(|| Error::new(ErrorKind::Other, "git directory has no parent"))?;
        fs::create_dir_all(parent)?;
        let (url, mut env) = credentials(&r.remote_url)?;
        env.extend(noninteractive_env());
        let candidate = unique_sibling(&r.git_dir);
        let attempt = || -> Result<(), Error> {
            if candidate.exists() {
                fs::remove_dir_all(&candidate)?;
            }
            let candidate_s = candidate
                .to_str()
                .ok_or_else(|| Error::new(ErrorKind::Other, "candidate path is not UTF-8"))?;
            let mut init_args = vec!["init", "--bare"];
            if commit.len() == 64 {
                init_args.push("--object-format=sha256");
            }
            init_args.push(candidate_s);
            run_checked(c, Path::new(""), &init_args, &env, None)?;
            for (key, value) in [
                ("core.bare", "false"),
                ("core.filemode", "true"),
                ("core.ignorecase", "false"),
                ("core.symlinks", "true"),
            ] {
                run_checked(
                    c,
                    &candidate,
                    &["config", "--local", key, value],
                    &env,
                    None,
                )?;
            }
            run_checked(
                c,
                &candidate,
                &["remote", "add", "origin", &url],
                &env,
                None,
            )?;
            let refspec = format!("+{ref_name}:{VERIFIED_SOURCE_TRACKING_REF}");
            run_checked(
                c,
                &candidate,
                &["config", "--replace-all", "remote.origin.fetch", &refspec],
                &env,
                None,
            )?;
            let mut fetch_args = vec!["fetch", "--filter=blob:none", "--no-tags"];
            let depth = q.depth.to_string();
            if q.depth > 0 {
                fetch_args.extend(["--depth", depth.as_str()]);
            }
            fetch_args.extend(["origin", &refspec]);
            run_checked(c, &candidate, &fetch_args, &env, None)?;
            let revision = format!("{VERIFIED_SOURCE_TRACKING_REF}^{{commit}}");
            let observed = run_checked(
                c,
                &candidate,
                &["rev-parse", "--verify", &revision],
                &env,
                None,
            )?;
            if !String::from_utf8_lossy(&observed)
                .trim()
                .eq_ignore_ascii_case(&commit)
            {
                return Err(Error::repo_changed(format!(
                    "source ref {ref_name} does not resolve to required commit {commit}"
                )));
            }
            run_checked(
                c,
                &candidate,
                &["update-ref", "--no-deref", "HEAD", &commit],
                &env,
                None,
            )?;
            run_checked(c, &candidate, &["read-tree", &commit], &env, None)?;
            Ok(())
        };
        let result = self.retry(c, attempt);
        if let Err(error) = result {
            let _ = fs::remove_dir_all(&candidate);
            return Err(error);
        }
        if let Err(error) = install_git_dir(
            &candidate,
            &r.git_dir,
            #[cfg(test)]
            self.install_checkpoint.as_deref(),
        ) {
            let _ = fs::remove_dir_all(&candidate);
            return Err(error);
        }
        self.batch_pools.invalidate(&r.git_dir);
        Ok(PreparedSource {
            ref_name: ref_name.to_owned(),
            commit,
            verified: true,
            acquired: true,
        })
    }
    fn fetch(&self, c: &OpContext, r: &RepoConfig) -> Result<(), Error> {
        self.retry(c, || {
            self.output(c, r, &["fetch", "--no-tags", "origin"], &[], None)
        })
        .map(|_| ())
    }
    fn fetch_ref_noninteractive(
        &self,
        c: &OpContext,
        r: &RepoConfig,
        rf: &str,
    ) -> Result<(), Error> {
        let target = fetch_target(rf);
        self.retry(c, || {
            self.output(
                c,
                r,
                &["fetch", "--no-tags", "origin", &format!("+{rf}:{target}")],
                &noninteractive_env(),
                None,
            )
        })
        .map(|_| ())
    }
    fn resolve_head(&self, c: &OpContext, r: &RepoConfig) -> Result<(String, String), Error> {
        let oid = self.output(c, r, &["rev-parse", "HEAD"], &[], None)?;
        let branch = self
            .output(c, r, &["symbolic-ref", "-q", "HEAD"], &[], None)
            .ok();
        Ok((
            String::from_utf8_lossy(&oid).trim().into(),
            branch
                .map(|v| String::from_utf8_lossy(&v).trim().into())
                .unwrap_or_else(|| {
                    if r.required_commit.is_empty() {
                        "DETACHED".into()
                    } else {
                        r.branch.clone()
                    }
                }),
        ))
    }
    fn build_tree_index(
        &self,
        c: &OpContext,
        r: &RepoConfig,
        oid: &str,
    ) -> Result<Vec<BaseNode>, Error> {
        let records = stream_nul_records(c, &r.git_dir, &["ls-tree", "-r", "-t", "-z", oid])?;
        let mut nodes = vec![root(r)];
        for record in records {
            let (tab, path) = record
                .iter()
                .position(|b| *b == b'\t')
                .map(|i| (&record[..i], &record[i + 1..]))
                .ok_or_else(|| Error::new(ErrorKind::Other, "malformed ls-tree record"))?;
            let mut fields = tab.split(|b| *b == b' ');
            let mode = u32::from_str_radix(
                std::str::from_utf8(fields.next().unwrap_or_default()).unwrap_or(""),
                8,
            )
            .map_err(|_| Error::new(ErrorKind::Other, "invalid tree mode"))?;
            let ty = fields.next().unwrap_or_default();
            let object = std::str::from_utf8(fields.next().unwrap_or_default())
                .map_err(|_| Error::new(ErrorKind::Other, "invalid object id"))?
                .to_owned();
            let nt = if mode == 0o160000 || ty == b"tree" {
                NodeType::Dir
            } else if mode == 0o120000 {
                NodeType::Symlink
            } else {
                NodeType::File
            };
            let known = mode == 0o160000;
            nodes.push(BaseNode {
                repo_id: r.id.clone(),
                path: model::clean_path(path),
                node_type: nt,
                mode,
                object_oid: object,
                size_state: if known {
                    SizeState::Known
                } else {
                    SizeState::Unknown
                },
                size_bytes: 0,
            });
        }
        if let Err(e) = self.batch_sizes(c, r, &mut nodes) {
            if c.check().is_err() {
                return Err(e);
            }
            let _ = self.logger.warn(
                "Git batch size resolution failed",
                &[crate::logging::Field::string("error", e.to_string())],
            );
        }
        add_dirs(r, &mut nodes);
        Ok(nodes)
    }
    fn blob_to_cache(
        &self,
        c: &OpContext,
        r: &RepoConfig,
        oid: &str,
        dst: &Path,
    ) -> Result<i64, Error> {
        c.check()?;
        if let Some(p) = dst.parent() {
            fs::create_dir_all(p)?;
        }
        let pool = self.batch_pools.get(&r.git_dir)?;
        batch::blob_to_cache(c, pool, oid, dst)
    }
    fn read_blob(
        &self,
        c: &OpContext,
        r: &RepoConfig,
        oid: &str,
        max: i64,
    ) -> Result<Vec<u8>, Error> {
        let pool = self.batch_pools.get(&r.git_dir)?;
        batch::read_blob(c, pool, oid, max.clamp(0, MAX_READ))
    }
    fn compute_ahead_behind(
        &self,
        c: &OpContext,
        r: &RepoConfig,
    ) -> Result<(isize, isize, bool), Error> {
        let branch = branch_name(&r.branch);
        if branch.is_empty() {
            return Ok((0, 0, false));
        }
        let range = format!("HEAD...origin/{branch}");
        let d = self
            .output(
                c,
                r,
                &["rev-list", "--left-right", "--count", &range],
                &[],
                None,
            )
            .or_else(|error| {
                if error
                    .message()
                    .to_ascii_lowercase()
                    .contains("unknown revision")
                {
                    Ok(Vec::new())
                } else {
                    Err(error)
                }
            })?;
        if d.is_empty() {
            return Ok((0, 0, false));
        }
        let text = String::from_utf8_lossy(&d);
        let mut i = text
            .split_whitespace()
            .map(|n| n.parse::<isize>().unwrap_or(0));
        let a = i.next().unwrap_or(0);
        let b = i.next().unwrap_or(0);
        Ok((a, b, a > 0 && b > 0))
    }
    fn commit_timestamp(&self, c: &OpContext, r: &RepoConfig, oid: &str) -> Result<i64, Error> {
        let d = self.output(c, r, &["show", "-s", "--format=%ct", oid], &[], None)?;
        String::from_utf8_lossy(&d)
            .trim()
            .parse()
            .map_err(|_| Error::new(ErrorKind::Other, "invalid commit timestamp"))
    }
    fn read_tree_head(&self, c: &OpContext, r: &RepoConfig) -> Result<(), Error> {
        self.output(c, r, &["read-tree", "HEAD"], &[], None)?;
        Ok(())
    }
    fn prepare_fetched_branch(&self, c: &OpContext, r: &RepoConfig, rf: &str) -> Result<(), Error> {
        let target = fetch_target(rf);
        let oid = self.output(
            c,
            r,
            &["rev-parse", "--verify", &format!("{target}^{{commit}}")],
            &[],
            None,
        )?;
        let oid = String::from_utf8_lossy(&oid).trim().to_owned();
        let current = self
            .output(c, r, &["rev-parse", "--verify", "HEAD^{commit}"], &[], None)
            .ok()
            .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned());
        let old_tree = match current.as_ref() {
            Some(head) => head.clone(),
            None => String::from_utf8_lossy(&self.output(
                c,
                r,
                &["hash-object", "-t", "tree", "-w", "--stdin"],
                &[],
                Some(b""),
            )?)
            .trim()
            .to_owned(),
        };
        let branch = rf.trim().strip_prefix("refs/heads/");
        let zeros = zero_oid(c, r, self)?;
        let (ref_name, old_ref) = if let Some(branch) = branch {
            let name = format!("refs/heads/{branch}");
            let old = self
                .output(
                    c,
                    r,
                    &["rev-parse", "--verify", &format!("{name}^{{commit}}")],
                    &[],
                    None,
                )
                .ok()
                .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned())
                .unwrap_or_else(|| zeros.clone());
            if r.prepared_git_dir
                && old != zeros
                && self
                    .output(
                        c,
                        r,
                        &["merge-base", "--is-ancestor", &old, &oid],
                        &[],
                        None,
                    )
                    .is_err()
            {
                return Err(Error::new(
                    ErrorKind::Other,
                    format!(
                        "prepared git dir branch {branch} would be overwritten; refusing non-fast-forward update"
                    ),
                ));
            }
            (Some(name), old)
        } else {
            (None, current.unwrap_or(zeros))
        };
        self.output(c, r, &["read-tree", "-m", &old_tree, &oid], &[], None)?;
        let update = if let Some(name) = ref_name.as_ref() {
            self.output(c, r, &["update-ref", name, &oid, &old_ref], &[], None)
        } else {
            let mut args = vec!["update-ref", "--no-deref", "HEAD", oid.as_str()];
            if old_ref.chars().any(|ch| ch != '0') {
                args.push(&old_ref);
            }
            self.output(c, r, &args, &[], None)
        };
        if let Err(error) = update {
            let _ = self.output(c, r, &["read-tree", "-m", &oid, &old_tree], &[], None);
            return Err(error);
        }
        if let Some(name) = ref_name.as_ref() {
            if let Err(error) = self.output(c, r, &["symbolic-ref", "HEAD", name], &[], None) {
                let _ = self.output(c, r, &["update-ref", name, &old_ref, &oid], &[], None);
                let _ = self.output(c, r, &["read-tree", "-m", &oid, &old_tree], &[], None);
                return Err(error);
            }
            let short = branch.unwrap();
            if let Err(error) = self.output(
                c,
                r,
                &[
                    "branch",
                    "--set-upstream-to",
                    &format!("origin/{short}"),
                    short,
                ],
                &[],
                None,
            ) {
                let _ = self.logger.warn(
                    "set upstream failed",
                    &[
                        crate::logging::Field::string("repo", &r.name),
                        crate::logging::Field::string("error", error.to_string()),
                    ],
                );
            }
        }
        Ok(())
    }
    fn validate_prepared_git_dir(&self, c: &OpContext, r: &RepoConfig) -> Result<(), Error> {
        self.output(c, r, &["rev-parse", "--git-dir"], &[], None)?;
        self.validate_ambient_remote(r)?;
        c.check()
    }
    fn verify_blob(
        &self,
        c: &OpContext,
        r: &RepoConfig,
        oid: &str,
        path: &Path,
    ) -> Result<bool, Error> {
        let args = [
            OsStr::new("hash-object"),
            OsStr::new("--no-filters"),
            path.as_os_str(),
        ];
        let got = self.output(c, r, &args, &[], None)?;
        Ok(String::from_utf8_lossy(&got).trim() == oid)
    }
}

fn install_git_dir(
    candidate: &Path,
    destination: &Path,
    #[cfg(test)] checkpoint: Option<&InstallTestCheckpoint>,
) -> Result<(), Error> {
    if !destination.exists() {
        fs::rename(candidate, destination)?;
        #[cfg(test)]
        if let Some(checkpoint) = checkpoint {
            checkpoint(InstallCheckpoint::AfterCandidateInstall);
        }
        return Ok(());
    }
    let backup = unique_sibling(destination);
    fs::rename(destination, &backup)?;
    #[cfg(test)]
    if let Some(checkpoint) = checkpoint {
        checkpoint(InstallCheckpoint::AfterBackupRename);
    }
    if let Err(install_error) = fs::rename(candidate, destination) {
        if let Err(rollback_error) = fs::rename(&backup, destination) {
            return Err(Error::new(
                ErrorKind::Other,
                format!(
                    "install candidate Git directory failed ({install_error}); restoring previous Git directory failed ({rollback_error})"
                ),
            ));
        }
        return Err(install_error.into());
    }
    #[cfg(test)]
    if let Some(checkpoint) = checkpoint {
        checkpoint(InstallCheckpoint::AfterCandidateInstall);
    }
    let _ = fs::remove_dir_all(backup);
    Ok(())
}

fn stream_nul_records(
    ctx: &OpContext,
    git_dir: &Path,
    args: &[&str],
) -> Result<Vec<Vec<u8>>, Error> {
    ctx.check()?;
    let mut command = Command::new("git");
    command
        .args(args)
        .env("GIT_DIR", git_dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    process::configure(&mut command);
    let mut child = command.spawn()?;
    let mut stdout = child.stdout.take().unwrap();
    let (send, receive) = mpsc::sync_channel::<io::Result<Vec<u8>>>(8);
    let reader = thread::spawn(move || {
        let mut chunk = [0; 8192];
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) => break,
                Ok(size) => {
                    if send.send(Ok(chunk[..size].to_vec())).is_err() {
                        return;
                    }
                }
                Err(error) => {
                    let _ = send.send(Err(error));
                    break;
                }
            }
        }
    });
    let mut stderr = child.stderr.take().unwrap();
    let err_reader = thread::spawn(move || read_bounded(&mut stderr));
    let mut records = Vec::new();
    let mut pending = Vec::new();
    let mut reader_done = false;
    let mut status = None;
    while !reader_done || status.is_none() {
        if let Err(error) = ctx.check() {
            let _ = process::kill_group(&mut child);
            let _ = child.wait();
            let _ = reader.join();
            let _ = err_reader.join();
            return Err(error);
        }
        if status.is_none() {
            status = child.try_wait()?;
        }
        match receive.recv_timeout(Duration::from_millis(10)) {
            Ok(Ok(chunk)) => {
                pending.extend_from_slice(&chunk);
                while let Some(end) = pending.iter().position(|byte| *byte == 0) {
                    records.push(pending.drain(..end).collect());
                    pending.remove(0);
                }
            }
            Ok(Err(error)) => {
                let _ = process::kill_group(&mut child);
                let _ = child.wait();
                let _ = reader.join();
                let _ = err_reader.join();
                return Err(error.into());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => reader_done = true,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    if !pending.is_empty() {
        return Err(Error::new(ErrorKind::Other, "unterminated Git tree record"));
    }
    let status = match status {
        Some(status) => status,
        None => child.wait()?,
    };
    let stderr = err_reader.join().unwrap_or_default();
    reader
        .join()
        .map_err(|_| Error::new(ErrorKind::Other, "Git tree reader panicked"))?;
    if !status.success() {
        return Err(git_error(status.code(), &stderr));
    }
    Ok(records)
}

#[cfg(test)]
fn read_nul(data: &[u8]) -> Result<Vec<Vec<u8>>, Error> {
    if !data.is_empty() && !data.ends_with(&[0]) {
        return Err(Error::new(ErrorKind::Other, "unterminated Git tree record"));
    }
    Ok(data
        .split(|b| *b == 0)
        .filter(|x| !x.is_empty())
        .map(<[u8]>::to_vec)
        .collect())
}
fn valid_oid(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|c| c.is_ascii_hexdigit())
}
fn root(r: &RepoConfig) -> BaseNode {
    BaseNode {
        repo_id: r.id.clone(),
        path: model::clean_path(b"."),
        node_type: NodeType::Dir,
        mode: 0o755,
        object_oid: String::new(),
        size_state: SizeState::Known,
        size_bytes: 0,
    }
}
fn add_dirs(r: &RepoConfig, nodes: &mut Vec<BaseNode>) {
    let mut known = nodes
        .iter()
        .map(|n| n.path.as_bytes().to_vec())
        .collect::<HashSet<_>>();
    let mut extra = Vec::new();
    for node in nodes.iter() {
        let p = node.path.as_bytes();
        let mut end = p.len();
        while let Some(i) = p[..end].iter().rposition(|b| *b == b'/') {
            let b = p[..i].to_vec();
            if b.is_empty() {
                break;
            }
            if known.insert(b.clone()) {
                extra.push(BaseNode {
                    repo_id: r.id.clone(),
                    path: model::clean_path(&b),
                    node_type: NodeType::Dir,
                    mode: 0o755,
                    object_oid: String::new(),
                    size_state: SizeState::Known,
                    size_bytes: 0,
                });
            }
            end = i;
        }
    }
    nodes.extend(extra);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        logging::Logger,
        model::GitStore,
        test_support::git_fixture::{GitFixture, run as git},
    };
    fn config(f: &GitFixture) -> RepoConfig {
        config_at(&f.git_dir)
    }
    pub(super) fn config_at(git_dir: &Path) -> RepoConfig {
        RepoConfig {
            id: model::RepoId("fixture".into()),
            name: "fixture".into(),
            mount_root: PathBuf::new(),
            mount_path: PathBuf::new(),
            remote_url: String::new(),
            remote_url_redacted: String::new(),
            branch: "main".into(),
            refresh_interval: Duration::from_secs(1),
            git_dir: git_dir.to_path_buf(),
            overlay_dir: PathBuf::new(),
            blob_cache_dir: git_dir.parent().unwrap().join("cache"),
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
    fn store() -> Store {
        Store::new(Logger::new(Box::new(std::io::sink())))
    }
    #[test]
    fn nul_records_preserve_raw_names_and_reject_tail() {
        assert_eq!(
            read_nul(b"a\0\xff\0").unwrap(),
            vec![b"a".to_vec(), vec![0xff]]
        );
        assert!(read_nul(b"a\0tail").is_err());
    }

    #[test]
    fn batch_size_check_disables_lazy_fetch_and_updates_duplicate_oids() {
        let f = GitFixture::new();
        let repo = config(&f);
        let oid = "0123456789abcdef0123456789abcdef01234567";
        let mut nodes = ["first", "second"].map(|path| BaseNode {
            repo_id: repo.id.clone(),
            path: model::clean_path(path.as_bytes()),
            node_type: NodeType::File,
            mode: 0o100644,
            object_oid: oid.to_owned(),
            size_state: SizeState::Unknown,
            size_bytes: 0,
        });
        let mut calls = 0;

        store()
            .batch_sizes_with(
                &OpContext::background(),
                &repo,
                &mut nodes,
                |_, _, args, env, input| {
                    calls += 1;
                    assert_eq!(args, &["cat-file", "--batch-check", "--buffer"]);
                    assert_eq!(env.len(), 1);
                    assert_eq!(env[0].0, "GIT_NO_LAZY_FETCH");
                    assert_eq!(env[0].1.to_string_lossy(), "1");
                    assert_eq!(input, format!("{oid}\n").as_bytes());
                    Ok(format!("{oid} blob 7\n").into_bytes())
                },
            )
            .unwrap();

        assert_eq!(calls, 1);
        assert!(
            nodes
                .iter()
                .all(|node| node.size_state == SizeState::Known && node.size_bytes == 7)
        );
    }

    #[test]
    fn sha1_and_sha256_object_ids_are_valid() {
        assert!(valid_oid(&"a".repeat(40)));
        assert!(valid_oid(&"b".repeat(64)));
        assert!(!valid_oid("abc"));
    }
    #[test]
    fn credential_secrets_are_environment_only() {
        let (url, env) =
            credentials("https://u:synthetic-secret@example.invalid/repo.git").unwrap();
        assert!(!url.contains("synthetic-secret"));
        assert!(env.iter().all(|(k, v)| !k.contains("synthetic-secret")
            && !v.to_string_lossy().contains("synthetic-secret")
            || k == "AFS_GIT_PASSWORD"));
        assert!(
            env.iter()
                .any(|(k, v)| k == "AFS_GIT_PASSWORD" && v == "synthetic-secret")
        );
    }
    #[test]
    fn credential_urls_cover_common_safe_and_rejected_forms() {
        assert_eq!(credentials("").unwrap().0, "");
        assert_eq!(
            credentials("https://example.invalid/org/repo.git")
                .unwrap()
                .1
                .len(),
            0
        );
        assert_eq!(
            credentials("file:///tmp/repo@backup.git").unwrap().0,
            "file:///tmp/repo@backup.git"
        );
        assert_eq!(
            credentials("git@example.invalid:org/repo.git").unwrap().0,
            "git@example.invalid:org/repo.git"
        );
        let (token_url, token_env) =
            credentials("https://ghp_synthetic@example.invalid/repo.git").unwrap();
        assert!(!token_url.contains("ghp_synthetic"));
        assert!(
            token_env
                .iter()
                .any(|(key, value)| key == "AFS_GIT_PASSWORD" && value == "ghp_synthetic")
        );
        assert!(credentials("https://user:secret@example.invalid/repo.git?token=oops").is_err());
        assert!(credentials("ssh://git:secret@example.invalid/repo.git").is_err());
        assert_eq!(
            credentials("ssh://git@example.invalid/repo.git").unwrap().0,
            "ssh://git@example.invalid/repo.git"
        );
        assert_eq!(
            credentials("https://example.invalid/org/@repo.git")
                .unwrap()
                .0,
            "https://example.invalid/org/@repo.git"
        );
        assert!(credentials("git://user:secret@example.invalid/repo.git").is_err());
    }

    #[test]
    fn zero_oid_matches_sha1_and_sha256_object_formats() {
        let f = GitFixture::new();
        let mut repo = config(&f);
        let ctx = OpContext::background();
        assert_eq!(zero_oid(&ctx, &repo, &store()).unwrap(), "0".repeat(40));

        let temp = tempfile::tempdir().unwrap();
        let sha256 = temp.path().join("sha256");
        fs::create_dir_all(&sha256).unwrap();
        git(&sha256, &["init", "--object-format=sha256", "-q"]);
        repo.git_dir = sha256.join(".git");
        assert_eq!(zero_oid(&ctx, &repo, &store()).unwrap(), "0".repeat(64));
    }
    #[test]
    fn ssh_batch_mode_preserves_identity_and_replaces_existing_option() {
        let command = ssh_batch_mode_command(
            "ssh -o BatchMode=no -i /secrets/deploy_key -o IdentitiesOnly=yes",
        );
        assert!(command.contains("-i /secrets/deploy_key"));
        assert!(command.contains("IdentitiesOnly=yes"));
        assert!(!command.contains("BatchMode=no"));
        assert!(command.contains("BatchMode=yes"));
        assert_eq!(ssh_batch_mode_command(""), "ssh -o BatchMode=yes");
    }
    #[test]
    fn ssh_batch_mode_removes_quoted_forms_and_preserves_proxy_command() {
        for command in [
            r#"ssh -o "BatchMode=no" -i /secrets/deploy_key"#,
            r#"ssh -o BatchMode="no" -i /secrets/deploy_key"#,
            r#"ssh -o "BatchMode"=no -i /secrets/deploy_key"#,
            r#"ssh -o 'BatchMode no' -i /secrets/deploy_key"#,
            r#"ssh '-o' 'BatchMode=no' -i /secrets/deploy_key"#,
            r#"ssh -oBatchMode="no" -i /secrets/deploy_key"#,
        ] {
            let result = ssh_batch_mode_command(command);
            assert!(!result.contains("BatchMode=no"), "{result}");
            assert!(result.contains("BatchMode=yes"), "{result}");
            assert!(result.contains("-i /secrets/deploy_key"), "{result}");
        }
        let proxy = ssh_batch_mode_command(
            "ssh -o ProxyCommand='ssh -o BatchMode=no bastion' -i /secrets/deploy_key",
        );
        assert!(proxy.contains("ProxyCommand=ssh -o BatchMode=no bastion"));
        assert!(proxy.contains("BatchMode=yes"));
    }
    #[test]
    fn ssh_batch_mode_quotes_shell_tokens_and_preserves_expansions() {
        let quoted = ssh_batch_mode_command(
            r"ssh -i /tmp/key\ prod -o UserKnownHostsFile=/tmp/known\ hosts",
        );
        assert!(quoted.contains("'/tmp/key prod'"), "{quoted}");
        assert!(
            quoted.contains("'UserKnownHostsFile=/tmp/known hosts'"),
            "{quoted}"
        );

        let expansion = ssh_batch_mode_command(r#"ssh -i "$HOME/.ssh/deploy key""#);
        assert!(expansion.contains("$HOME/.ssh/deploy key"), "{expansion}");
        assert!(
            !expansion.contains("'$HOME/.ssh/deploy key'"),
            "{expansion}"
        );

        let escaped = ssh_batch_mode_command(r"ssh -i '/tmp/key$prod dir'");
        assert!(escaped.contains(r"/tmp/key\$prod dir"), "{escaped}");
        assert!(!escaped.contains("/tmp/key$prod dir"), "{escaped}");
    }
    #[test]
    fn retry_classifier_retries_transport_and_rejects_permanent_index_errors() {
        assert!(retryable(&Error::new(
            ErrorKind::Git {
                exit_code: Some(1),
                signal: None
            },
            "fatal: early EOF"
        )));
        assert!(!retryable(&Error::new(
            ErrorKind::Git {
                exit_code: Some(1),
                signal: None
            },
            "fatal: index-pack failed"
        )));
    }
    #[test]
    fn large_batch_input_and_output_do_not_deadlock() {
        let f = GitFixture::new();
        let oid = String::from_utf8(git(&f.root, &["rev-parse", "HEAD:README.md"]))
            .unwrap()
            .trim()
            .to_owned();
        // Exceed ordinary stdin and stdout pipe capacities by orders of
        // magnitude so cat-file must produce output while stdin is still sent.
        let mut input = Vec::with_capacity(oid.len().saturating_add(1) * 100_000);
        for _ in 0..100_000 {
            input.extend_from_slice(oid.as_bytes());
            input.push(b'\n');
        }
        let output = run(
            &OpContext::background(),
            &f.git_dir,
            &["cat-file", "--batch-check", "--buffer"],
            &[],
            Some(&input),
        )
        .unwrap();
        assert!(output.status.success());
        assert_eq!(
            output.stdout.split(|byte| *byte == b'\n').count() - 1,
            100_000
        );
    }
    #[test]
    fn cancellation_while_writing_batch_input_reaps_child() {
        let f = GitFixture::new();
        let oid = String::from_utf8(git(&f.root, &["rev-parse", "HEAD:README.md"]))
            .unwrap()
            .trim()
            .to_owned();
        let mut input = Vec::with_capacity(oid.len().saturating_add(1) * 300_000);
        for _ in 0..300_000 {
            input.extend_from_slice(oid.as_bytes());
            input.push(b'\n');
        }
        let ctx = OpContext::background();
        let cancel = ctx.clone();
        let cancel_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(5));
            cancel.cancel();
        });
        let error = run(
            &ctx,
            &f.git_dir,
            &["cat-file", "--batch-check", "--buffer"],
            &[],
            Some(&input),
        )
        .unwrap_err();
        cancel_thread.join().unwrap();
        assert!(error.is_cancelled());
    }
    #[test]
    fn cancellation_during_retry_backoff_preserves_both_failures() {
        let ctx = OpContext::background();
        let cancel = ctx.clone();
        let thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            cancel.cancel();
        });
        let error = store()
            .retry(&ctx, || -> Result<(), Error> {
                Err(Error::new(
                    ErrorKind::Git {
                        exit_code: Some(1),
                        signal: None,
                    },
                    "early EOF",
                ))
            })
            .unwrap_err();
        thread.join().unwrap();
        assert_eq!(error.causes().len(), 2);
        assert!(matches!(error.causes()[0].kind(), ErrorKind::Git { .. }));
        assert!(error.causes()[1].is_cancelled());
    }
    #[test]
    fn tree_index_and_binary_cache_round_trip() {
        let f = GitFixture::new();
        f.write("nested/data.bin", b"line\n\0\xff");
        f.commit_all("binary");
        let oid = String::from_utf8(git(&f.root, &["rev-parse", "HEAD:nested/data.bin"])).unwrap();
        let repo = config(&f);
        let s = store();
        let ctx = OpContext::background();
        let nodes = s
            .build_tree_index(
                &ctx,
                &repo,
                String::from_utf8(git(&f.root, &["rev-parse", "HEAD"]))
                    .unwrap()
                    .trim(),
            )
            .unwrap();
        let path = model::clean_path(b"nested/data.bin");
        let entry = nodes.iter().find(|n| n.path == path).unwrap();
        assert_eq!(entry.size_state, SizeState::Known);
        assert_eq!(entry.size_bytes, 7);
        let cache = f.root.join("cache/object");
        assert_eq!(s.blob_to_cache(&ctx, &repo, oid.trim(), &cache).unwrap(), 7);
        assert_eq!(fs::read(cache).unwrap(), b"line\n\0\xff");
    }

    #[test]
    fn tree_index_preserves_gitlink_as_directory() {
        let f = GitFixture::new();
        let gitlink_oid = String::from_utf8(git(&f.root, &["rev-parse", "HEAD"]))
            .unwrap()
            .trim()
            .to_owned();
        git(
            &f.root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000",
                &gitlink_oid,
                "dir/submodule",
            ],
        );
        git(&f.root, &["commit", "-qm", "add gitlink"]);
        let tree_oid = String::from_utf8(git(&f.root, &["rev-parse", "HEAD"]))
            .unwrap()
            .trim()
            .to_owned();
        let repo = config(&f);

        let nodes = store()
            .build_tree_index(&OpContext::background(), &repo, &tree_oid)
            .unwrap();
        let gitlink = nodes
            .iter()
            .find(|node| node.path.as_bytes() == b"dir/submodule")
            .unwrap();
        assert_eq!(gitlink.node_type, NodeType::Dir);
        assert_eq!(gitlink.mode, 0o160000);
        assert_eq!(gitlink.object_oid, gitlink_oid);
        assert_eq!(gitlink.size_state, SizeState::Known);
        assert_eq!(gitlink.size_bytes, 0);
        assert!(
            nodes
                .iter()
                .any(|node| node.path.as_bytes() == b"dir" && node.node_type == NodeType::Dir)
        );
    }

    #[test]
    fn tree_index_preserves_non_ascii_paths() {
        let f = GitFixture::new();
        f.write("café.txt", b"accented\n");
        f.write("日本語.md", b"unicode\n");
        f.commit_all("add non-ASCII paths");
        let tree_oid = String::from_utf8(git(&f.root, &["rev-parse", "HEAD"]))
            .unwrap()
            .trim()
            .to_owned();

        let nodes = store()
            .build_tree_index(&OpContext::background(), &config(&f), &tree_oid)
            .unwrap();
        for path in ["café.txt", "日本語.md"] {
            let expected = model::clean_path(path.as_bytes());
            assert!(nodes.iter().any(|node| node.path == expected));
        }
    }

    #[test]
    fn commit_timestamp_matches_git_commit_epoch() {
        let f = GitFixture::new();
        let oid = String::from_utf8(git(&f.root, &["rev-parse", "HEAD"]))
            .unwrap()
            .trim()
            .to_owned();
        let expected = String::from_utf8(git(&f.root, &["show", "-s", "--format=%ct", &oid]))
            .unwrap()
            .trim()
            .parse::<i64>()
            .unwrap();

        let timestamp = store()
            .commit_timestamp(&OpContext::background(), &config(&f), &oid)
            .unwrap();

        assert_eq!(timestamp, expected);
    }

    #[test]
    fn existing_index_keeps_staged_entries() {
        let f = GitFixture::new();
        f.write("README.md", b"staged change\n");
        git(&f.root, &["add", "README.md"]);
        let before = git(&f.root, &["ls-files", "--stage"]);
        let s = store();
        s.ensure_index_initialized(&OpContext::background(), &config(&f))
            .unwrap();
        assert_eq!(git(&f.root, &["ls-files", "--stage"]), before);
    }
    #[test]
    fn matching_source_receipt_restores_head_without_resetting_index() {
        let f = GitFixture::new();
        let first = String::from_utf8(git(&f.root, &["rev-parse", "HEAD"]))
            .unwrap()
            .trim()
            .to_owned();
        f.write("README.md", b"required source\n");
        f.commit_all("required source");
        let required = String::from_utf8(git(&f.root, &["rev-parse", "HEAD"]))
            .unwrap()
            .trim()
            .to_owned();
        let branch = String::from_utf8(git(&f.root, &["symbolic-ref", "--short", "HEAD"]))
            .unwrap()
            .trim()
            .to_owned();
        let ref_name = format!("refs/heads/{branch}");
        let staged = f.root.join("staged-content");
        fs::write(&staged, b"staged data\n").unwrap();
        let staged_oid = String::from_utf8(git(
            &f.root,
            &["hash-object", "-w", staged.to_str().unwrap()],
        ))
        .unwrap()
        .trim()
        .to_owned();
        git(
            &f.root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "100644",
                &staged_oid,
                "staged.txt",
            ],
        );
        git(&f.root, &["update-ref", "--no-deref", "HEAD", &first]);

        let mut repo = config(&f);
        repo.acquired_ref = ref_name.clone();
        repo.acquired_commit = required.clone();
        let prepared = store()
            .prepare_source(
                &OpContext::background(),
                &repo,
                &SourceRequirement {
                    ref_name,
                    required_commit: required.clone(),
                    depth: 1,
                },
            )
            .unwrap();
        assert!(prepared.verified);
        assert!(!prepared.acquired);
        assert_eq!(prepared.commit, required);
        assert_eq!(
            git(&f.root, &["rev-parse", "HEAD"]).trim_ascii(),
            prepared.commit.as_bytes()
        );
        assert_eq!(
            git(&f.root, &["diff", "--cached", "--name-only", "HEAD"]),
            b"staged.txt\n"
        );
    }
    #[test]
    fn install_failure_after_backup_restores_refs_and_staged_index_without_leaking_backups() {
        let f = GitFixture::new();
        git(&f.root, &["branch", "local-only"]);
        f.write("README.md", b"staged change that must survive rollback\n");
        git(&f.root, &["add", "README.md"]);
        let original_head = fs::read(f.git_dir.join("HEAD")).unwrap();
        let original_refs = git(&f.root, &["show-ref"]);
        let original_index = fs::read(f.git_dir.join("index")).unwrap();
        let original_staged = git(&f.root, &["ls-files", "--stage"]);
        let directory_entries = || {
            fs::read_dir(&f.root)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<std::collections::BTreeSet<_>>()
        };
        let original_entries = directory_entries();
        let missing_candidate = f.root.join("missing-candidate");

        // The existing destination is moved aside before this missing candidate makes the
        // second rename fail. This exercises filesystem-error rollback, not crash recovery.
        for _ in 0..3 {
            let error = install_git_dir(&missing_candidate, &f.git_dir, None).unwrap_err();
            let source = std::error::Error::source(&error)
                .unwrap()
                .downcast_ref::<io::Error>()
                .unwrap();
            assert_eq!(source.kind(), io::ErrorKind::NotFound);
            assert_eq!(fs::read(f.git_dir.join("HEAD")).unwrap(), original_head);
            assert_eq!(fs::read(f.git_dir.join("index")).unwrap(), original_index);
            assert_eq!(git(&f.root, &["show-ref"]), original_refs);
            assert_eq!(git(&f.root, &["ls-files", "--stage"]), original_staged);
            assert_eq!(
                git(&f.root, &["show", ":README.md"]),
                b"staged change that must survive rollback\n"
            );
            assert_eq!(
                directory_entries(),
                original_entries,
                "failed installs must not accumulate backup directories"
            );
        }
    }
    #[test]
    fn source_acquisition_installs_verified_candidate_and_preserves_old_gitdir_on_mismatch() {
        let f = GitFixture::new();
        let required = String::from_utf8(git(&f.root, &["rev-parse", "HEAD"]))
            .unwrap()
            .trim()
            .to_owned();
        let branch = String::from_utf8(git(&f.root, &["symbolic-ref", "--short", "HEAD"]))
            .unwrap()
            .trim()
            .to_owned();
        let ref_name = format!("refs/heads/{branch}");
        let remote = f.root.with_file_name("remote.git");
        git(
            &f.root,
            &[
                "clone",
                "--bare",
                f.root.to_str().unwrap(),
                remote.to_str().unwrap(),
            ],
        );
        let mut repo = config(&f);
        repo.remote_url = remote.to_string_lossy().into_owned();

        let store = store();
        let prepared = store
            .prepare_source(
                &OpContext::background(),
                &repo,
                &SourceRequirement {
                    ref_name: ref_name.clone(),
                    required_commit: required.clone(),
                    depth: 1,
                },
            )
            .unwrap();
        assert!(prepared.verified && prepared.acquired);
        assert_eq!(
            git(
                &f.root,
                &[
                    "--git-dir",
                    repo.git_dir.to_str().unwrap(),
                    "rev-parse",
                    "HEAD"
                ]
            )
            .trim_ascii(),
            required.as_bytes()
        );
        assert_eq!(
            git(&repo.git_dir, &["config", "--get", "core.bare"]).trim_ascii(),
            b"false"
        );
        assert_eq!(
            git(
                &repo.git_dir,
                &["rev-parse", "--verify", VERIFIED_SOURCE_TRACKING_REF],
            )
            .trim_ascii(),
            required.as_bytes()
        );
        assert!(index_is_initialized(&repo.git_dir));

        let wrong_commit = "0123456789abcdef0123456789abcdef01234567";
        let failed = store.prepare_source(
            &OpContext::background(),
            &repo,
            &SourceRequirement {
                ref_name,
                required_commit: wrong_commit.into(),
                depth: 1,
            },
        );
        assert!(failed.is_err());
        assert_eq!(
            git(&repo.git_dir, &["rev-parse", "HEAD"]).trim_ascii(),
            required.as_bytes(),
            "a rejected candidate must not replace the installed Git directory"
        );
    }
    #[test]
    fn ahead_behind_returns_zero_when_remote_branch_is_missing() {
        let f = GitFixture::new();
        let (ahead, behind, diverged) = store()
            .compute_ahead_behind(&OpContext::background(), &config(&f))
            .unwrap();
        assert_eq!((ahead, behind, diverged), (0, 0, false));
    }
    #[cfg(unix)]
    #[test]
    fn status_hook_quotes_repo_name_and_does_not_touch_index_lock() {
        let f = GitFixture::new();
        let mut repo = config(&f);
        let marker = f.root.join("shell-injection-marker");
        repo.name = format!("x'; touch '{}'; #", marker.display());
        let lock = repo.git_dir.join("index.lock");
        fs::write(&lock, b"owned by another Git process").unwrap();
        let state_root = f.root.join("state");
        store()
            .configure_status_optimization(&OpContext::background(), &repo, &state_root)
            .unwrap();
        let hook = repo.git_dir.join("hooks").join("artifact-fs-fsmonitor");
        let _ = Command::new("sh")
            .arg(&hook)
            .args(["1", "token"])
            .output()
            .unwrap();
        assert!(!marker.exists(), "hook executed injected shell syntax");
        assert_eq!(fs::read(&lock).unwrap(), b"owned by another Git process");
        let configured = git(&repo.git_dir, &["config", "--get", "core.fsmonitor"]);
        assert_eq!(
            String::from_utf8(configured).unwrap().trim(),
            hook.to_str().unwrap()
        );
    }
    #[test]
    fn fetched_branch_transition_preserves_staged_changes() {
        let f = GitFixture::new();
        let branch = String::from_utf8(git(&f.root, &["symbolic-ref", "--short", "HEAD"]))
            .unwrap()
            .trim()
            .to_owned();
        git(
            &f.root,
            &["remote", "add", "origin", f.root.to_str().unwrap()],
        );
        git(
            &f.root,
            &[
                "fetch",
                "origin",
                &format!("refs/heads/{branch}:refs/remotes/origin/{branch}"),
            ],
        );
        f.write("README.md", b"staged before branch preparation\n");
        git(&f.root, &["add", "README.md"]);
        let before = git(&f.root, &["diff", "--cached", "--name-only"]);
        store()
            .prepare_fetched_branch(
                &OpContext::background(),
                &config(&f),
                &format!("refs/heads/{branch}"),
            )
            .unwrap();
        assert_eq!(git(&f.root, &["diff", "--cached", "--name-only"]), before);
        assert_eq!(
            String::from_utf8(git(&f.root, &["symbolic-ref", "--short", "HEAD"]))
                .unwrap()
                .trim(),
            branch
        );
    }
    #[test]
    fn prepared_branch_refuses_non_fast_forward_without_moving_head_or_ref() {
        let f = GitFixture::new();
        let branch = String::from_utf8(git(&f.root, &["symbolic-ref", "--short", "HEAD"]))
            .unwrap()
            .trim()
            .to_owned();
        let base = String::from_utf8(git(&f.root, &["rev-parse", "HEAD"]))
            .unwrap()
            .trim()
            .to_owned();

        f.write("local.txt", b"local branch\n");
        f.commit_all("local branch commit");
        let local = String::from_utf8(git(&f.root, &["rev-parse", "HEAD"]))
            .unwrap()
            .trim()
            .to_owned();

        git(&f.root, &["switch", "--detach", &base]);
        f.write("remote.txt", b"divergent fetched branch\n");
        f.commit_all("divergent fetched commit");
        let remote = String::from_utf8(git(&f.root, &["rev-parse", "HEAD"]))
            .unwrap()
            .trim()
            .to_owned();
        git(&f.root, &["switch", &branch]);
        git(
            &f.root,
            &[
                "update-ref",
                &format!("refs/remotes/origin/{branch}"),
                &remote,
            ],
        );

        let mut repo = config(&f);
        repo.prepared_git_dir = true;
        let error = store()
            .prepare_fetched_branch(
                &OpContext::background(),
                &repo,
                &format!("refs/heads/{branch}"),
            )
            .unwrap_err();
        assert!(error.to_string().contains("non-fast-forward"));
        assert_eq!(
            git(&f.root, &["rev-parse", "HEAD"]).trim_ascii(),
            local.as_bytes()
        );
        assert_eq!(
            git(&f.root, &["rev-parse", &format!("refs/heads/{branch}")]).trim_ascii(),
            local.as_bytes()
        );
    }
    #[test]
    fn blobless_clone_fetches_an_exact_canonical_tag() {
        let source = GitFixture::new();
        git(&source.root, &["tag", "release-v1"]);
        let temp = tempfile::tempdir().unwrap();
        let mut repo = config(&source);
        repo.git_dir = temp.path().join("clone").join(".git");
        repo.remote_url = source.root.to_string_lossy().into_owned();
        repo.branch = "refs/tags/release-v1".into();
        store()
            .clone_blobless(&OpContext::background(), &repo)
            .unwrap();
        let (head, reference) = store()
            .resolve_head(&OpContext::background(), &repo)
            .unwrap();
        assert_eq!(
            head,
            String::from_utf8(git(&source.root, &["rev-parse", "refs/tags/release-v1"]))
                .unwrap()
                .trim()
        );
        assert_eq!(reference, "DETACHED");
        assert_eq!(
            String::from_utf8(git(&repo.git_dir, &["config", "--get", "core.ignorecase"]))
                .unwrap()
                .trim(),
            "false"
        );
        assert!(!git(&repo.git_dir, &["ls-files", "--stage"]).is_empty());
    }
    #[test]
    fn bounded_blob_read_rejects_excess_without_poisoning_followup() {
        let f = GitFixture::new();
        f.write("blob", &vec![b'x'; 4096]);
        f.commit_all("blob");
        let repo = config(&f);
        let s = store();
        let ctx = OpContext::background();
        let oid = String::from_utf8(git(&f.root, &["rev-parse", "HEAD:blob"])).unwrap();
        assert_eq!(
            *s.read_blob(&ctx, &repo, oid.trim(), 4096)
                .unwrap()
                .last()
                .unwrap(),
            b'x'
        );
        assert_eq!(
            s.read_blob(&ctx, &repo, oid.trim(), 4095)
                .unwrap_err()
                .kind(),
            &ErrorKind::BlobTooLarge
        );
    }

    #[test]
    fn blob_to_cache_honors_cancelled_context_without_creating_destination() {
        let f = GitFixture::new();
        let oid = String::from_utf8(git(&f.root, &["rev-parse", "HEAD:README.md"]))
            .unwrap()
            .trim()
            .to_owned();
        let destination = f.root.join("cancelled-cache-entry");
        let ctx = OpContext::background();
        ctx.cancel();

        let error = store()
            .blob_to_cache(&ctx, &config(&f), &oid, &destination)
            .unwrap_err();

        assert!(error.is_cancelled());
        assert!(!destination.exists());
    }

    #[cfg(unix)]
    #[test]
    fn verify_blob_accepts_non_utf8_cache_path() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};

        let f = GitFixture::new();
        let oid = String::from_utf8(git(&f.root, &["rev-parse", "HEAD:README.md"]))
            .unwrap()
            .trim()
            .to_owned();
        let temp = tempfile::tempdir().unwrap();
        let mut path = temp.path().as_os_str().as_bytes().to_vec();
        path.extend_from_slice(b"/cache-\xff");
        let path = PathBuf::from(std::ffi::OsString::from_vec(path));
        fs::write(&path, b"fixture\n").unwrap();

        assert!(
            store()
                .verify_blob(&OpContext::background(), &config(&f), &oid, &path)
                .unwrap()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn deadline_kills_pipe_holding_descendant_after_git_exits() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let bindir = temp.path().join("bin");
        fs::create_dir_all(&bindir).unwrap();
        let child_pid = temp.path().join("descendant.pid");
        let fake_git = bindir.join("git");
        fs::write(
            &fake_git,
            format!(
                "#!/bin/sh\nsleep 2 &\necho $! > '{}'\nexit 0\n",
                child_pid.display()
            ),
        )
        .unwrap();
        let mut permissions = fs::metadata(&fake_git).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&fake_git, permissions).unwrap();
        let inherited_path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(bindir).chain(std::env::split_paths(&inherited_path)),
        )
        .unwrap();
        let ctx = OpContext::background().with_timeout(Duration::from_millis(150));
        let start = std::time::Instant::now();

        let error = run(
            &ctx,
            Path::new(""),
            &["ignored"],
            &[("PATH".into(), path)],
            None,
        )
        .unwrap_err();

        assert!(error.is_deadline_exceeded());
        assert!(start.elapsed() < Duration::from_secs(1));
        let pid = fs::read_to_string(child_pid)
            .unwrap()
            .trim()
            .parse::<i32>()
            .unwrap();
        for _ in 0..50 {
            let terminated = fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| stat.split(' ').nth(2).map(|state| state == "Z"))
                .unwrap_or(false);
            if unsafe { libc::kill(pid, 0) } != 0 || terminated {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("Git descendant {pid} survived pipe-wait cancellation");
    }

    #[cfg(unix)]
    #[test]
    fn unix_deadline_kills_git_descendants() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let bindir = temp.path().join("bin");
        fs::create_dir_all(&bindir).unwrap();
        let child_pid = temp.path().join("descendant.pid");
        let fake_git = bindir.join("git");
        fs::write(
            &fake_git,
            format!(
                "#!/bin/sh\nsleep 30 &\necho $! > '{}'\nwait\n",
                child_pid.display()
            ),
        )
        .unwrap();
        let mut permissions = fs::metadata(&fake_git).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&fake_git, permissions).unwrap();
        let inherited_path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(bindir.clone()).chain(std::env::split_paths(&inherited_path)),
        )
        .unwrap();
        let ctx = OpContext::background().with_timeout(Duration::from_millis(100));
        let start = std::time::Instant::now();
        let error = run(
            &ctx,
            Path::new(""),
            &["ignored"],
            &[("PATH".into(), path)],
            None,
        )
        .unwrap_err();
        assert!(error.is_deadline_exceeded());
        assert!(start.elapsed() < Duration::from_secs(2));
        let pid = fs::read_to_string(child_pid)
            .unwrap()
            .trim()
            .parse::<i32>()
            .unwrap();
        for _ in 0..50 {
            // SAFETY: signal 0 only checks whether this test-created process exists.
            let terminated = fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| stat.split(' ').nth(2).map(|state| state == "Z"))
                .unwrap_or(false);
            if unsafe { libc::kill(pid, 0) } != 0 || terminated {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("Git descendant {pid} survived cancellation");
    }
}
