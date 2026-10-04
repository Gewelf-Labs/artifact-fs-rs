//! Command-line surface for the `artifact-fs` executable.
//!
//! The lifecycle service currently supports registration-only async adds and
//! registry-backed list/status/refresh/remove operations. Commands whose
//! runtime workers are not implemented return an explicit error.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::{
    auth,
    daemon::{self, service::AddRepoOptions},
    logging::Logger,
    model::{self, OpContext, RepoConfig, RepoId},
};

/// Run a command with process arguments excluding the executable name.
pub fn run(
    args: impl IntoIterator<Item = OsString>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    run_at_root(args, out, err, state_root())
}

fn run_at_root(
    args: impl IntoIterator<Item = OsString>,
    out: &mut dyn Write,
    err: &mut dyn Write,
    root: PathBuf,
) -> i32 {
    let values = args
        .into_iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let Some(command) = values.first().map(String::as_str) else {
        let _ = writeln!(err, "a command is required");
        return 1;
    };
    let parsed = match parse_options(&values[1..]) {
        Ok(parsed) => parsed,
        Err(message) => {
            let _ = writeln!(err, "{message}");
            return 1;
        }
    };

    let result = match command {
        "add-repo" => add_repo(&root, &parsed, out),
        "list-repos" => with_service(&root, |service, ctx| {
            for repo in service.list_repos(ctx)? {
                let reference = repo
                    .branch
                    .strip_prefix("refs/heads/")
                    .unwrap_or(&repo.branch);
                writeln!(
                    out,
                    "{}\t{}\t{}\t{}",
                    repo.name,
                    reference,
                    repo.mount_path.display(),
                    repo.remote_url_redacted
                )?;
            }
            Ok(())
        }),
        "status" => name_option(&parsed).and_then(|name| {
            with_service(&root, |service, ctx| {
                let status = service.status(ctx, &name)?;
                writeln!(out, "{}", format_status_line(&status))?;
                Ok(())
            })
        }),
        "remove-repo" => name_option(&parsed).and_then(|name| {
            with_service(&root, |service, ctx| {
                service.remove_repo(ctx, &name)?;
                writeln!(out, "removed {name}")?;
                Ok(())
            })
        }),
        "set-refresh" => set_refresh(&root, &parsed, out),
        "daemon" => {
            let mount_root = daemon_mount_root(&root, &parsed);
            Err(format!(
                "daemon mounting and worker startup are not implemented (mount root: {})",
                mount_root.display()
            ))
        }
        "fetch" | "prepare" | "remount" | "unmount" | "fsmonitor-hook" => Err(format!(
            "{command} is unavailable until daemon runtime support is implemented"
        )),
        "evict-cache" | "gc" | "doctor" | "prefetch" => {
            writeln!(out, "{command} not implemented yet").map_err(|e| e.to_string())
        }
        _ => Err(format!("unknown command: {command}")),
    };
    match result {
        Ok(()) => 0,
        Err(message) => {
            let _ = writeln!(err, "{message}");
            1
        }
    }
}

fn state_root() -> PathBuf {
    state_root_from(std::env::var_os("ARTIFACT_FS_ROOT"))
}

fn state_root_from(env_root: Option<OsString>) -> PathBuf {
    env_root
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_root)
}

fn default_root() -> PathBuf {
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".local/share/artifact-fs");
    }
    #[cfg(target_os = "linux")]
    {
        PathBuf::from("/var/lib/artifact-fs")
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        PathBuf::from("artifact-fs")
    }
}

fn daemon_mount_root(state_root: &std::path::Path, options: &Options) -> PathBuf {
    options
        .values
        .get("root")
        .map(PathBuf::from)
        .unwrap_or_else(|| state_root.join("mnt"))
}

#[derive(Default)]
struct Options {
    values: BTreeMap<String, String>,
    flags: Vec<String>,
}

fn parse_options(args: &[String]) -> Result<Options, String> {
    let mut result = Options::default();
    let mut index = 0;
    while index < args.len() {
        let item = &args[index];
        let Some(option) = item.strip_prefix("--") else {
            return Err(format!("unexpected argument: {item}"));
        };
        let (key, inline) = option
            .split_once('=')
            .map_or((option, None), |(k, v)| (k, Some(v)));
        if key.is_empty() {
            return Err("empty option name".into());
        }
        if matches!(key, "async" | "prepared-gitdir") {
            if inline.is_some() {
                return Err(format!("--{key} does not take a value"));
            }
            result.flags.push(key.to_owned());
        } else {
            let value = if let Some(value) = inline {
                value.to_owned()
            } else {
                index += 1;
                args.get(index)
                    .filter(|value| !value.starts_with("--"))
                    .ok_or_else(|| format!("--{key} requires a value"))?
                    .clone()
            };
            result.values.insert(key.to_owned(), value);
        }
        index += 1;
    }
    Ok(result)
}

