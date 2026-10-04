use super::merged::{self, ReaddirEntry, ResolvedNode, Resolver};
use crate::{
    hydrator,
    model::{
        self, Error, HydrationTask, Hydrator, OpContext, OverlayKind, OverlayStore, RepoConfig,
        RepoPath,
    },
};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    sync::Arc,
    time::SystemTime,
};

const MAX_PREFETCH_TASKS_PER_DIR: usize = 256;

pub struct Engine {
    pub(crate) resolver: Arc<Resolver>,
    repo: RepoConfig,
    overlay: Arc<dyn OverlayStore>,
    hydrator: Arc<dyn Hydrator>,
}
impl Engine {
    pub fn new(
        resolver: Arc<Resolver>,
        repo: RepoConfig,
        overlay: Arc<dyn OverlayStore>,
        hydrator: Arc<dyn Hydrator>,
    ) -> Self {
        Self {
            resolver,
            repo,
            overlay,
            hydrator,
        }
    }
    fn promote(&self, ctx: &OpContext, path: &RepoPath) -> Result<(), Error> {
        if self.overlay.lookup(ctx, path)?.is_some() {
            return Ok(());
        }
        match self.resolver.resolve_path_unlocked(ctx, path.as_bytes())? {
            ResolvedNode::Overlay(_) => Ok(()),
            ResolvedNode::Base(node) if !node.object_oid.is_empty() => {
                let (file, _) = self.hydrator.open_hydrated(ctx, &self.repo, &node)?;
                let result = self
                    .overlay
                    .ensure_copy_on_write_from(ctx, &self.repo, path, &node, &file);
                drop(file);
                result.map(|_| ())
            }
            ResolvedNode::Base(node) => self
                .overlay
                .ensure_copy_on_write(ctx, &self.repo, path, &node)
                .map(|_| ()),
        }
    }
    pub fn read(
        &self,
        ctx: &OpContext,
        path: &[u8],
        offset: i64,
        size: usize,
    ) -> Result<Vec<u8>, Error> {
        let _guard = self
            .resolver
            .transition
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let path = model::clean_path(path);
        if let Some(entry) = self.overlay.lookup(ctx, &path)? {
            if entry.kind == OverlayKind::Delete {
                return Err(merged::not_found());
            }
            return read_chunk(&entry.backing_path, offset, size);
        }
        let node = self.resolver.resolve_path_unlocked(ctx, path.as_bytes())?;
        match node {
            ResolvedNode::Base(base) => {
                let (mut file, _) = self.hydrator.open_hydrated(ctx, &self.repo, &base)?;
                read_chunk_from(&mut file, offset, size)
            }
            ResolvedNode::Overlay(entry) => read_chunk(&entry.backing_path, offset, size),
        }
    }
    pub fn base_cache_file(
        &self,
        ctx: &OpContext,
        path: &[u8],
    ) -> Result<(Option<File>, i64), Error> {
        let _guard = self
            .resolver
            .transition
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let path = model::clean_path(path);
        if let Some(entry) = self.overlay.lookup(ctx, &path)? {
            if entry.kind == OverlayKind::Delete {
                return Err(merged::not_found());
            }
            return Ok((None, self.resolver.generation()));
        }
        let generation = self.resolver.generation();
        let Some(node) = self.resolver.snapshot.lookup_node(ctx, generation, &path)? else {
            return Err(merged::not_found());
        };
        let (file, _) = self.hydrator.open_hydrated(ctx, &self.repo, &node)?;
        Ok((Some(file), generation))
    }
    /// Pin writable overlay storage before its directory entry is replaced.
    /// Promoting first keeps detached writes away from the immutable blob cache.
    #[cfg(unix)]
    pub(crate) fn pin_overlay_file(&self, ctx: &OpContext, path: &[u8]) -> Result<File, Error> {
        let _guard = self
            .resolver
            .transition
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let path = model::clean_path(path);
        self.promote(ctx, &path)?;
        let entry = self
            .overlay
            .lookup(ctx, &path)?
            .ok_or_else(merged::not_found)?;
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&entry.backing_path)
            .or_else(|error| {
                if error.kind() == std::io::ErrorKind::PermissionDenied {
                    File::open(&entry.backing_path)
                } else {
                    Err(error)
                }
            })
            .map_err(Error::filesystem)
    }
    #[cfg(unix)]
    pub(crate) fn open_handle_file(
        &self,
        ctx: &OpContext,
        path: &[u8],
        flags: i32,
    ) -> Result<(Option<File>, i64), Error> {
        let guard = self
            .resolver
            .transition
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let path = model::clean_path(path);
        let access = flags & libc::O_ACCMODE;
        if let Some(entry) = self.overlay.lookup(ctx, &path)? {
            if entry.is_deleted() {
                return Err(merged::not_found());
            }
            let file = std::fs::OpenOptions::new()
                .read(access != libc::O_WRONLY)
                .write(access != libc::O_RDONLY)
                .open(entry.backing_path)
                .map_err(Error::filesystem)?;
            return Ok((Some(file), -1));
        }
        drop(guard);
        self.base_cache_file(ctx, path.as_bytes())
    }
    #[cfg(unix)]
    pub(crate) fn hydrator_read_blob(
        &self,
        ctx: &OpContext,
        node: &model::BaseNode,
        limit: i64,
    ) -> Result<Vec<u8>, Error> {
        self.hydrator.read_blob(ctx, &self.repo, node, limit)
    }
    pub fn write(
        &self,
        ctx: &OpContext,
        path: &[u8],
        offset: i64,
        bytes: &[u8],
    ) -> Result<usize, Error> {
        let _guard = self
            .resolver
            .transition
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let path = model::clean_path(path);
        if let Err(error) = self.promote(ctx, &path) {
            if !merged::is_not_found(&error) {
                return Err(error);
            }
            self.overlay.create_file(ctx, &path, 0o644)?;
        }
        self.overlay.write_file(ctx, &path, offset, bytes)
    }
    pub fn sync(&self, ctx: &OpContext, path: &[u8]) -> Result<(), Error> {
        self.overlay.sync_file(ctx, &model::clean_path(path))
    }
    pub fn create(&self, ctx: &OpContext, path: &[u8], mode: u32) -> Result<(), Error> {
        let _guard = self
            .resolver
            .transition
            .read()
            .unwrap_or_else(|p| p.into_inner());
        self.overlay
            .create_file(ctx, &model::clean_path(path), mode)
            .map(|_| ())
    }
    pub fn symlink(&self, ctx: &OpContext, path: &[u8], target: &[u8]) -> Result<(), Error> {
        let _guard = self
            .resolver
            .transition
            .read()
            .unwrap_or_else(|p| p.into_inner());
        self.overlay
            .create_symlink(ctx, &model::clean_path(path), target)
            .map(|_| ())
    }
    pub fn unlink(&self, ctx: &OpContext, path: &[u8]) -> Result<(), Error> {
        let _guard = self
            .resolver
            .transition
            .read()
            .unwrap_or_else(|p| p.into_inner());
        self.overlay.remove(ctx, &model::clean_path(path))
    }
    pub fn rename(&self, ctx: &OpContext, from: &[u8], to: &[u8]) -> Result<(), Error> {
        let _guard = self
            .resolver
            .transition
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let from = model::clean_path(from);
        let to = model::clean_path(to);
        if from == to {
            return self
                .resolver
                .resolve_path_unlocked(ctx, from.as_bytes())
                .map(|_| ());
        }
        let source = self.resolver.resolve_path_unlocked(ctx, from.as_bytes())?;
        let is_dir = node_type(&source) == model::NodeType::Dir;
        if is_dir {
            return self.rename_directory(ctx, &from, &to);
        }
        if let ResolvedNode::Overlay(entry) = &source {
            if let Some(ResolvedNode::Base(dest)) = self
                .resolver
                .snapshot
                .lookup_node(ctx, self.resolver.generation(), &to)?
                .map(ResolvedNode::Base)
            {
                if dest.node_type == model::NodeType::Dir {
                    return Err(invalid());
                }
                if matches!(entry.kind, OverlayKind::Create | OverlayKind::Symlink) {
                    return self.overlay.rename_and_mark_modified_from_base(
                        ctx,
                        &from,
                        &to,
                        &dest.object_oid,
                        dest.mode,
                    );
                }
            }
            return self.overlay.rename(ctx, &from, &to);
        }
        if let Some(dest) =
            self.resolver
                .snapshot
                .lookup_node(ctx, self.resolver.generation(), &to)?
        {
            if dest.node_type == model::NodeType::Dir {
                return Err(invalid());
            }
        }
        self.promote(ctx, &from)?;
        self.overlay.rename(ctx, &from, &to)
    }
    fn rename_directory(
        &self,
        ctx: &OpContext,
        from: &RepoPath,
        to: &RepoPath,
    ) -> Result<(), Error> {
        if from.as_bytes() == b"."
            || to.as_bytes() == b"."
            || (to.as_bytes().starts_with(from.as_bytes())
                && to.as_bytes().get(from.as_bytes().len()) == Some(&b'/'))
        {
            return Err(invalid());
        }
        if let Ok(node) = self.resolver.resolve_path_unlocked(ctx, to.as_bytes()) {
            if node_type(&node) != model::NodeType::Dir {
                return Err(invalid());
            }
            if !self
                .resolver
                .readdir_typed_at_unlocked(ctx, to.as_bytes(), self.resolver.generation())?
                .is_empty()
            {
                return Err(Error::filesystem(std::io::Error::from(
                    std::io::ErrorKind::DirectoryNotEmpty,
                )));
            }
        }
        let source_base = self.snapshot_tree_paths(ctx, from)?;
        let destination_base = self.snapshot_tree_paths(ctx, to)?;
        let visible = self.merged_tree(ctx, from)?;
        for (_path, node) in &visible {
            if let ResolvedNode::Base(base) = node {
                if base.node_type == model::NodeType::File && !base.object_oid.is_empty() {
                    self.hydrator.ensure_hydrated(ctx, &self.repo, base)?;
                }
            }
        }
        for (path, node) in &visible {
            if let ResolvedNode::Base(base) = node {
                if base.node_type == model::NodeType::Dir {
                    self.overlay.mkdir(ctx, path, base.mode)?;
                } else {
                    self.promote(ctx, path)?;
                }
            }
        }
        self.overlay
            .rename_tree(ctx, from, to, &source_base, &destination_base)
    }
    fn snapshot_tree_paths(
        &self,
        ctx: &OpContext,
        root: &RepoPath,
    ) -> Result<Vec<RepoPath>, Error> {
        let generation = self.resolver.generation();
        let Some(root_node) = self.resolver.snapshot.lookup_node(ctx, generation, root)? else {
            return Ok(Vec::new());
        };
        let mut output = vec![root_node.path.clone()];
        let mut stack = vec![root_node];
        while let Some(node) = stack.pop() {
            if node.node_type == model::NodeType::Dir {
                for child in self
                    .resolver
                    .snapshot
                    .list_children(generation, &node.path)?
                {
                    output.push(child.path.clone());
                    stack.push(child);
                }
            }
        }
        Ok(output)
    }
    fn merged_tree(
        &self,
        ctx: &OpContext,
        root: &RepoPath,
    ) -> Result<Vec<(RepoPath, ResolvedNode)>, Error> {
        let mut output = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(path) = stack.pop() {
            let node = self.resolver.resolve_path_unlocked(ctx, path.as_bytes())?;
            if node_type(&node) == model::NodeType::Dir {
                for child in self
                    .resolver
                    .readdir_typed_at_unlocked(ctx, path.as_bytes(), self.resolver.generation())?
                    .into_iter()
                    .rev()
                {
                    let mut bytes = path.as_bytes().to_vec();
                    if bytes != b"." {
                        bytes.push(b'/');
                    } else {
                        bytes.clear();
                    }
                    bytes.extend(child.name);
                    stack.push(model::clean_path(&bytes));
                }
            }
            output.push((path, node));
        }
        Ok(output)
    }
    pub fn mkdir(&self, ctx: &OpContext, path: &[u8], mode: u32) -> Result<(), Error> {
        let _guard = self
            .resolver
            .transition
            .read()
            .unwrap_or_else(|p| p.into_inner());
        self.overlay.mkdir(ctx, &model::clean_path(path), mode)
    }
    pub fn rmdir(&self, ctx: &OpContext, path: &[u8]) -> Result<(), Error> {
        let _guard = self
            .resolver
            .transition
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let path = model::clean_path(path);
        if !self
            .resolver
            .readdir_typed_at_unlocked(ctx, path.as_bytes(), self.resolver.generation())?
            .is_empty()
        {
            return Err(Error::filesystem(std::io::Error::from(
                std::io::ErrorKind::DirectoryNotEmpty,
            )));
        }
        self.overlay.remove(ctx, &path)
    }
    pub fn set_mtime(&self, ctx: &OpContext, path: &[u8], time: SystemTime) -> Result<(), Error> {
        self.promote_metadata(ctx, path)?;
        self.overlay.set_mtime(ctx, &model::clean_path(path), time)
    }
    pub fn set_mode(&self, ctx: &OpContext, path: &[u8], mode: u32) -> Result<(), Error> {
        self.promote_metadata(ctx, path)?;
        self.overlay.set_mode(ctx, &model::clean_path(path), mode)
    }
    fn promote_metadata(&self, ctx: &OpContext, path: &[u8]) -> Result<(), Error> {
        let _guard = self
            .resolver
            .transition
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let path = model::clean_path(path);
        if path.as_bytes() == b"." {
            return Err(invalid());
        }
        if self.overlay.lookup(ctx, &path)?.is_none() {
            match self.resolver.resolve_path_unlocked(ctx, path.as_bytes())? {
                ResolvedNode::Base(node) => match node.node_type {
                    model::NodeType::Dir => self.overlay.mkdir(ctx, &path, node.mode)?,
                    model::NodeType::File => self.promote(ctx, &path)?,
                    _ => return Err(invalid()),
                },
                ResolvedNode::Overlay(_) => (),
            }
        }
        Ok(())
    }
    pub fn truncate(&self, ctx: &OpContext, path: &[u8], size: i64) -> Result<(), Error> {
        let _guard = self
            .resolver
            .transition
            .read()
            .unwrap_or_else(|p| p.into_inner());
        let path = model::clean_path(path);
        self.promote(ctx, &path)?;
        self.overlay.truncate(ctx, &path, size)
    }
    pub fn prefetch_dir(&self, dir: &[u8], entries: &[ReaddirEntry]) {
        let dir = model::clean_path(dir);
        let mut tasks: Vec<HydrationTask> = entries
            .iter()
            .filter(|e| e.node_type == model::NodeType::File && !e.object_oid.is_empty())
            .map(|e| {
                let mut p = dir.as_bytes().to_vec();
                if p != b"." {
                    p.push(b'/')
                } else {
                    p.clear()
                }
                p.extend_from_slice(&e.name);
                let path = model::clean_path(&p);
                HydrationTask {
                    repo_id: self.repo.id.clone(),
                    path: path.clone(),
                    object_oid: e.object_oid.clone(),
                    size_state: e.size_state,
                    size_bytes: e.size_bytes,
                    priority: hydrator::classify_priority(&path),
                    reason: "prefetch".into(),
                    enqueued_at: SystemTime::now(),
                }
            })
            .collect();
        if tasks.len() > MAX_PREFETCH_TASKS_PER_DIR {
            tasks.sort_by(|a, b| {
                b.priority
                    .cmp(&a.priority)
                    .then_with(|| a.path.cmp(&b.path))
            });
            tasks.truncate(MAX_PREFETCH_TASKS_PER_DIR);
        }
        self.hydrator.enqueue_batch(tasks)
    }
}
fn node_type(node: &ResolvedNode) -> model::NodeType {
    match node {
        ResolvedNode::Base(n) => n.node_type,
        ResolvedNode::Overlay(n) => n.node_type(),
    }
}
fn invalid() -> Error {
    Error::filesystem(std::io::Error::from(std::io::ErrorKind::InvalidInput))
}
fn read_chunk(path: &std::path::Path, offset: i64, size: usize) -> Result<Vec<u8>, Error> {
    let mut file = File::open(path).map_err(Error::filesystem)?;
    read_chunk_from(&mut file, offset, size)
}
fn read_chunk_from(file: &mut File, offset: i64, size: usize) -> Result<Vec<u8>, Error> {
    file.seek(SeekFrom::Start(offset.max(0) as u64))
        .map_err(Error::filesystem)?;
    let mut bytes = vec![0; size];
    let count = file.read(&mut bytes).map_err(Error::filesystem)?;
    bytes.truncate(count);
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_chunk_handles_binary_and_eof() {
        let mut f = tempfile::tempfile().unwrap();
        use std::io::Write;
        f.write_all(b"a\0\xff").unwrap();
        assert_eq!(read_chunk_from(&mut f, 1, 20).unwrap(), b"\0\xff");
    }
}
