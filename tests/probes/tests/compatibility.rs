use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use r2d2::Pool;
use r2d2_sqlite::SqliteConnectionManager;
use rusqlite::types::ValueRef;
use tempfile::tempdir;

#[test]
fn sqlite_text_round_trip() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    let raw = [b'%', 0xff, b'_', 0];

    // This schema and CAST mirror the Go store's TEXT storage class while
    // retaining arbitrary path bytes, including invalid UTF-8.
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE overlay_entries (
        path TEXT PRIMARY KEY, kind TEXT NOT NULL, backing_path TEXT, mode INTEGER NOT NULL,
        size_bytes INTEGER NOT NULL DEFAULT 0, mtime_unix_ns INTEGER NOT NULL,
        ctime_unix_ns INTEGER NOT NULL, source_oid TEXT, source_mode INTEGER NOT NULL DEFAULT 0,
        target_path TEXT
    );",
    )
    .unwrap();
    conn.execute("INSERT INTO overlay_entries(path, kind, mode, mtime_unix_ns, ctime_unix_ns, target_path) VALUES (CAST(?1 AS TEXT), 'symlink', 511, 1, 1, CAST(?1 AS TEXT))", [&raw[..]]).unwrap();
    drop(conn);

    let manager = SqliteConnectionManager::file(&path)
        .with_init(|conn| conn.execute_batch("PRAGMA busy_timeout=5000; PRAGMA foreign_keys=ON;"));
    let pool = Pool::builder().max_size(2).build(manager).unwrap();
    let first = pool.get().unwrap();
    let second = pool.get().unwrap();
    for conn in [&*first, &*second] {
        assert_eq!(
            conn.query_row("PRAGMA busy_timeout", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            5000
        );
        assert_eq!(
            conn.query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
    let mut stmt = first
        .prepare("SELECT path, typeof(path), target_path FROM overlay_entries")
        .unwrap();
    let (stored, storage_class, target): (Vec<u8>, String, Vec<u8>) = stmt
        .query_row([], |row| {
            let bytes = match row.get_ref(0)? {
                ValueRef::Text(bytes) => bytes.to_vec(),
                other => panic!("legacy path storage class changed: {other:?}"),
            };
            let target = match row.get_ref(2)? {
                ValueRef::Text(bytes) => bytes.to_vec(),
                other => panic!("legacy symlink target storage class changed: {other:?}"),
            };
            Ok((bytes, row.get(1)?, target))
        })
        .unwrap();
    assert_eq!(stored, raw);
    assert_eq!(target, raw);
    assert_eq!(storage_class, "text");
}

#[test]
fn readiness_stop_wakes_blocked_waiter() {
    use artifact_fs_compatibility_probes::Readiness;

    let readiness = Arc::new(Readiness::default());
    let (waiting_tx, waiting_rx) = mpsc::channel();
    let (tx, rx) = mpsc::channel();
    let request_readiness = Arc::clone(&readiness);
    let request = thread::spawn(move || {
        tx.send(request_readiness.wait_with_notification(|| waiting_tx.send(()).unwrap()))
            .unwrap();
    });

    waiting_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("request reached the blocked readiness wait");
    let start = Instant::now();
    readiness.stop();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        Err("stopped")
    );
    request.join().unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "shutdown did not wake the pending request"
    );
}