fn add_repo(root: &std::path::Path, options: &Options, out: &mut dyn Write) -> Result<(), String> {
    let name = value(options, "name").trim().to_owned();
    let remote = value(options, "remote").trim().to_owned();
    let branch = value(options, "branch").trim().to_owned();
    let has_ref = options.values.contains_key("ref");
    let mut reference = options
        .values
        .get("ref")
        .cloned()
        .unwrap_or_else(|| "refs/heads/main".into());
    if !branch.is_empty() {
        if has_ref {
            return Err("--ref and --branch cannot be used together".into());
        }
        reference = format!(
            "refs/heads/{}",
            branch.strip_prefix("refs/heads/").unwrap_or(&branch)
        );
    }
    let required_commit = value(options, "require-commit").trim().to_owned();
    if !required_commit.is_empty() && !has_ref && branch.is_empty() {
        return Err("--require-commit requires an explicit --ref".into());
    }
    let asynchronous = options.flags.iter().any(|flag| flag == "async");
    let prepared = options.flags.iter().any(|flag| flag == "prepared-gitdir");
    let git_dir = PathBuf::from(value(options, "git-dir"));
    if prepared && git_dir.as_os_str().is_empty() {
        return Err("--git-dir is required with --prepared-gitdir".into());
    }
    if name.is_empty() {
        return Err("--name is required".into());
    }
    if remote.is_empty() && !prepared {
        return Err("--remote is required".into());
    }
    model::validate_repo_name(&name).map_err(|error| error.to_string())?;
    let refresh = value_default(options, "refresh", "30s").trim().to_owned();
    let (refresh_interval, disabled) = parse_refresh(&refresh)?;
    let depth = value_default(options, "depth", "0")
        .parse::<isize>()
        .map_err(|_| "invalid --depth".to_owned())?;
    let mount_root = PathBuf::from(value(options, "mount-root"));
    let mut config = RepoConfig {
        id: RepoId(name.clone()),
        name: name.clone(),
        mount_root: mount_root.clone(),
        mount_path: PathBuf::new(),
        remote_url: remote.clone(),
        remote_url_redacted: auth::redact_remote_url(&remote),
        branch: reference,
        refresh_interval,
        git_dir,
        overlay_dir: PathBuf::new(),
        blob_cache_dir: PathBuf::new(),
        meta_db_path: PathBuf::new(),
        overlay_db_path: PathBuf::new(),
        enabled: true,
        prepared_git_dir: prepared,
        fetch_ref: value(options, "fetch-ref").to_owned(),
        prepare_state: String::new(),
        prepare_error: String::new(),
        required_commit,
        history_depth: depth,
        remote_refresh_disabled: disabled,
        acquired_ref: String::new(),
        acquired_commit: String::new(),
        acquired_at: None,
        config_version: String::new(),
    };
    with_service(root, |service, ctx| {
        if !mount_root.as_os_str().is_empty() {
            service.set_mount_root(mount_root);
        }
        service.add_repo_with_options(ctx, config.clone(), AddRepoOptions { asynchronous })?;
        // The service applies path defaults to its owned copy; recover the persisted
        // paths through the registry so output and later list output agree.
        config = service
            .list_repos(ctx)?
            .into_iter()
            .find(|repo| repo.name == name)
            .unwrap_or(config);
        if asynchronous {
            writeln!(out, "queued {}", config.name)?;
        } else {
            writeln!(out, "added {}", config.name)?;
        }
        Ok(())
    })
}

fn set_refresh(
    root: &std::path::Path,
    options: &Options,
    out: &mut dyn Write,
) -> Result<(), String> {
    let name = name_option(options)?;
    let interval = value(options, "interval").trim();
    if interval.is_empty() {
        return Err("--name and --interval required".into());
    }
    let (duration, disabled) = parse_refresh(interval)?;
    with_service(root, |service, ctx| {
        service.set_refresh(ctx, &name, duration, disabled)?;
        if disabled {
            writeln!(out, "updated refresh {name} never")?;
        } else {
            writeln!(out, "updated refresh {name} {}", format_duration(duration))?;
        }
        Ok(())
    })
}

