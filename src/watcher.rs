//! Poll Git's HEAD and its currently selected loose ref for content changes.

use crate::model::{self, Error, OpContext};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub struct Poller {
    interval: Duration,
    previous: HashMap<PathBuf, Vec<u8>>,
    first_seen_change: HashSet<PathBuf>,
}

impl Poller {
    pub fn new(interval: Duration) -> Self {
        Self {
            interval: if interval.is_zero() {
                Duration::from_millis(500)
            } else {
                interval
            },
            previous: HashMap::new(),
            first_seen_change: HashSet::new(),
        }
    }

    pub fn watch(
        &mut self,
        ctx: &OpContext,
        git_dir: &Path,
        callback: &mut dyn FnMut(),
    ) -> Result<(), Error> {
        let head_path = git_dir.join("HEAD");
        // Prime the baseline before initial reconciliation so changes made
        // while that callback runs are observed on the next poll.
        let _ = self.head_changed(&head_path)?;
        callback();
        loop {
            let tick = ctx.with_timeout(self.interval);
            let _ = tick.wait_cancelled();
            match ctx.check() {
                Ok(()) => {}
                Err(error) if error.is_cancelled() => return Ok(()),
                Err(error) => return Err(error),
            }
            if self.head_changed(&head_path)? {
                callback();
            }
        }
    }

    fn head_changed(&mut self, head_path: &Path) -> Result<bool, Error> {
        if self.changed(head_path) {
            if let Some(ref_path) = self.head_ref_path(head_path) {
                let _ = self.current_ref_changed(&ref_path);
            }
            return Ok(true);
        }
        let Some(ref_path) = self.head_ref_path(head_path) else {
            return Ok(false);
        };
        Ok(self.current_ref_changed(&ref_path))
    }

    fn current_ref_changed(&mut self, path: &Path) -> bool {
        if fs::metadata(path).is_err() {
            self.first_seen_change.insert(path.to_path_buf());
            return false;
        }
        self.changed(path)
    }

    fn head_ref_path(&self, head_path: &Path) -> Option<PathBuf> {
        let data = fs::read(head_path).ok()?;
        let line = trim_ascii(&data);
        let reference = trim_ascii(line.strip_prefix(b"ref: ")?);
        if reference.is_empty() {
            return None;
        }
        let relative = path_from_git_bytes(model::clean_path(reference).as_bytes());
        Some(head_path.parent()?.join(relative))
    }

    fn changed(&mut self, path: &Path) -> bool {
        let Ok(content) = fs::read(path) else {
            return false;
        };
        let first_observation = !self.previous.contains_key(path);
        let previous = self.previous.insert(path.to_path_buf(), content.clone());
        if first_observation {
            return self.first_seen_change.remove(path);
        }
        self.first_seen_change.remove(path);
        previous.as_deref() != Some(content.as_slice())
    }
}

fn trim_ascii(mut value: &[u8]) -> &[u8] {
    while value.first().is_some_and(u8::is_ascii_whitespace) {
        value = &value[1..];
    }
    while value.last().is_some_and(u8::is_ascii_whitespace) {
        value = &value[..value.len() - 1];
    }
    value
}

#[cfg(unix)]
fn path_from_git_bytes(value: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(std::ffi::OsString::from_vec(value.to_vec()))
}

