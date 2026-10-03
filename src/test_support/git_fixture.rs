use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use tempfile::TempDir;
pub struct GitFixture {
    _temp: TempDir,
    pub root: PathBuf,
    pub git_dir: PathBuf,
}
impl GitFixture {
    pub fn new() -> Self {
        let temp = tempfile::tempdir().expect("temporary Git fixture");
        let root = temp.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        run(&root, &["init", "-q"]);
        run(&root, &["config", "user.name", "ArtifactFS Tests"]);
        run(&root, &["config", "user.email", "tests@example.invalid"]);
        fs::write(root.join("README.md"), b"fixture\n").unwrap();
        run(&root, &["add", "README.md"]);
        run(&root, &["commit", "-qm", "fixture"]);
        let git_dir = root.join(".git");
        Self {
            _temp: temp,
            root,
            git_dir,
        }
    }
    pub fn write(&self, path: impl AsRef<Path>, bytes: &[u8]) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
    pub fn commit_all(&self, msg: &str) {
        run(&self.root, &["add", "-A"]);
        run(&self.root, &["commit", "-qm", msg]);
    }
}
pub fn run(dir: &Path, args: &[&str]) -> Vec<u8> {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run fixture Git");
    assert!(
        o.status.success(),
        "git {:?}: {}",
        args,
        String::from_utf8_lossy(&o.stderr)
    );
    o.stdout
}
