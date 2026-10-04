//! Process-crash acceptance gates. These prove SIGKILL behavior, not power-loss durability.
//! Set AFS_TEST_ARTIFACT_DIR to retain each fixture and its child/restart logs.

use super::*;
use crate::model::GitStore;
use std::{
    os::unix::process::ExitStatusExt,
    process::{Child, ExitStatus},
    time::Instant,
};

const CHILD_TEST: &str = "gitstore::recovery_tests::install_crash_child";
const STAGED_BYTES: &[u8] = b"local staged bytes\0\xff\n";
const RESTART_STAGED_BYTES: &[u8] = b"staged after first restart\0\xfe\n";

struct Case {
    _temp: Option<tempfile::TempDir>,
    root: PathBuf,
    context: OpContext,
    repo: RepoConfig,
    requirement: SourceRequirement,
    old_commit: String,
    wrong_commit: String,
}

impl Case {
    fn new(name: &str) -> Self {
        let temp = match std::env::var_os("AFS_TEST_ARTIFACT_DIR") {
            Some(root) => {
                fs::create_dir_all(&root).unwrap();
                tempfile::Builder::new()
                    .prefix(name)
                    .tempdir_in(root)
                    .unwrap()
            }
            None => tempfile::Builder::new().prefix(name).tempdir().unwrap(),
        };
        let (root, temp) = if std::env::var_os("AFS_TEST_ARTIFACT_DIR").is_some() {
            (temp.keep(), None)
        } else {
            (temp.path().to_path_buf(), Some(temp))
        };
        let remote = root.join("remote.git");
        let mut repo = tests::config_at(&root.join("installed.git"));
        repo.remote_url = remote.to_string_lossy().into_owned();
        repo.branch = "main".into();
        let mut case = Self {
            _temp: temp,
            root,
            context: OpContext::background().with_timeout(Duration::from_secs(30)),
            repo,
            requirement: SourceRequirement {
                ref_name: "refs/heads/pinned".into(),
                required_commit: String::new(),
                depth: 1,
            },
            old_commit: String::new(),
            wrong_commit: String::new(),
        };
        case.git(
            Path::new(""),
            &["init", "--bare", remote.to_str().unwrap()],
            None,
        );
        let old = case.commit(&remote, "old source", None);
        let required = case.commit(&remote, "required source", Some(&old));
        let wrong = case.commit(&remote, "unrelated origin/main", Some(&required));
        case.git(
            &remote,
            &["update-ref", "refs/heads/pinned", &required],
            None,
        );
        case.git(&remote, &["update-ref", "refs/heads/main", &wrong], None);
        case.git(&remote, &["symbolic-ref", "HEAD", "refs/heads/main"], None);
        case.git(
            Path::new(""),
            &[
                "clone",
                "--bare",
                remote.to_str().unwrap(),
                case.repo.git_dir.to_str().unwrap(),
            ],
            None,
        );
        case.git(&case.repo.git_dir, &["config", "core.bare", "false"], None);
        case.git(
            &case.repo.git_dir,
            &["update-ref", "--no-deref", "HEAD", &old],
            None,
        );
        case.git(
            &case.repo.git_dir,
            &["update-ref", "refs/heads/local-only", &old],
            None,
        );
        case.git(&case.repo.git_dir, &["read-tree", &old], None);
        case.stage(&case.repo.git_dir, STAGED_BYTES);
        case.old_commit = old;
        case.wrong_commit = wrong;
        case.requirement.required_commit = required;
        fs::write(
            case.root.join("case.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "required_commit": case.requirement.required_commit,
                "old_commit": case.old_commit,
                "wrong_commit": case.wrong_commit,
            }))
            .unwrap(),
        )
        .unwrap();
        case.event("fixture created");
        case
    }

    fn git(&self, git_dir: &Path, args: &[&str], input: Option<&[u8]>) -> Vec<u8> {
        run_checked(
            &self.context,
            git_dir,
            args,
            &[
                ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
                ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
                ("GIT_AUTHOR_NAME".into(), "Recovery Tests".into()),
                ("GIT_AUTHOR_EMAIL".into(), "tests@example.invalid".into()),
                ("GIT_COMMITTER_NAME".into(), "Recovery Tests".into()),
                ("GIT_COMMITTER_EMAIL".into(), "tests@example.invalid".into()),
            ],
            input,
        )
        .unwrap()
    }

    fn commit(&self, git_dir: &Path, message: &str, parent: Option<&str>) -> String {
        let blob = oid(self.git(
            git_dir,
            &["hash-object", "-w", "--stdin"],
            Some(message.as_bytes()),
        ));
        let tree = oid(self.git(
            git_dir,
            &["mktree"],
            Some(format!("100644 blob {blob}\tREADME.md\n").as_bytes()),
        ));
        let mut args = vec!["commit-tree", &tree];
        if let Some(parent) = parent {
            args.extend(["-p", parent]);
        }
        oid(self.git(git_dir, &args, Some(message.as_bytes())))
    }

    fn stage(&self, git_dir: &Path, bytes: &[u8]) {
        let blob = oid(self.git(git_dir, &["hash-object", "-w", "--stdin"], Some(bytes)));
        self.git(
            git_dir,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "100644",
                &blob,
                "staged.bin",
            ],
            None,
        );
    }

    fn original_state(&self, git_dir: &Path) -> OriginalState {
        OriginalState {
            head: fs::read(git_dir.join("HEAD")).unwrap(),
            refs: self.git(git_dir, &["show-ref"], None),
            index: fs::read(git_dir.join("index")).unwrap(),
            staged: self.git(git_dir, &["show", ":staged.bin"], None),
        }
    }

    fn temporary_gitdirs(&self) -> Vec<PathBuf> {
        let mut paths: Vec<_> = fs::read_dir(&self.root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".artifact-fs-tmp-")
            })
            .collect();
        paths.sort();
        paths
    }

    fn event(&self, message: &str) {
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join("recovery.log"))
            .unwrap();
        writeln!(log, "{message}").unwrap();
        eprintln!("{}: {message}", self.root.display());
    }
}