#[cfg(unix)]
#[test]
fn unix_descendant_deadline() {
    use std::io::{BufRead, BufReader, Read};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;

    let mut command = Command::new("sh");
    command
        .args(["-c", "(sleep 30) & echo ready; wait"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut child = command.spawn().expect("spawn shell with descendant");
    let pgid = child.id() as i32;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut stdout = BufReader::new(stdout);
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        ready_tx.send(line).unwrap();
        let mut remaining_stdout = Vec::new();
        stdout.read_to_end(&mut remaining_stdout).unwrap();
        let mut stderr_bytes = Vec::new();
        let mut stderr = stderr;
        stderr.read_to_end(&mut stderr_bytes).unwrap();
        done_tx.send(()).unwrap();
    });
    assert_eq!(
        ready_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        "ready\n"
    );
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_millis(100) {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        child.try_wait().unwrap().is_none(),
        "fixture exited before the deadline"
    );
    let result = unsafe { libc::kill(-pgid, libc::SIGKILL) };
    assert_eq!(result, 0, "deadline must terminate the process group");
    child.wait().unwrap();
    done_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("inherited stdout/stderr pipes close after descendants are killed");
    reader.join().unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "descendant kept inherited pipes open past deadline"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn fuse_mount_options_byte_names_targets_offsets_and_join() {
    use fuser::{
        BackgroundSession, Config, Filesystem, ReplyData, ReplyDirectory, ReplyEntry, Request,
    };
    use std::ffi::OsStr;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::process::Command;
    use std::time::SystemTime;

    struct ProbeFs;
    impl Filesystem for ProbeFs {
        fn lookup(&self, _req: &Request, parent: fuser::INodeNo, name: &OsStr, reply: ReplyEntry) {
            let expected = OsStr::from_bytes(b"bad-\xff-name");
            if parent == fuser::INodeNo::ROOT && name == expected {
                reply.entry(
                    &Duration::from_secs(0),
                    &file_attr(2, fuser::FileType::RegularFile, 0o644, 0),
                    fuser::Generation(0),
                );
            } else if parent == fuser::INodeNo::ROOT && name == OsStr::new("link") {
                reply.entry(
                    &Duration::from_secs(0),
                    &file_attr(3, fuser::FileType::Symlink, 0o777, 4),
                    fuser::Generation(0),
                );
            } else {
                reply.error(fuser::Errno::ENOENT);
            }
        }
        fn getattr(
            &self,
            _req: &Request,
            ino: fuser::INodeNo,
            _fh: Option<fuser::FileHandle>,
            reply: fuser::ReplyAttr,
        ) {
            match ino.0 {
                1 => reply.attr(
                    &Duration::from_secs(0),
                    &file_attr(1, fuser::FileType::Directory, 0o755, 0),
                ),
                2 => reply.attr(
                    &Duration::from_secs(0),
                    &file_attr(2, fuser::FileType::RegularFile, 0o644, 0),
                ),
                3 => reply.attr(
                    &Duration::from_secs(0),
                    &file_attr(3, fuser::FileType::Symlink, 0o777, 9),
                ),
                _ => reply.error(fuser::Errno::ENOENT),
            }
        }
        fn readdir(
            &self,
            _req: &Request,
            ino: fuser::INodeNo,
            _fh: fuser::FileHandle,
            offset: u64,
            mut reply: ReplyDirectory,
        ) {
            if ino != fuser::INodeNo::ROOT {
                reply.error(fuser::Errno::ENOENT);
                return;
            }
            let mut entries = vec![
                (
                    fuser::INodeNo::ROOT,
                    std::ffi::OsString::from("."),
                    fuser::FileType::Directory,
                ),
                (
                    fuser::INodeNo::ROOT,
                    std::ffi::OsString::from(".."),
                    fuser::FileType::Directory,
                ),
                (
                    fuser::INodeNo(2),
                    std::ffi::OsString::from_vec(b"bad-\xff-name".to_vec()),
                    fuser::FileType::RegularFile,
                ),
                (
                    fuser::INodeNo(3),
                    std::ffi::OsString::from("link"),
                    fuser::FileType::Symlink,
                ),
            ];
            entries.extend((0..512).map(|i| {
                (
                    fuser::INodeNo(4 + i),
                    std::ffi::OsString::from(format!("padding-{i:04}")),
                    fuser::FileType::RegularFile,
                )
            }));
            for (index, (inode, name, kind)) in entries.iter().enumerate().skip(offset as usize) {
                if reply.add(*inode, index as u64 + 1, *kind, name) {
                    break;
                }
            }
            reply.ok();
        }
        fn readlink(&self, _req: &Request, ino: fuser::INodeNo, reply: ReplyData) {
            if ino == fuser::INodeNo(3) {
                reply.data(b"target-\xfe");
            } else {
                reply.error(fuser::Errno::ENOENT);
            }
        }
    }
    fn file_attr(ino: u64, kind: fuser::FileType, perm: u16, size: u64) -> fuser::FileAttr {
        fuser::FileAttr {
            ino: fuser::INodeNo(ino),
            size,
            blocks: 1,
            atime: SystemTime::UNIX_EPOCH,
            mtime: SystemTime::UNIX_EPOCH,
            ctime: SystemTime::UNIX_EPOCH,
            crtime: SystemTime::UNIX_EPOCH,
            kind,
            perm,
            nlink: 1,
            uid: 0,
            gid: 0,
            rdev: 0,
            blksize: 4096,
            flags: 0,
        }
    }

    let mount = tempdir().unwrap();
    let mut config = Config::default();
    config.mount_options.extend([
        fuser::MountOption::FSName("artifact-fs-probe".into()),
        fuser::MountOption::Subtype("compatibility".into()),
    ]);
    let session: BackgroundSession =
        fuser::spawn_mount(ProbeFs, mount.path(), &config).expect("mount FUSE probe");
    let mounted_entries: Vec<_> = std::fs::read_dir(mount.path())
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(
        mounted_entries
            .iter()
            .any(|e| e.file_name().as_bytes() == b"bad-\xff-name")
    );
    assert_eq!(
        mounted_entries.len(),
        514,
        "directory continuation lost entries across offsets"
    );
    assert_eq!(
        std::fs::read_link(mount.path().join("link"))
            .unwrap()
            .as_os_str()
            .as_bytes(),
        b"target-\xfe"
    );

    // Continue from a non-zero directory offset; fuser's reply offset must
    // remain usable by the kernel on the next readdir request.
    let non_utf8_path = mount.path().join(OsStr::from_bytes(b"bad-\xff-name"));
    assert!(std::fs::metadata(non_utf8_path).unwrap().is_file());
    drop(mounted_entries);
    session
        .umount_and_join()
        .expect("unmount and join the serving thread");
    let mount_output = Command::new("mount")
        .output()
        .expect("inspect mounts after unmount");
    let mount_output = String::from_utf8_lossy(&mount_output.stdout);
    assert!(
        !mount_output.contains(&mount.path().to_string_lossy().to_string()),
        "probe mount remains mounted"
    );
}