#[cfg(not(unix))]
fn path_from_git_bytes(value: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(value).replace('/', std::path::MAIN_SEPARATOR_STR))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, sync::mpsc, thread, time::SystemTime};

    fn fixture() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let head = dir.path().join("HEAD");
        let main = dir.path().join("refs/heads/main");
        fs::create_dir_all(main.parent().unwrap()).unwrap();
        fs::write(&head, b"ref: refs/heads/main\n").unwrap();
        fs::write(&main, b"commit-1\n").unwrap();
        (dir, head, main)
    }

    fn write(path: &Path, content: &[u8]) {
        fs::write(path, content).unwrap();
    }

    #[test]
    fn test_watch_triggers_on_head_change() {
        let (dir, head, _) = fixture();
        let feature = dir.path().join("refs/heads/feature");
        write(&feature, b"feature\n");
        let context = OpContext::background();
        let child = context.clone();
        let (send, recv) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut poller = Poller::new(Duration::from_millis(5));
            let mut callback = || send.send(()).unwrap();
            poller.watch(&child, dir.path(), &mut callback).unwrap();
        });
        recv.recv_timeout(Duration::from_secs(1)).unwrap(); // startup callback
        thread::sleep(Duration::from_millis(15));
        write(&head, b"ref: refs/heads/feature\n");
        recv.recv_timeout(Duration::from_secs(1)).unwrap();
        context.cancel();
        worker.join().unwrap();
    }

    #[test]
    fn test_watch_triggers_on_current_branch_advance() {
        let (dir, _, main) = fixture();
        let context = OpContext::background();
        let child = context.clone();
        let (send, recv) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut poller = Poller::new(Duration::from_millis(5));
            let mut callback = || send.send(()).unwrap();
            poller.watch(&child, dir.path(), &mut callback).unwrap();
        });
        recv.recv_timeout(Duration::from_secs(1)).unwrap();
        thread::sleep(Duration::from_millis(15));
        write(&main, b"commit-2\n");
        recv.recv_timeout(Duration::from_secs(1)).unwrap();
        context.cancel();
        worker.join().unwrap();
    }

    #[test]
    fn branch_switch_primes_new_ref() {
        let (dir, head, _) = fixture();
        let feature = dir.path().join("refs/heads/feature");
        write(&feature, b"commit-a\n");
        let mut poller = Poller::new(Duration::from_millis(5));
        assert!(!poller.head_changed(&head).unwrap());
        thread::sleep(Duration::from_millis(15));
        write(&head, b"ref: refs/heads/feature\n");
        assert!(poller.head_changed(&head).unwrap());
        thread::sleep(Duration::from_millis(15));
        write(&feature, b"commit-b\n");
        assert!(poller.head_changed(&head).unwrap());
    }

    #[test]
    fn first_loose_ref_appearance_after_switch_is_a_change() {
        let (dir, head, _) = fixture();
        let feature = dir.path().join("refs/heads/feature");
        let mut poller = Poller::new(Duration::from_millis(5));
        assert!(!poller.head_changed(&head).unwrap());
        thread::sleep(Duration::from_millis(15));
        write(&head, b"ref: refs/heads/feature\n");
        assert!(poller.head_changed(&head).unwrap());
        thread::sleep(Duration::from_millis(15));
        write(&feature, b"commit-a\n");
        assert!(poller.head_changed(&head).unwrap());
    }

    #[test]
    fn packed_startup_loose_ref_appearance_is_a_change() {
        let (_dir, head, main) = fixture();
        fs::remove_file(&main).unwrap(); // packed-only startup shape
        let mut poller = Poller::new(Duration::from_millis(5));
        assert!(!poller.head_changed(&head).unwrap());
        thread::sleep(Duration::from_millis(15));
        write(&main, b"commit-1\n");
        assert!(poller.head_changed(&head).unwrap());
    }

    #[test]
    fn head_ref_path_accepts_symbolic_and_ignores_detached_or_malformed_heads() {
        let (dir, head, _) = fixture();
        let poller = Poller::new(Duration::ZERO);
        assert_eq!(
            poller.head_ref_path(&head).unwrap(),
            dir.path().join("refs/heads/main")
        );
        write(&head, b"0123456789012345678901234567890123456789\n");
        assert!(poller.head_ref_path(&head).is_none());
        write(&head, b"ref: \n");
        assert!(poller.head_ref_path(&head).is_none());
        write(&head, b"ref: refs/heads/main/../feature\n");
        assert_eq!(
            poller.head_ref_path(&head).unwrap(),
            dir.path().join("refs/heads/feature")
        );
    }

    #[test]
    fn missing_head_read_does_not_panic_or_change_ref_state() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("HEAD");
        let mut poller = Poller::new(Duration::from_millis(5));
        assert!(!poller.head_changed(&missing).unwrap());
        fs::write(&missing, b"ref: refs/heads/main\n").unwrap();
        assert!(!poller.head_changed(&missing).unwrap());
    }

    #[test]
    fn ref_content_change_with_same_mtime_is_detected() {
        let (_dir, head, main) = fixture();
        let mtime = fs::metadata(&main).unwrap().modified().unwrap();
        let mut poller = Poller::new(Duration::from_secs(1));
        assert!(!poller.head_changed(&head).unwrap());
        write(&main, b"commit-2\n");
        set_mtime(&main, mtime);
        assert!(poller.head_changed(&head).unwrap());
    }

    fn set_mtime(path: &Path, time: SystemTime) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_times(fs::FileTimes::new().set_modified(time))
            .unwrap();
    }

    #[test]
    fn watch_ignores_index_only_changes() {
        let (dir, _, _) = fixture();
        let index = dir.path().join("index");
        write(&index, b"index");
        let context = OpContext::background();
        let child = context.clone();
        let (send, recv) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut poller = Poller::new(Duration::from_millis(5));
            let mut callback = || send.send(()).unwrap();
            poller.watch(&child, dir.path(), &mut callback).unwrap();
        });
        recv.recv_timeout(Duration::from_secs(1)).unwrap();
        thread::sleep(Duration::from_millis(15));
        write(&index, b"index updated");
        assert!(recv.recv_timeout(Duration::from_millis(100)).is_err());
        context.cancel();
        worker.join().unwrap();
    }
}
