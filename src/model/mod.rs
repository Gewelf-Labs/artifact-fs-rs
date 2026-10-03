mod context;
mod error;

pub use context::OpContext;
pub use error::{Error, ErrorKind};

use std::{
    fs::File,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

pub const MAX_SYMLINK_TARGET_BYTES: usize = 4096;
pub const PREPARE_STATE_PREPARING: &str = "preparing";
pub const PREPARE_STATE_SYNC_PREPARING: &str = "sync-preparing";
pub const PREPARE_STATE_READY: &str = "ready";
pub const PREPARE_STATE_FAILED: &str = "failed";

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RepoId(pub String);
impl std::fmt::Display for RepoId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl AsRef<str> for RepoId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// A repository-relative path encoded as bytes and normalized by [`clean_path`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RepoPath(Vec<u8>);
impl RepoPath {
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }
    pub fn display_lossy(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.0)
    }
}
impl AsRef<[u8]> for RepoPath {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

/// Match Unix `filepath.Clean` followed by the source's single leading-slash removal.
/// Repository names are bytes: no UTF-8 conversion participates in normalization.
pub fn clean_path(path: &[u8]) -> RepoPath {
    if path.is_empty() || path == b"." || path == b"/" {
        return RepoPath(b".".to_vec());
    }
    let absolute = path[0] == b'/';
    let mut components: Vec<&[u8]> = Vec::new();
    for component in path.split(|b| *b == b'/') {
        if component.is_empty() || component == b"." {
            continue;
        }
        if component == b".." {
            if components.last().is_some_and(|last| *last != b"..") {
                components.pop();
            } else if !absolute {
                components.push(component);
            }
        } else {
            components.push(component);
        }
    }
    if components.is_empty() {
        return RepoPath(b".".to_vec());
    }
    let mut normalized = Vec::with_capacity(path.len());
    for (index, component) in components.iter().enumerate() {
        if index != 0 {
            normalized.push(b'/');
        }
        normalized.extend_from_slice(component);
    }
    RepoPath(normalized)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRequirement {
    pub ref_name: String,
    pub required_commit: String,
    pub depth: isize,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedSource {
    pub ref_name: String,
    pub commit: String,
    pub verified: bool,
    pub acquired: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoConfig {
    pub id: RepoId,
    pub name: String,
    pub mount_root: PathBuf,
    pub mount_path: PathBuf,
    pub remote_url: String,
    pub remote_url_redacted: String,
    pub branch: String,
    pub refresh_interval: Duration,
    pub git_dir: PathBuf,
    pub overlay_dir: PathBuf,
    pub blob_cache_dir: PathBuf,
    pub meta_db_path: PathBuf,
    pub overlay_db_path: PathBuf,
    pub enabled: bool,
    pub prepared_git_dir: bool,
    pub fetch_ref: String,
    pub prepare_state: String,
    pub prepare_error: String,
    pub required_commit: String,
    pub history_depth: isize,
    pub remote_refresh_disabled: bool,
    pub acquired_ref: String,
    pub acquired_commit: String,
    pub acquired_at: Option<SystemTime>,
    pub config_version: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepoRuntimeState {
    pub repo_id: RepoId,
    pub current_head_oid: String,
    pub current_head_ref: String,
    pub snapshot_generation: i64,
    pub last_fetch_at: Option<SystemTime>,
    pub last_fetch_result: String,
    pub ahead_count: isize,
    pub behind_count: isize,
    pub diverged: bool,
    pub hydrated_blob_count: i64,
    pub hydrated_blob_bytes: i64,
    pub dirty_overlay: bool,
    pub state: String,
    pub prepare_error: String,
    pub source_ref: String,
    pub required_commit: String,
    pub acquisition: String,
    pub remote_refresh_disabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeType {
    File,
    Dir,
    Symlink,
}
impl NodeType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Dir => "dir",
            Self::Symlink => "symlink",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizeState {
    Unknown,
    Known,
}
impl SizeState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Known => "known",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaseNode {
    pub repo_id: RepoId,
    pub path: RepoPath,
    pub node_type: NodeType,
    pub mode: u32,
    pub object_oid: String,
    pub size_state: SizeState,
    pub size_bytes: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayKind {
    Create,
    Modify,
    Delete,
    Rename,
    Mkdir,
    Symlink,
}
impl OverlayKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Modify => "modify",
            Self::Delete => "delete",
            Self::Rename => "rename",
            Self::Mkdir => "mkdir",
            Self::Symlink => "symlink",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverlayEntry {
    pub repo_id: RepoId,
    pub path: RepoPath,
    pub kind: OverlayKind,
    pub backing_path: PathBuf,
    pub mode: u32,
    pub size_bytes: i64,
    pub mtime_unix_ns: i64,
    pub ctime_unix_ns: i64,
    pub source_oid: String,
    pub source_mode: u32,
    /// Raw SQLite TEXT bytes: a rename target is a repository path, while a
    /// symlink target is arbitrary path bytes and must not be normalized.
    pub target_path: Vec<u8>,
}
impl OverlayEntry {
    pub fn is_deleted(&self) -> bool {
        self.kind == OverlayKind::Delete
    }
    pub fn node_type(&self) -> NodeType {
        match self.kind {
            OverlayKind::Mkdir => NodeType::Dir,
            OverlayKind::Symlink => NodeType::Symlink,
            _ => NodeType::File,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HydrationTask {
    pub repo_id: RepoId,
    pub path: RepoPath,
    pub object_oid: String,
    pub size_state: SizeState,
    pub size_bytes: i64,
    pub priority: isize,
    pub reason: String,
    pub enqueued_at: SystemTime,
}

pub fn validate_repo_name(name: &str) -> Result<(), Error> {
    if name.is_empty() {
        return Err(Error::new(ErrorKind::Other, "repo name must not be empty"));
    }
    if name.contains(['/', '\\']) || name.contains("..") {
        return Err(Error::new(
            ErrorKind::Other,
            format!("invalid repo name {name:?}: must not contain path separators or '..'"),
        ));
    }
    Ok(())
}

pub trait Registry: Send + Sync {
    fn add_repo(&self, ctx: &OpContext, cfg: RepoConfig) -> Result<(), Error>;
    fn remove_repo(&self, ctx: &OpContext, name: &str) -> Result<(), Error>;
    fn get_repo(&self, ctx: &OpContext, name: &str) -> Result<RepoConfig, Error>;
    fn list_repos(&self, ctx: &OpContext) -> Result<Vec<RepoConfig>, Error>;
}

pub trait GitStore: Send + Sync {
    fn clone_blobless(&self, ctx: &OpContext, cfg: &RepoConfig) -> Result<(), Error>;
    fn clone_blobless_noninteractive(&self, ctx: &OpContext, cfg: &RepoConfig)
    -> Result<(), Error>;
    fn prepare_source(
        &self,
        ctx: &OpContext,
        cfg: &RepoConfig,
        requirement: &SourceRequirement,
    ) -> Result<PreparedSource, Error>;
    fn fetch(&self, ctx: &OpContext, repo: &RepoConfig) -> Result<(), Error>;
    fn fetch_ref_noninteractive(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        ref_name: &str,
    ) -> Result<(), Error>;
    fn resolve_head(&self, ctx: &OpContext, repo: &RepoConfig) -> Result<(String, String), Error>;
    fn build_tree_index(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        head_oid: &str,
    ) -> Result<Vec<BaseNode>, Error>;
    fn blob_to_cache(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        object_oid: &str,
        dst_path: &Path,
    ) -> Result<i64, Error>;
    fn read_blob(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        object_oid: &str,
        max_bytes: i64,
    ) -> Result<Vec<u8>, Error>;
    fn compute_ahead_behind(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
    ) -> Result<(isize, isize, bool), Error>;
    fn commit_timestamp(&self, ctx: &OpContext, repo: &RepoConfig, oid: &str)
    -> Result<i64, Error>;
    fn read_tree_head(&self, ctx: &OpContext, repo: &RepoConfig) -> Result<(), Error>;
    fn prepare_fetched_branch(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        ref_name: &str,
    ) -> Result<(), Error>;
    fn validate_prepared_git_dir(&self, ctx: &OpContext, repo: &RepoConfig) -> Result<(), Error>;
    fn verify_blob(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        oid: &str,
        path: &Path,
    ) -> Result<bool, Error>;
}

pub trait SnapshotStore: Send + Sync {
    fn publish_generation(
        &self,
        ctx: &OpContext,
        head_oid: &str,
        ref_name: &str,
        nodes: &[BaseNode],
    ) -> Result<i64, Error>;
    fn get_node(&self, generation: i64, path: &RepoPath) -> Option<BaseNode>;
    fn lookup_node(
        &self,
        ctx: &OpContext,
        generation: i64,
        path: &RepoPath,
    ) -> Result<Option<BaseNode>, Error>;
    fn list_children(
        &self,
        generation: i64,
        parent_path: &RepoPath,
    ) -> Result<Vec<BaseNode>, Error>;
}

pub trait OverlayStore: Send + Sync {
    fn get(&self, path: &RepoPath) -> Option<OverlayEntry>;
    fn lookup(&self, ctx: &OpContext, path: &RepoPath) -> Result<Option<OverlayEntry>, Error>;
    fn ensure_copy_on_write(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        path: &RepoPath,
        base: &BaseNode,
    ) -> Result<OverlayEntry, Error>;
    fn ensure_copy_on_write_from(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        path: &RepoPath,
        base: &BaseNode,
        src: &File,
    ) -> Result<OverlayEntry, Error>;
    fn create_file(
        &self,
        ctx: &OpContext,
        path: &RepoPath,
        mode: u32,
    ) -> Result<OverlayEntry, Error>;
    fn create_symlink(
        &self,
        ctx: &OpContext,
        path: &RepoPath,
        target: &[u8],
    ) -> Result<OverlayEntry, Error>;
    fn write_file(
        &self,
        ctx: &OpContext,
        path: &RepoPath,
        offset: i64,
        data: &[u8],
    ) -> Result<usize, Error>;
    fn sync_file(&self, ctx: &OpContext, path: &RepoPath) -> Result<(), Error>;
    fn truncate(&self, ctx: &OpContext, path: &RepoPath, size: i64) -> Result<(), Error>;
    fn remove(&self, ctx: &OpContext, path: &RepoPath) -> Result<(), Error>;
    fn rename(
        &self,
        ctx: &OpContext,
        old_path: &RepoPath,
        new_path: &RepoPath,
    ) -> Result<(), Error>;
    fn rename_tree(
        &self,
        ctx: &OpContext,
        old_path: &RepoPath,
        new_path: &RepoPath,
        source_base_paths: &[RepoPath],
        destination_base_paths: &[RepoPath],
    ) -> Result<(), Error>;
    fn rename_and_mark_modified_from_base(
        &self,
        ctx: &OpContext,
        old_path: &RepoPath,
        new_path: &RepoPath,
        source_oid: &str,
        source_mode: u32,
    ) -> Result<(), Error>;
    fn mkdir(&self, ctx: &OpContext, path: &RepoPath, mode: u32) -> Result<(), Error>;
    fn set_mode(&self, ctx: &OpContext, path: &RepoPath, mode: u32) -> Result<(), Error>;
    fn set_mtime(&self, ctx: &OpContext, path: &RepoPath, time: SystemTime) -> Result<(), Error>;
    fn reconcile(
        &self,
        ctx: &OpContext,
        base_lookup: &dyn Fn(&RepoPath) -> Option<BaseNode>,
    ) -> Result<(), Error>;
    fn reconcile_checked(
        &self,
        ctx: &OpContext,
        base_lookup: &dyn Fn(&RepoPath) -> Result<Option<BaseNode>, Error>,
    ) -> Result<(), Error>;
    fn dirty_count(&self, ctx: &OpContext) -> Result<i64, Error>;
    fn list_by_prefix(
        &self,
        ctx: &OpContext,
        prefix: &RepoPath,
    ) -> Result<Vec<OverlayEntry>, Error>;
}

pub trait Hydrator: Send + Sync {
    fn enqueue(&self, task: HydrationTask);
    fn enqueue_batch(&self, tasks: Vec<HydrationTask>);
    fn ensure_hydrated(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        node: &BaseNode,
    ) -> Result<(PathBuf, i64), Error>;
    fn open_hydrated(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        node: &BaseNode,
    ) -> Result<(File, i64), Error>;
    fn read_blob(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        node: &BaseNode,
        max_bytes: i64,
    ) -> Result<Vec<u8>, Error>;
    fn queue_depth(&self, repo_id: &RepoId) -> isize;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canonical_paths_preserve_bytes() {
        assert_eq!(clean_path(b"").as_bytes(), b".");
        assert_eq!(clean_path(b"/").as_bytes(), b".");
        assert_eq!(clean_path(b"a/./b/../c").as_bytes(), b"a/c");
        assert_eq!(clean_path(b"/a//b/../c").as_bytes(), b"a/c");
        assert_eq!(clean_path(b"a/\xff/x").as_bytes(), b"a/\xff/x");
        assert_eq!(clean_path(b"../../a").as_bytes(), b"../../a");
    }
    #[test]
    fn source_record_behaviors_and_validation_are_canonical() {
        let entry = |kind| OverlayEntry {
            repo_id: RepoId("r".into()),
            path: clean_path(b"x"),
            kind,
            backing_path: PathBuf::new(),
            mode: 0,
            size_bytes: 0,
            mtime_unix_ns: 0,
            ctime_unix_ns: 0,
            source_oid: String::new(),
            source_mode: 0,
            target_path: b".".to_vec(),
        };
        assert!(entry(OverlayKind::Delete).is_deleted());
        assert!(!entry(OverlayKind::Rename).is_deleted());
        assert_eq!(entry(OverlayKind::Mkdir).node_type(), NodeType::Dir);
        assert_eq!(entry(OverlayKind::Symlink).node_type(), NodeType::Symlink);
        assert_eq!(entry(OverlayKind::Modify).node_type(), NodeType::File);
        let symlink_target = vec![b'.', b'.', b'/', 0xff];
        let symlink = OverlayEntry {
            target_path: symlink_target.clone(),
            ..entry(OverlayKind::Symlink)
        };
        assert_eq!(symlink.target_path, symlink_target);
        assert!(validate_repo_name("safe-name").is_ok());
        for invalid in ["", "a/b", "a\\b", "..", "a..b"] {
            assert!(validate_repo_name(invalid).is_err(), "{invalid:?}");
        }
    }
    #[test]
    fn canonical_traits_are_object_safe() {
        fn accept_registry(_: &dyn Registry) {}
        fn accept_git(_: &dyn GitStore) {}
        fn accept_snapshot(_: &dyn SnapshotStore) {}
        fn accept_overlay(_: &dyn OverlayStore) {}
        fn accept_hydrator(_: &dyn Hydrator) {}
        let _ = (
            accept_registry,
            accept_git,
            accept_snapshot,
            accept_overlay,
            accept_hydrator,
        );
    }

    #[test]
    fn checked_lookup_distinguishes_missing_from_sqlite_failure() {
        fn lookup_result(
            result: Result<Option<BaseNode>, Error>,
        ) -> Result<Option<BaseNode>, Error> {
            result
        }
        assert!(matches!(lookup_result(Ok(None)), Ok(None)));
        let failure = lookup_result(Err(Error::sqlite("database unavailable"))).unwrap_err();
        assert_eq!(failure.kind(), &ErrorKind::Sqlite);
    }
}