#[derive(Debug, PartialEq, Eq)]
struct OriginalState {
    head: Vec<u8>,
    refs: Vec<u8>,
    index: Vec<u8>,
    staged: Vec<u8>,
}

fn oid(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap().trim().to_owned()
}

struct BoundedChild(Child);

impl BoundedChild {
    fn kill_and_reap(&mut self) -> ExitStatus {
        self.0.kill().unwrap(); // Child::kill is SIGKILL on Unix.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "killed test child was not reaped"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for BoundedChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_some() {
            return;
        }
        let _ = self.0.kill();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if self.0.try_wait().ok().flatten().is_some() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        eprintln!(
            "failed to reap test child {} within two seconds",
            self.0.id()
        );
    }
}

#[test]
#[ignore = "subprocess helper; parent supplies a private fixture and checkpoint"]
fn install_crash_child() {
    let root = PathBuf::from(std::env::var_os("AFS_GITSTORE_CRASH_ROOT").expect("parent fixture"));
    let wanted = std::env::var("AFS_GITSTORE_CRASH_CHECKPOINT").unwrap();
    let descriptor: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("case.json")).unwrap()).unwrap();
    let mut repo = tests::config_at(&root.join("installed.git"));
    repo.remote_url = root.join("remote.git").to_string_lossy().into_owned();
    let requirement = SourceRequirement {
        ref_name: "refs/heads/pinned".into(),
        required_commit: descriptor["required_commit"].as_str().unwrap().into(),
        depth: 1,
    };
    let mut store = Store::new(Logger::new(Box::new(io::sink())));
    store.install_checkpoint = Some(Box::new(move |checkpoint| {
        let name = match checkpoint {
            InstallCheckpoint::AfterBackupRename => "after-backup",
            InstallCheckpoint::AfterCandidateInstall => "after-candidate",
        };
        if name == wanted {
            fs::write(root.join("checkpoint"), name).unwrap();
            println!("REACHED {name}");
            io::stdout().flush().unwrap();
            // The parent normally SIGKILLs immediately. A broken parent cannot leave this
            // helper running indefinitely, even after the Git operation deadline elapsed.
            thread::sleep(Duration::from_secs(20));
            panic!("parent did not kill child at {name}");
        }
    }));
    store
        .prepare_source(
            &OpContext::background().with_timeout(Duration::from_secs(15)),
            &repo,
            &requirement,
        )
        .unwrap();
    panic!("installation finished without reaching the requested checkpoint");
}

