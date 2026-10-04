use crate::model::{
    self, BaseNode, Error, ErrorKind, OpContext, OverlayEntry, OverlayKind, OverlayStore, RepoPath,
    SnapshotStore,
};
use std::{
    collections::BTreeMap,
    sync::{
        RwLock,
        atomic::{AtomicI64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedNode {
    Base(BaseNode),
    Overlay(OverlayEntry),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReaddirEntry {
    pub name: Vec<u8>,
    pub node_type: model::NodeType,
    pub mode: u32,
    pub object_oid: String,
    pub size_state: model::SizeState,
    pub size_bytes: i64,
    pub from_overlay: bool,
    pub mtime_unix_ns: i64,
    pub ctime_unix_ns: i64,
}

pub struct Resolver {
    pub(crate) snapshot: std::sync::Arc<dyn SnapshotStore>,
    pub(crate) overlay: std::sync::Arc<dyn OverlayStore>,
    generation: AtomicI64,
    commit_time: AtomicI64,
    pub(crate) transition: RwLock<()>,
}

impl Resolver {
    pub fn new(
        snapshot: std::sync::Arc<dyn SnapshotStore>,
        overlay: std::sync::Arc<dyn OverlayStore>,
        generation: i64,
        commit_time: i64,
    ) -> Self {
        Self {
            snapshot,
            overlay,
            generation: AtomicI64::new(generation),
            commit_time: AtomicI64::new(commit_time),
            transition: RwLock::new(()),
        }
    }
    pub fn set_generation(&self, value: i64) {
        self.generation.store(value, Ordering::Release);
    }
    pub fn generation(&self) -> i64 {
        self.generation.load(Ordering::Acquire)
    }
    pub fn set_commit_time(&self, value: i64) {
        self.commit_time.store(value, Ordering::Release);
    }
    pub fn commit_time(&self) -> i64 {
        self.commit_time.load(Ordering::Acquire)
    }
    pub fn transition<T>(&self, action: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
        let _guard = self.transition.write().unwrap_or_else(|p| p.into_inner());
        action()
    }
    pub fn resolve_path(&self, ctx: &OpContext, path: &[u8]) -> Result<ResolvedNode, Error> {
        let _guard = self.transition.read().unwrap_or_else(|p| p.into_inner());
        self.resolve_path_unlocked(ctx, path)
    }
    pub fn resolve_path_state(
        &self,
        ctx: &OpContext,
        path: &[u8],
    ) -> Result<(ResolvedNode, i64, i64), Error> {
        let _guard = self.transition.read().unwrap_or_else(|p| p.into_inner());
        let node = self.resolve_path_unlocked(ctx, path)?;
        Ok((node, self.generation(), self.commit_time()))
    }
    pub(crate) fn resolve_path_unlocked(
        &self,
        ctx: &OpContext,
        path: &[u8],
    ) -> Result<ResolvedNode, Error> {
        ctx.check()?;
        let path = model::clean_path(path);
        if let Some(entry) = self.overlay.lookup(ctx, &path)? {
            if entry.kind == OverlayKind::Delete {
                return Err(not_found());
            }
            return Ok(ResolvedNode::Overlay(entry));
        }
        self.snapshot
            .lookup_node(ctx, self.generation(), &path)?
            .map(ResolvedNode::Base)
            .ok_or_else(not_found)
    }
    pub fn lookup(
        &self,
        ctx: &OpContext,
        parent: &[u8],
        name: &[u8],
    ) -> Result<ResolvedNode, Error> {
        let mut path = if parent.is_empty() {
            b".".to_vec()
        } else {
            parent.to_vec()
        };
        if path != b"." && !path.ends_with(b"/") {
            path.push(b'/');
        }
        path.extend_from_slice(name);
        self.resolve_path(ctx, &path)
    }
    pub fn getattr(
        &self,
        ctx: &OpContext,
        path: &[u8],
    ) -> Result<(u32, i64, model::NodeType, SystemTime, SystemTime), Error> {
        let _guard = self.transition.read().unwrap_or_else(|p| p.into_inner());
        match self.resolve_path_unlocked(ctx, path)? {
            ResolvedNode::Overlay(entry) => Ok((
                entry.mode,
                entry.size_bytes,
                entry.node_type(),
                nanos(entry.mtime_unix_ns),
                nanos(entry.ctime_unix_ns),
            )),
            ResolvedNode::Base(node) => {
                let mode = normalize_mode(node.mode, node.node_type);
                let seconds = if self.commit_time() != 0 {
                    self.commit_time()
                } else {
                    self.generation()
                };
                let time = UNIX_EPOCH + std::time::Duration::from_secs(seconds.max(0) as u64);
                Ok((mode, node.size_bytes, node.node_type, time, time))
            }
        }
    }
    pub fn readdir(&self, ctx: &OpContext, path: &[u8]) -> Result<Vec<Vec<u8>>, Error> {
        Ok(self
            .readdir_typed(ctx, path)?
            .into_iter()
            .map(|entry| entry.name)
            .collect())
    }
    pub fn readdir_typed(&self, ctx: &OpContext, path: &[u8]) -> Result<Vec<ReaddirEntry>, Error> {
        let _guard = self.transition.read().unwrap_or_else(|p| p.into_inner());
        self.readdir_typed_at_unlocked(ctx, path, self.generation())
    }
    pub fn readdir_snapshot(
        &self,
        ctx: &OpContext,
        path: &[u8],
    ) -> Result<(Vec<ReaddirEntry>, i64, i64), Error> {
        let _guard = self.transition.read().unwrap_or_else(|p| p.into_inner());
        let generation = self.generation();
        let entries = self.readdir_typed_at_unlocked(ctx, path, generation)?;
        Ok((entries, generation, self.commit_time()))
    }
    pub fn readdir_typed_at(
        &self,
        ctx: &OpContext,
        path: &[u8],
        generation: i64,
    ) -> Result<Vec<ReaddirEntry>, Error> {
        let _guard = self.transition.read().unwrap_or_else(|p| p.into_inner());
        self.readdir_typed_at_unlocked(ctx, path, generation)
    }
    pub(crate) fn readdir_typed_at_unlocked(
        &self,
        ctx: &OpContext,
        path: &[u8],
        generation: i64,
    ) -> Result<Vec<ReaddirEntry>, Error> {
        ctx.check()?;
        let path = model::clean_path(path);
        let mut entries: BTreeMap<Vec<u8>, ReaddirEntry> = BTreeMap::new();
        match self.snapshot.list_children(generation, &path) {
            Ok(children) => {
                for child in children {
                    if let Some(name) = basename(child.path.as_bytes()) {
                        entries.insert(
                            name.to_vec(),
                            ReaddirEntry {
                                name: name.to_vec(),
                                node_type: child.node_type,
                                mode: child.mode,
                                object_oid: child.object_oid,
                                size_state: child.size_state,
                                size_bytes: child.size_bytes,
                                from_overlay: false,
                                mtime_unix_ns: 0,
                                ctime_unix_ns: 0,
                            },
                        );
                    }
                }
            }
            Err(error) if is_not_found(&error) => {}
            Err(error) => return Err(error),
        }
        for entry in self.overlay.list_by_prefix(ctx, &path)? {
            if entry.path == path {
                continue;
            }
            let Some(name) = child_name(path.as_bytes(), entry.path.as_bytes()) else {
                continue;
            };
            let child_path = joined(&path, name);
            if entry.kind == OverlayKind::Delete && entry.path == child_path {
                entries.remove(name);
                continue;
            }
            let visible = self.overlay.lookup(ctx, &child_path)?;
            if visible
                .as_ref()
                .is_some_and(|item| item.kind == OverlayKind::Delete)
            {
                continue;
            }
            if let Some(overlay) = visible {
                entries.insert(name.to_vec(), overlay_entry(name, overlay));
            } else {
                entries
                    .entry(name.to_vec())
                    .or_insert_with(|| ReaddirEntry {
                        name: name.to_vec(),
                        node_type: model::NodeType::Dir,
                        mode: 0o755,
                        object_oid: String::new(),
                        size_state: model::SizeState::Known,
                        size_bytes: 0,
                        from_overlay: false,
                        mtime_unix_ns: 0,
                        ctime_unix_ns: 0,
                    });
            }
        }
        Ok(entries.into_values().collect())
    }
}

fn overlay_entry(name: &[u8], entry: OverlayEntry) -> ReaddirEntry {
    ReaddirEntry {
        name: name.to_vec(),
        node_type: entry.node_type(),
        mode: entry.mode,
        object_oid: entry.source_oid,
        size_state: model::SizeState::Known,
        size_bytes: entry.size_bytes,
        from_overlay: true,
        mtime_unix_ns: entry.mtime_unix_ns,
        ctime_unix_ns: entry.ctime_unix_ns,
    }
}
fn basename(path: &[u8]) -> Option<&[u8]> {
    let name = path.rsplit(|b| *b == b'/').next()?;
    if name.is_empty() || name == b"." {
        None
    } else {
        Some(name)
    }
}
fn child_name<'a>(parent: &[u8], entry: &'a [u8]) -> Option<&'a [u8]> {
    let rest = if parent == b"." {
        entry
    } else {
        entry.strip_prefix(parent)?.strip_prefix(b"/")?
    };
    if rest.is_empty() {
        None
    } else {
        Some(rest.split(|b| *b == b'/').next().unwrap_or(rest))
    }
}
fn joined(parent: &RepoPath, child: &[u8]) -> RepoPath {
    let mut bytes = parent.as_bytes().to_vec();
    if bytes != b"." {
        bytes.push(b'/');
    } else {
        bytes.clear();
    }
    bytes.extend_from_slice(child);
    model::clean_path(&bytes)
}
fn normalize_mode(mode: u32, kind: model::NodeType) -> u32 {
    if mode & 0o777 != 0 {
        return mode;
    }
    match kind {
        model::NodeType::Dir => 0o755,
        model::NodeType::File | model::NodeType::Symlink => 0o644,
    }
}
fn nanos(value: i64) -> SystemTime {
    UNIX_EPOCH
        .checked_add(std::time::Duration::from_nanos(value.max(0) as u64))
        .unwrap_or(UNIX_EPOCH)
}
pub(crate) fn not_found() -> Error {
    Error::filesystem(std::io::Error::from(std::io::ErrorKind::NotFound))
}
pub(crate) fn is_not_found(error: &Error) -> bool {
    matches!(error.kind(), ErrorKind::Filesystem { errno: Some(code) } if *code == 2)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn child_name_checks_component_boundary_and_root() {
        assert_eq!(child_name(b"a", b"a/b/c"), Some(b"b".as_slice()));
        assert_eq!(child_name(b"a", b"ab/c"), None);
        assert_eq!(child_name(b".", b"child/sub"), Some(b"child".as_slice()));
        assert_eq!(child_name(b"a", b"a"), None);
    }
    #[test]
    fn normalize_mode_defaults_only_empty_permission_bits() {
        assert_eq!(normalize_mode(0o040000, model::NodeType::Dir), 0o755);
        assert_eq!(normalize_mode(0o100000, model::NodeType::File), 0o644);
        assert_eq!(normalize_mode(0o100755, model::NodeType::File), 0o100755);
        assert_eq!(normalize_mode(0o100000, model::NodeType::Dir), 0o755);
    }
    #[test]
    fn child_paths_keep_invalid_utf8_bytes() {
        let path = joined(&model::clean_path(b"."), b"x\xff");
        assert_eq!(path.as_bytes(), b"x\xff");
    }
}