fn name_option(options: &Options) -> Result<String, String> {
    let name = value(options, "name").trim().to_owned();
    if name.is_empty() {
        Err("--name is required".into())
    } else {
        Ok(name)
    }
}
fn value<'a>(options: &'a Options, name: &str) -> &'a str {
    options.values.get(name).map(String::as_str).unwrap_or("")
}
fn value_default<'a>(options: &'a Options, name: &str, default: &'a str) -> &'a str {
    options
        .values
        .get(name)
        .map(String::as_str)
        .unwrap_or(default)
}

fn with_service<T>(
    root: &std::path::Path,
    action: impl FnOnce(&daemon::service::Service, &OpContext) -> Result<T, model::Error>,
) -> Result<T, String> {
    let ctx = OpContext::background();
    let service = daemon::service::Service::new(
        &ctx,
        root.to_path_buf(),
        Logger::new(Box::new(io::stderr())),
    )
    .map_err(|error| error.to_string())?;
    action(&service, &ctx).map_err(|error| error.to_string())
}

fn parse_refresh(value: &str) -> Result<(Duration, bool), String> {
    if value.eq_ignore_ascii_case("never") {
        return Ok((Duration::ZERO, true));
    }
    let value = value.trim();
    let split = value
        .find(|ch: char| !ch.is_ascii_digit() && ch != '.')
        .ok_or_else(|| format!("invalid refresh interval {value:?}"))?;
    let number = value[..split]
        .parse::<f64>()
        .map_err(|_| format!("invalid refresh interval {value:?}"))?;
    let unit = &value[split..];
    let multiplier = match unit {
        "ns" => 1e-9,
        "us" | "µs" => 1e-6,
        "ms" => 1e-3,
        "s" => 1.0,
        "m" => 60.0,
        "h" => 3600.0,
        _ => return Err(format!("invalid refresh interval {value:?}")),
    };
    let seconds = number * multiplier;
    if !seconds.is_finite() || seconds <= 0.0 {
        return Err("refresh interval must be positive".into());
    }
    Ok((Duration::from_secs_f64(seconds), false))
}
fn format_duration(value: Duration) -> String {
    if value.as_secs() > 0 {
        format!("{}s", value.as_secs())
    } else if value.subsec_millis() > 0 {
        format!("{}ms", value.subsec_millis())
    } else {
        format!("{}µs", value.subsec_micros())
    }
}