fn crash_and_restart(checkpoint: &str) {
    let case = Case::new(checkpoint);
    let original = case.original_state(&case.repo.git_dir);
    let child_log = fs::File::create(case.root.join("child.log")).unwrap();
    let mut child = BoundedChild(
        Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", CHILD_TEST, "--nocapture"])
            .env("AFS_GITSTORE_CRASH_ROOT", &case.root)
            .env("AFS_GITSTORE_CRASH_CHECKPOINT", checkpoint)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null())
            .stdout(child_log.try_clone().unwrap())
            .stderr(child_log)
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while fs::read(case.root.join("checkpoint")).ok().as_deref() != Some(checkpoint.as_bytes()) {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "child exited before checkpoint; see {}",
            case.root.join("child.log").display()
        );
        assert!(
            Instant::now() < deadline,
            "child did not reach {checkpoint}; see {}",
            case.root.join("child.log").display()
        );
        thread::sleep(Duration::from_millis(10));
    }
    let status = child.kill_and_reap();
    assert_eq!(status.signal(), Some(libc::SIGKILL));
    case.event(&format!(
        "child killed with SIGKILL at {checkpoint}, before prepare_source returned a caller receipt"
    ));

    let temporary = case.temporary_gitdirs();
    let backup = temporary
        .iter()
        .find(|path| fs::read(path.join("HEAD")).unwrap() == original.head)
        .expect("original backup after kill");
    assert_eq!(case.original_state(backup), original);
    let candidate = if checkpoint == "after-backup" {
        assert!(!case.repo.git_dir.exists());
        assert_eq!(temporary.len(), 2);
        temporary.iter().find(|path| *path != backup).unwrap()
    } else {
        assert_eq!(temporary.len(), 1);
        &case.repo.git_dir
    };
    let candidate_index = fs::read(candidate.join("index")).unwrap();
    assert_eq!(
        oid(case.git(candidate, &["rev-parse", "HEAD"], None)),
        case.requirement.required_commit
    );
    assert_eq!(
        oid(case.git(
            candidate,
            &["rev-parse", VERIFIED_SOURCE_TRACKING_REF],
            None
        )),
        case.requirement.required_commit
    );
    assert_ne!(case.requirement.required_commit, case.wrong_commit);
    case.event(&format!(
        "original refs, raw index and binary staged blob intact in {}; verified candidate at {}",
        backup.display(),
        candidate.display()
    ));
    fs::rename(
        case.root.join("remote.git"),
        case.root.join("remote.offline.git"),
    )
    .unwrap();
    case.event("remote moved offline; reopening with fresh Store instances twice");

    let mut repo = case.repo.clone();
    let first = Store::new(Logger::new(Box::new(io::sink()))).prepare_source(
        &case.context,
        &repo,
        &case.requirement,
    );
    case.event(&format!("restart 1: {first:?}"));
    if first.is_ok() {
        assert_eq!(
            fs::read(repo.git_dir.join("index")).unwrap(),
            candidate_index,
            "first recovery must preserve the verified candidate index"
        );
        case.stage(&repo.git_dir, RESTART_STAGED_BYTES);
        repo.acquired_ref = case.requirement.ref_name.clone();
        repo.acquired_commit = case.requirement.required_commit.clone();
    }
    let second = Store::new(Logger::new(Box::new(io::sink()))).prepare_source(
        &case.context,
        &repo,
        &case.requirement,
    );
    case.event(&format!("restart 2: {second:?}"));
    case.event(&format!(
        "remaining temporary Git directories: {:?}",
        case.temporary_gitdirs()
    ));
    assert!(
        first.is_ok() && second.is_ok(),
        "offline recovery failed at {checkpoint}; restart 1: {first:?}; restart 2: {second:?}; artifacts: {}",
        case.root.display()
    );
    assert_eq!(
        oid(case.git(&repo.git_dir, &["rev-parse", "HEAD"], None)),
        case.requirement.required_commit
    );
    assert_eq!(
        case.git(&repo.git_dir, &["show", ":staged.bin"], None),
        RESTART_STAGED_BYTES
    );
    assert!(
        case.temporary_gitdirs().is_empty(),
        "completed recovery left temporary Git directories"
    );
}

#[test]
#[ignore = "process-crash recovery acceptance gate; run explicitly"]
fn reliability_install_crash_after_backup_recovers_source_offline() {
    crash_and_restart("after-backup");
}

#[test]
#[ignore = "process-crash recovery acceptance gate; run explicitly"]
fn reliability_install_crash_after_candidate_recovers_source_offline() {
    crash_and_restart("after-candidate");
}

#[test]
#[ignore = "rollback-failure recovery acceptance gate; run explicitly"]
fn reliability_install_rollback_failure_preserves_recoverable_backup() {
    let case = Case::new("rollback-failure");
    let original = case.original_state(&case.repo.git_dir);
    let destination = case.repo.git_dir.clone();
    let checkpoint = move |step| {
        assert_eq!(step, InstallCheckpoint::AfterBackupRename);
        fs::create_dir(&destination).unwrap();
        fs::write(
            destination.join("collision"),
            b"another directory owns the destination",
        )
        .unwrap();
    };
    let error = install_git_dir(
        &case.root.join("missing-candidate"),
        &case.repo.git_dir,
        Some(&checkpoint),
    )
    .unwrap_err();
    assert_eq!(error.kind(), &ErrorKind::Other);
    assert!(
        error
            .to_string()
            .contains("install candidate Git directory failed")
    );
    assert!(
        error
            .to_string()
            .contains("restoring previous Git directory failed")
    );
    case.event(&format!(
        "real candidate and rollback rename failures: {error}"
    ));
    let backups = case.temporary_gitdirs();
    assert_eq!(backups.len(), 1);
    assert_eq!(case.original_state(&backups[0]), original);
    assert_eq!(
        fs::read(case.repo.git_dir.join("collision")).unwrap(),
        b"another directory owns the destination"
    );
    // Manual restoration proves the preserved backup is usable; it does not assert that
    // production restart currently discovers or automatically restores this directory.
    fs::remove_file(case.repo.git_dir.join("collision")).unwrap();
    fs::remove_dir(&case.repo.git_dir).unwrap();
    fs::rename(&backups[0], &case.repo.git_dir).unwrap();
    assert_eq!(case.original_state(&case.repo.git_dir), original);
    assert!(case.temporary_gitdirs().is_empty());
    case.event("manual backup restore preserved HEAD, refs, raw index and binary staged blob");
}