fn format_status_line(status: &model::RepoRuntimeState) -> String {
    let head = &status.current_head_oid;
    let required = if status.required_commit.is_empty() {
        "none"
    } else {
        &status.required_commit
    };
    let acquisition = if status.acquisition.is_empty() {
        "not_required"
    } else {
        &status.acquisition
    };
    let refresh = if status.remote_refresh_disabled {
        "disabled"
    } else {
        "enabled"
    };
    let base_commit = head;
    format!(
        "repo={} state={} head={} ref={} source_ref={} required_commit={} acquisition={} base_commit={} remote_refresh={} ahead={} behind={} diverged={} last_fetch={} result={} prepare_error={} hydrated_blobs={} hydrated_bytes={} overlay_dirty={}",
        status.repo_id,
        status.state,
        head,
        status.current_head_ref,
        status.source_ref,
        required,
        acquisition,
        base_commit,
        refresh,
        status.ahead_count,
        status.behind_count,
        status.diverged,
        format_last_fetch_at(status.last_fetch_at),
        format_last_fetch_result(&status.last_fetch_result),
        format_prepare_error(&status.prepare_error),
        status.hydrated_blob_count,
        status.hydrated_blob_bytes,
        status.dirty_overlay
    )
}
fn format_last_fetch_at(at: Option<SystemTime>) -> String {
    let Some(at) = at else {
        return "never".into();
    };
    let Ok(duration) = at.duration_since(UNIX_EPOCH) else {
        return "never".into();
    };
    let seconds = duration.as_secs();
    // RFC3339 UTC formatter without introducing a date dependency.
    let days = (seconds / 86400) as i64;
    let (year, month, day) = civil_from_days(days);
    let within = seconds % 86400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        within / 3600,
        (within % 3600) / 60,
        within % 60
    )
}
fn civil_from_days(days_since_epoch: i64) -> (i64, i64, i64) {
    let z = days_since_epoch + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    (year, month, day)
}
fn format_last_fetch_result(result: &str) -> &str {
    if result.trim().is_empty() {
        "never"
    } else {
        result
    }
}
fn format_prepare_error(error: &str) -> String {
    let redacted = auth::redact_string(error);
    let collapsed = redacted.split_whitespace().collect::<Vec<_>>().join("_");
    if collapsed.is_empty() {
        "none".into()
    } else {
        collapsed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn invoke(root: &std::path::Path, args: &[&str]) -> (i32, String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_at_root(
            args.iter().map(OsString::from),
            &mut out,
            &mut err,
            root.to_path_buf(),
        );
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    #[cfg(unix)]
    #[test]
    fn roots_are_distinct() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        let mount = temp.path().join("mounted-view");
        assert_eq!(state_root_from(Some(state.clone().into_os_string())), state);
        let daemon_options =
            parse_options(&["--root".into(), mount.to_string_lossy().into_owned()]).unwrap();
        assert_eq!(daemon_mount_root(&state, &daemon_options), mount);
        assert_ne!(state, daemon_mount_root(&state, &daemon_options));
        let (code, stdout, stderr) = invoke(
            &state,
            &[
                "add-repo",
                "--name",
                "repo",
                "--remote",
                "https://example.test/repo",
                "--async",
                "--mount-root",
                mount.to_str().unwrap(),
            ],
        );
        assert_eq!(code, 0, "{stderr}");
        assert_eq!(stdout, "queued repo\n");
        let (code, stdout, stderr) = invoke(&state, &["list-repos"]);
        assert_eq!(code, 0, "{stderr}");
        assert!(stdout.contains(&format!("repo\tmain\t{}", mount.display())));
        assert!(state.join("config/repos.sqlite").exists());
    }

    #[cfg(unix)]
    #[test]
    fn async_register_only() {
        let temp = tempfile::tempdir().unwrap();
        let (code, stdout, stderr) = invoke(
            temp.path(),
            &[
                "add-repo",
                "--name",
                "repo",
                "--remote",
                "https://example.test/repo",
                "--async",
            ],
        );
        assert_eq!(code, 0, "{stderr}");
        assert_eq!(stdout, "queued repo\n");
        let (code, stdout, stderr) = invoke(temp.path(), &["status", "--name", "repo"]);
        assert_eq!(code, 0, "{stderr}");
        assert!(stdout.contains("state=preparing"));
        assert!(
            !temp.path().join("repos/repo/git").exists(),
            "async registration must not clone"
        );
    }

    #[cfg(unix)]
    #[test]
    fn sync_add_is_one_shot_and_does_not_mount() {
        let temp = tempfile::tempdir().unwrap();
        let fixture = crate::test_support::git_fixture::GitFixture::new();
        let branch = String::from_utf8(crate::test_support::git_fixture::run(
            &fixture.root,
            &["branch", "--show-current"],
        ))
        .unwrap();
        let state = temp.path().join("state");
        let mount = temp.path().join("mount");
        let (code, stdout, stderr) = invoke(
            &state,
            &[
                "add-repo",
                "--name",
                "repo",
                "--remote",
                fixture.root.to_str().unwrap(),
                "--branch",
                branch.trim(),
                "--mount-root",
                mount.to_str().unwrap(),
            ],
        );
        assert_eq!(code, 0, "{stderr}");
        assert_eq!(stdout, "added repo\n");
        let (code, stdout, stderr) = invoke(&state, &["status", "--name", "repo"]);
        assert_eq!(code, 0, "{stderr}");
        assert!(stdout.contains("state=unmounted head="));
        assert!(!mount.join("repo").exists());
        assert!(state.join("repos/repo/git/index").exists());
    }

    #[test]
    fn status_format_redacts_and_stays_on_one_line() {
        let status = model::RepoRuntimeState {
            repo_id: RepoId("repo".into()),
            prepare_error: "unable to access https://user:secret@example.test/repo\nfailed".into(),
            ..Default::default()
        };
        let formatted = format_status_line(&status);
        assert!(formatted.contains("required_commit=none"));
        assert!(
            formatted.contains(
                "prepare_error=unable_to_access_https://REDACTED@example.test/repo_failed"
            )
        );
        assert!(!formatted.contains('\n'));
    }
}
