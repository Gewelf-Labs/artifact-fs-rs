use super::{Engine, ReadyGate, Resolver, merged::ResolvedNode};
use crate::model::{self, Error, ErrorKind, OpContext, RepoConfig};
use fuser::{
    BackgroundSession, Config, FileAttr, FileType, Filesystem, MountOption, ReplyAttr, ReplyCreate,
    ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite, Request,
    TimeOrNow,
};
use std::os::unix::{
    ffi::OsStrExt,
    fs::{FileExt, MetadataExt, PermissionsExt},
};
use std::{
    collections::HashMap,
    ffi::OsStr,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::{Arc, Mutex, RwLock},
    time::{Duration, SystemTime},
};

const ROOT: fuser::INodeNo = fuser::INodeNo(1);
const ATTR_TTL: Duration = Duration::from_secs(1);

#[derive(Clone)]
struct Inode {
    path: model::RepoPath,
    kind: model::NodeType,
    mode: u32,
    generation: i64,
    lookup_refs: u64,
    detached: Option<Arc<std::fs::File>>,
    unlinked_attr: Option<FileAttr>,
}
impl Inode {
    fn is_detached(&self) -> bool {
        self.unlinked_attr.is_some()
    }
}
struct DetachedInode {
    ino: fuser::INodeNo,
    attributes: FileAttr,
    pinned: Option<Arc<std::fs::File>>,
}
struct OpenFile {
    ino: fuser::INodeNo,
    path: model::RepoPath,
    pinned: Option<std::fs::File>,
    generation: i64,
    synthetic: Option<Vec<u8>>,
}

/// Kernel-facing filesystem implementation. Domain resolution and mutations remain in sibling modules.
pub struct ArtifactFuse {
    repo: RepoConfig,
    resolver: Arc<Resolver>,
    engine: Arc<Engine>,
    gate: Arc<ReadyGate>,
    inodes: Mutex<HashMap<fuser::INodeNo, Inode>>,
    paths: Mutex<HashMap<model::RepoPath, fuser::INodeNo>>,
    handles: Mutex<HashMap<u64, OpenFile>>,
    next_inode: Mutex<u64>,
    next_handle: Mutex<u64>,
    // Namespace replacement must not race with handle acquisition or path-based I/O.
    handle_ops: RwLock<()>,
    #[cfg(all(test, target_os = "linux"))]
    release_count: Arc<std::sync::atomic::AtomicUsize>,
}
impl ArtifactFuse {
    pub fn new(
        repo: RepoConfig,
        resolver: Arc<Resolver>,
        engine: Arc<Engine>,
        gate: Arc<ReadyGate>,
    ) -> Self {
        let root = model::clean_path(b".");
        Self {
            repo,
            resolver,
            engine,
            gate,
            inodes: Mutex::new(HashMap::from([(
                ROOT,
                Inode {
                    path: root.clone(),
                    kind: model::NodeType::Dir,
                    mode: 0o755,
                    generation: 0,
                    lookup_refs: 0,
                    detached: None,
                    unlinked_attr: None,
                },
            )])),
            paths: Mutex::new(HashMap::from([(root, ROOT)])),
            handles: Mutex::new(HashMap::new()),
            next_inode: Mutex::new(2),
            next_handle: Mutex::new(1),
            handle_ops: RwLock::new(()),
            #[cfg(all(test, target_os = "linux"))]
            release_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }
    fn ready(&self, bypass: bool) -> Result<(), fuser::Errno> {
        if bypass {
            return Ok(());
        }
        self.gate
            .wait(&OpContext::background())
            .map_err(|_| fuser::Errno::EIO)
    }
    fn inode(&self, id: fuser::INodeNo) -> Result<Inode, fuser::Errno> {
        self.inodes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&id)
            .cloned()
            .ok_or(fuser::Errno::ESTALE)
    }
    fn path_child(
        &self,
        parent: fuser::INodeNo,
        name: &OsStr,
    ) -> Result<model::RepoPath, fuser::Errno> {
        let inode = self.inode(parent)?;
        if inode.is_detached() {
            return Err(fuser::Errno::ENOENT);
        }
        let mut bytes = inode.path.as_bytes().to_vec();
        if bytes != b"." {
            bytes.push(b'/')
        } else {
            bytes.clear()
        }
        bytes.extend_from_slice(name.as_bytes());
        Ok(model::clean_path(&bytes))
    }
    fn alloc(
        &self,
        path: model::RepoPath,
        kind: model::NodeType,
        mode: u32,
        generation: i64,
    ) -> fuser::INodeNo {
        if let Some(id) = self
            .paths
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&path)
            .copied()
        {
            return id;
        }
        let mut next = self.next_inode.lock().unwrap_or_else(|p| p.into_inner());
        let id = fuser::INodeNo(*next);
        *next = next.saturating_add(1);
        self.inodes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                id,
                Inode {
                    path: path.clone(),
                    kind,
                    mode,
                    generation,
                    lookup_refs: 0,
                    detached: None,
                    unlinked_attr: None,
                },
            );
        self.paths
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(path, id);
        id
    }
    fn remember_inode(&self, ino: fuser::INodeNo) {
        if let Some(inode) = self
            .inodes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get_mut(&ino)
        {
            inode.lookup_refs = inode.lookup_refs.saturating_add(1);
        }
    }
    fn forget_inode(&self, ino: fuser::INodeNo, count: u64) {
        let handles = self.handles.lock().unwrap_or_else(|p| p.into_inner());
        let mut inodes = self.inodes.lock().unwrap_or_else(|p| p.into_inner());
        forget_inode_state(&mut inodes, &handles, ino, count);
    }
    fn pin_base_handles(&self, ino: fuser::INodeNo, path: &[u8]) -> Result<(), fuser::Errno> {
        let mut handles = self.handles.lock().unwrap_or_else(|p| p.into_inner());
        if !handles
            .values()
            .any(|handle| handle.ino == ino && handle.generation >= 0)
        {
            return Ok(());
        }
        let file = self
            .engine
            .pin_overlay_file(&OpContext::background(), path)
            .map_err(map_error)?;
        for handle in handles
            .values_mut()
            .filter(|handle| handle.ino == ino && handle.generation >= 0)
        {
            handle.pinned = Some(file.try_clone().map_err(fuser::Errno::from)?);
            handle.generation = -1;
        }
        Ok(())
    }
    fn pin_destination(&self, path: &[u8]) -> Result<Option<DetachedInode>, fuser::Errno> {
        let ino = self
            .paths
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&model::clean_path(path))
            .copied();
        let Some(ino) = ino else { return Ok(None) };
        let mut attributes = match self.attrs(ino) {
            Ok(attributes) => attributes,
            Err(fuser::Errno::ENOENT) => return Ok(None),
            Err(error) => return Err(error),
        };
        attributes.nlink = 0;
        let mut handles = self.handles.lock().unwrap_or_else(|p| p.into_inner());
        let mut pinned = None;
        if attributes.kind == FileType::RegularFile
            && handles.values().any(|handle| handle.ino == ino)
        {
            // Overlay descriptors were opened with the caller's access mode. Keep
            // them even if chmod has since removed permission to reopen the file.
            pinned = handles
                .values()
                .find(|handle| handle.ino == ino && handle.generation == -1)
                .and_then(|handle| handle.pinned.as_ref())
                .map(|file| file.try_clone())
                .transpose()
                .map_err(fuser::Errno::from)?;
            if pinned.is_none() {
                pinned = Some(
                    self.engine
                        .pin_overlay_file(&OpContext::background(), path)
                        .map_err(map_error)?,
                );
            }
            for handle in handles
                .values_mut()
                .filter(|handle| handle.ino == ino && handle.generation != -1)
            {
                handle.pinned = pinned
                    .as_ref()
                    .map(|file| file.try_clone())
                    .transpose()
                    .map_err(fuser::Errno::from)?;
                handle.generation = -1;
            }
        }
        Ok(Some(DetachedInode {
            ino,
            attributes,
            pinned: pinned.map(Arc::new),
        }))
    }
    fn move_inode_paths(&self, old: &[u8], new: &[u8]) {
        let mut inodes = self.inodes.lock().unwrap_or_else(|p| p.into_inner());
        let mut paths = self.paths.lock().unwrap_or_else(|p| p.into_inner());
        rewrite_inode_paths(&mut inodes, &mut paths, old, new);
        drop(paths);
        drop(inodes);

        let mut handles = self.handles.lock().unwrap_or_else(|p| p.into_inner());
        for handle in handles.values_mut() {
            if same_path_or_descendant(handle.path.as_bytes(), old)
                && self
                    .inode(handle.ino)
                    .is_ok_and(|inode| !inode.is_detached())
            {
                let suffix = &handle.path.as_bytes()[old.len()..];
                let mut new_path = new.to_vec();
                new_path.extend_from_slice(suffix);
                handle.path = model::clean_path(&new_path);
            }
        }
    }
    fn attrs(&self, ino: fuser::INodeNo) -> Result<FileAttr, fuser::Errno> {
        if ino == ROOT {
            return Ok(attr(
                ROOT,
                FileType::Directory,
                0o755,
                4096,
                SystemTime::now(),
                SystemTime::now(),
            ));
        }
        let inode = self.inode(ino)?;
        if let Some(file) = &inode.detached {
            return detached_attrs(ino, file);
        }
        if let Some(attributes) = inode.unlinked_attr {
            return Ok(attributes);
        }
        if inode.path.as_bytes() == b".git" {
            let bytes = self.git_file_contents();
            let now = SystemTime::now();
            return Ok(attr(
                ino,
                FileType::RegularFile,
                0o644,
                bytes.len() as u64,
                now,
                now,
            ));
        }
        let (mode, size, kind, mtime, ctime) = self
            .resolver
            .getattr(&OpContext::background(), inode.path.as_bytes())
            .map_err(map_error)?;
        if kind != inode.kind {
            return Err(fuser::Errno::ESTALE);
        }
        // Unknown blob sizes must remain consistent across LOOKUP and later
        // GETATTR calls, or Linux can treat a nonempty file as immediate EOF.
        // Symlink metadata can also carry a stale size, so report the target
        // byte length for every base symlink and overlay symlink.
        let size = match self
            .resolver
            .resolve_path(&OpContext::background(), inode.path.as_bytes())
            .map_err(map_error)?
        {
            ResolvedNode::Base(base)
                if base.node_type == model::NodeType::Symlink
                    || (base.node_type == model::NodeType::File
                        && base.size_state == model::SizeState::Unknown) =>
            {
                if base.node_type == model::NodeType::Symlink {
                    self.engine
                        .hydrator_read_blob(
                            &OpContext::background(),
                            &base,
                            model::MAX_SYMLINK_TARGET_BYTES as i64,
                        )
                        .map_err(map_error)?
                        .len() as i64
                } else {
                    let (file, _) = self
                        .engine
                        .base_cache_file(&OpContext::background(), inode.path.as_bytes())
                        .map_err(map_error)?;
                    file.map(|file| file.metadata().map(|metadata| metadata.len() as i64))
                        .transpose()
                        .map_err(fuser::Errno::from)?
                        .unwrap_or(size)
                }
            }
            ResolvedNode::Overlay(entry) if entry.node_type() == model::NodeType::Symlink => {
                entry.target_path.len() as i64
            }
            _ => size,
        };
        let mode = (mode & 0o777) | (inode.mode & 0o170000);
        let _generation = inode.generation;
        Ok(attr(
            ino,
            file_type(kind),
            mode,
            size.max(0) as u64,
            mtime,
            ctime,
        ))
    }
    fn insert_node(
        &self,
        parent: fuser::INodeNo,
        name: &OsStr,
    ) -> Result<(fuser::INodeNo, FileAttr), fuser::Errno> {
        let path = self.path_child(parent, name)?;
        let (node, generation, _) = self
            .resolver
            .resolve_path_state(&OpContext::background(), path.as_bytes())
            .map_err(map_error)?;
        let (kind, mode) = match &node {
            ResolvedNode::Base(n) => (n.node_type, n.mode),
            ResolvedNode::Overlay(n) => (n.node_type(), n.mode),
        };
        let id = self.alloc(path, kind, mode, generation);
        let attr = self.attrs(id)?;
        self.remember_inode(id);
        Ok((id, attr))
    }
    fn git_file_contents(&self) -> Vec<u8> {
        let mut contents = b"gitdir: ".to_vec();
        contents.extend_from_slice(self.repo.git_dir.as_os_str().as_bytes());
        contents.push(b'\n');
        contents
    }
    fn handle_file(
        &self,
        fh: u64,
    ) -> Result<(model::RepoPath, Option<Arc<std::fs::File>>), fuser::Errno> {
        let handles = self.handles.lock().unwrap_or_else(|p| p.into_inner());
        let handle = handles.get(&fh).ok_or(fuser::Errno::EBADF)?;
        let pinned = if self.inode(handle.ino)?.is_detached() {
            Some(Arc::new(
                handle
                    .pinned
                    .as_ref()
                    .ok_or(fuser::Errno::EBADF)?
                    .try_clone()
                    .map_err(fuser::Errno::from)?,
            ))
        } else {
            None
        };
        Ok((handle.path.clone(), pinned))
    }
    fn alloc_handle(
        &self,
        ino: fuser::INodeNo,
        path: model::RepoPath,
        pinned: Option<std::fs::File>,
        generation: i64,
        synthetic: Option<Vec<u8>>,
    ) -> u64 {
        let mut next = self.next_handle.lock().unwrap_or_else(|p| p.into_inner());
        let id = *next;
        *next = next.saturating_add(1);
        self.handles
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                id,
                OpenFile {
                    ino,
                    path,
                    pinned,
                    generation,
                    synthetic,
                },
            );
        id
    }
}

impl Filesystem for ArtifactFuse {
    fn lookup(&self, _: &Request, parent: fuser::INodeNo, name: &OsStr, reply: ReplyEntry) {
        if let Err(e) = self.ready(false) {
            reply.error(e);
            return;
        }
        let _guard = self.handle_ops.read().unwrap_or_else(|p| p.into_inner());
        if parent == ROOT && name.as_bytes() == b".git" {
            let id = self.alloc(
                model::clean_path(b".git"),
                model::NodeType::File,
                0o644,
                self.resolver.generation(),
            );
            match self.attrs(id) {
                Ok(attr) => {
                    self.remember_inode(id);
                    reply.entry(&ATTR_TTL, &attr, fuser::Generation(0));
                }
                Err(error) => reply.error(error),
            }
            return;
        }
        match self.insert_node(parent, name) {
            Ok((_ino, attr)) => reply.entry(&ATTR_TTL, &attr, fuser::Generation(0)),
            Err(e) => reply.error(e),
        }
    }
    fn forget(&self, _: &Request, ino: fuser::INodeNo, count: u64) {
        let _guard = self.handle_ops.read().unwrap_or_else(|p| p.into_inner());
        self.forget_inode(ino, count);
    }
    fn getattr(
        &self,
        _: &Request,
        ino: fuser::INodeNo,
        _: Option<fuser::FileHandle>,
        reply: ReplyAttr,
    ) {
        if let Err(e) = self.ready(ino == ROOT) {
            reply.error(e);
            return;
        }
        let _guard = self.handle_ops.read().unwrap_or_else(|p| p.into_inner());
        match self.attrs(ino) {
            Ok(attr) => reply.attr(&ATTR_TTL, &attr),
            Err(e) => reply.error(e),
        }
    }
    fn setattr(
        &self,
        _: &Request,
        ino: fuser::INodeNo,
        mode: Option<u32>,
        _uid: Option<u32>,
        _gid: Option<u32>,
        size: Option<u64>,
        _atime: Option<TimeOrNow>,
        mtime: Option<TimeOrNow>,
        _ctime: Option<SystemTime>,
        fh: Option<fuser::FileHandle>,
        _crtime: Option<SystemTime>,
        _chgtime: Option<SystemTime>,
        _bkuptime: Option<SystemTime>,
        _flags: Option<fuser::BsdFileFlags>,
        reply: ReplyAttr,
    ) {
        if let Err(e) = self.ready(false) {
            reply.error(e);
            return;
        }
        let _guard = self.handle_ops.write().unwrap_or_else(|p| p.into_inner());
        let result = (|| {
            let inode = self.inode(ino)?;
            let detached = if inode.is_detached() {
                match fh {
                    Some(fh) => self.handle_file(fh.0)?.1,
                    None => inode.detached.clone(),
                }
            } else {
                None
            };
            if let Some(file) = detached {
                if let Some(mode) = mode {
                    file.set_permissions(std::fs::Permissions::from_mode(mode))
                        .map_err(fuser::Errno::from)?;
                }
                if let Some(size) = size {
                    file.set_len(size).map_err(fuser::Errno::from)?;
                }
                if let Some(time) = mtime {
                    let time = match time {
                        TimeOrNow::SpecificTime(time) => time,
                        TimeOrNow::Now => SystemTime::now(),
                    };
                    file.set_modified(time).map_err(fuser::Errno::from)?;
                }
                return detached_attrs(ino, &file);
            }
            if inode.is_detached() {
                return Err(fuser::Errno::ENOENT);
            }
            if mode.is_some() || size.is_some() || mtime.is_some() {
                self.pin_base_handles(ino, inode.path.as_bytes())?;
            }
            if let Some(mode) = mode {
                self.engine
                    .set_mode(&OpContext::background(), inode.path.as_bytes(), mode)
                    .map_err(map_error)?;
            }
            if let Some(size) = size {
                self.engine
                    .truncate(&OpContext::background(), inode.path.as_bytes(), size as i64)
                    .map_err(map_error)?;
            }
            if let Some(time) = mtime {
                let time = match time {
                    TimeOrNow::SpecificTime(t) => t,
                    TimeOrNow::Now => SystemTime::now(),
                };
                self.engine
                    .set_mtime(&OpContext::background(), inode.path.as_bytes(), time)
                    .map_err(map_error)?;
            }
            self.attrs(ino)
        })();
        match result {
            Ok(a) => reply.attr(&ATTR_TTL, &a),
            Err(e) => reply.error(e),
        }
    }
    fn readlink(&self, _: &Request, ino: fuser::INodeNo, reply: ReplyData) {
        if let Err(e) = self.ready(false) {
            reply.error(e);
            return;
        }
        let _guard = self.handle_ops.read().unwrap_or_else(|p| p.into_inner());
        let result = (|| {
            let inode = self.inode(ino)?;
            match self
                .resolver
                .resolve_path(&OpContext::background(), inode.path.as_bytes())
                .map_err(map_error)?
            {
                ResolvedNode::Overlay(entry) => Ok(entry.target_path),
                ResolvedNode::Base(base) => self.engine_resolver_blob(&base),
            }
        })();
        match result {
            Ok(target) => reply.data(&target),
            Err(e) => reply.error(e),
        }
    }
    fn mkdir(
        &self,
        _: &Request,
        parent: fuser::INodeNo,
        name: &OsStr,
        mode: u32,
        _umask: u32,
        reply: ReplyEntry,
    ) {
        if let Err(e) = self.ready(false) {
            reply.error(e);
            return;
        }
        let _guard = self.handle_ops.read().unwrap_or_else(|p| p.into_inner());
        let result = (|| {
            let path = self.path_child(parent, name)?;
            self.engine
                .mkdir(&OpContext::background(), path.as_bytes(), mode)
                .map_err(map_error)?;
            let id = self.alloc(path, model::NodeType::Dir, mode, self.resolver.generation());
            let attr = self.attrs(id)?;
            self.remember_inode(id);
            Ok((id, attr))
        })();
        match result {
            Ok((_id, a)) => reply.entry(&ATTR_TTL, &a, fuser::Generation(0)),
            Err(e) => reply.error(e),
        }
    }
    fn unlink(&self, _: &Request, parent: fuser::INodeNo, name: &OsStr, reply: ReplyEmpty) {
        if let Err(e) = self.ready(false) {
            reply.error(e);
            return;
        }
        let _guard = self.handle_ops.write().unwrap_or_else(|p| p.into_inner());
        let result = self.path_child(parent, name).and_then(|p| {
            self.engine
                .unlink(&OpContext::background(), p.as_bytes())
                .map_err(map_error)
        });
        match result {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }
    fn rmdir(&self, _: &Request, parent: fuser::INodeNo, name: &OsStr, reply: ReplyEmpty) {
        if let Err(e) = self.ready(false) {
            reply.error(e);
            return;
        }
        let _guard = self.handle_ops.write().unwrap_or_else(|p| p.into_inner());
        let result = self.path_child(parent, name).and_then(|p| {
            self.engine
                .rmdir(&OpContext::background(), p.as_bytes())
                .map_err(map_error)
        });
        match result {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }
    fn symlink(
        &self,
        _: &Request,
        parent: fuser::INodeNo,
        name: &OsStr,
        target: &Path,
        reply: ReplyEntry,
    ) {
        let target_bytes = target.as_os_str().as_bytes();
        if let Err(error) = self.ready(false) {
            reply.error(error);
            return;
        }
        let _guard = self.handle_ops.read().unwrap_or_else(|p| p.into_inner());
        let path = match self.path_child(parent, name) {
            Ok(path) => path,
            Err(error) => {
                reply.error(error);
                return;
            }
        };
        if target_bytes.len() > model::MAX_SYMLINK_TARGET_BYTES {
            reply.error(fuser::Errno::ENAMETOOLONG);
            return;
        }
        if let Err(error) =
            self.engine
                .symlink(&OpContext::background(), path.as_bytes(), target_bytes)
        {
            reply.error(map_error(error));
            return;
        }
        let id = self.alloc(
            path,
            model::NodeType::Symlink,
            0o777,
            self.resolver.generation(),
        );
        match self.attrs(id) {
            Ok(attr) => {
                self.remember_inode(id);
                reply.entry(&ATTR_TTL, &attr, fuser::Generation(0));
            }
            Err(error) => reply.error(error),
        }
    }
    fn rename(
        &self,
        _: &Request,
        parent: fuser::INodeNo,
        name: &OsStr,
        newparent: fuser::INodeNo,
        newname: &OsStr,
        _flags: fuser::RenameFlags,
        reply: ReplyEmpty,
    ) {
        if let Err(e) = self.ready(false) {
            reply.error(e);
            return;
        }
        let _guard = self.handle_ops.write().unwrap_or_else(|p| p.into_inner());
        let result = (|| {
            let from = self.path_child(parent, name)?;
            let to = self.path_child(newparent, newname)?;
            let displaced = if from != to {
                self.pin_destination(to.as_bytes())?
            } else {
                None
            };
            self.engine
                .rename(&OpContext::background(), from.as_bytes(), to.as_bytes())
                .map_err(map_error)?;
            if let Some(displaced) = displaced {
                if let Some(inode) = self
                    .inodes
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get_mut(&displaced.ino)
                {
                    inode.detached = displaced.pinned;
                    inode.unlinked_attr = Some(displaced.attributes);
                }
            }
            self.move_inode_paths(from.as_bytes(), to.as_bytes());
            Ok(())
        })();
        match result {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }
    fn create(
        &self,
        _: &Request,
        parent: fuser::INodeNo,
        name: &OsStr,
        mode: u32,
        umask: u32,
        flags: i32,
        reply: ReplyCreate,
    ) {
        if let Err(error) = self.ready(false) {
            reply.error(error);
            return;
        }
        let _guard = self.handle_ops.read().unwrap_or_else(|p| p.into_inner());
        let result = (|| {
            let path = self.path_child(parent, name)?;
            let mode = mode & !umask;
            self.engine
                .create(&OpContext::background(), path.as_bytes(), mode)
                .map_err(map_error)?;
            let generation = self.resolver.generation();
            let ino = self.alloc(path.clone(), model::NodeType::File, mode, generation);
            let attr = self.attrs(ino)?;
            let (pinned, generation) = self
                .engine
                .open_handle_file(&OpContext::background(), path.as_bytes(), flags)
                .map_err(map_error)?;
            let fh = self.alloc_handle(ino, path, pinned, generation, None);
            self.remember_inode(ino);
            Ok((attr, fh))
        })();
        match result {
            Ok((attr, fh)) => reply.created(
                &ATTR_TTL,
                &attr,
                fuser::Generation(0),
                fuser::FileHandle(fh),
                fuser::FopenFlags::empty(),
            ),
            Err(error) => reply.error(error),
        }
    }
    fn open(&self, _: &Request, ino: fuser::INodeNo, flags: fuser::OpenFlags, reply: ReplyOpen) {
        if let Err(e) = self.ready(false) {
            reply.error(e);
            return;
        }
        let _guard = self.handle_ops.write().unwrap_or_else(|p| p.into_inner());
        match self.inode(ino) {
            Ok(i) => {
                let (pinned, generation, synthetic) = if i.is_detached() {
                    reply.error(fuser::Errno::ENOENT);
                    return;
                } else if i.path.as_bytes() == b".git" {
                    (None, -1, Some(self.git_file_contents()))
                } else {
                    match self.engine.open_handle_file(
                        &OpContext::background(),
                        i.path.as_bytes(),
                        flags.0,
                    ) {
                        Ok((file, generation)) => (file, generation, None),
                        Err(error) => {
                            reply.error(map_error(error));
                            return;
                        }
                    }
                };
                if generation == -1 && synthetic.is_none() {
                    if let Err(error) = self.pin_base_handles(ino, i.path.as_bytes()) {
                        reply.error(error);
                        return;
                    }
                }
                let fh = self.alloc_handle(ino, i.path, pinned, generation, synthetic);
                reply.opened(fuser::FileHandle(fh), fuser::FopenFlags::empty())
            }
            Err(e) => reply.error(e),
        }
    }
    fn read(
        &self,
        _: &Request,
        _ino: fuser::INodeNo,
        fh: fuser::FileHandle,
        offset: u64,
        size: u32,
        _flags: fuser::OpenFlags,
        _lock_owner: Option<fuser::LockOwner>,
        reply: ReplyData,
    ) {
        if let Err(e) = self.ready(false) {
            reply.error(e);
            return;
        }
        let _guard = self.handle_ops.read().unwrap_or_else(|p| p.into_inner());
        let result = (|| {
            let (file, path, synthetic) = {
                let handles = self.handles.lock().unwrap_or_else(|p| p.into_inner());
                let handle = handles.get(&fh.0).ok_or(fuser::Errno::EBADF)?;
                if self.inode(handle.ino)?.is_detached() {
                    let file = handle.pinned.as_ref().ok_or(fuser::Errno::EBADF)?;
                    let mut bytes = vec![0; size as usize];
                    let count = file
                        .read_at(&mut bytes, offset)
                        .map_err(fuser::Errno::from)?;
                    bytes.truncate(count);
                    return Ok(bytes);
                }
                let file =
                    if handle.generation == self.resolver.generation() || handle.generation == -1 {
                        handle
                            .pinned
                            .as_ref()
                            .map(|f| f.try_clone())
                            .transpose()
                            .map_err(fuser::Errno::from)?
                    } else {
                        None
                    };
                (file, handle.path.clone(), handle.synthetic.clone())
            };
            if let Some(bytes) = synthetic {
                let start = (offset as usize).min(bytes.len());
                let end = start.saturating_add(size as usize).min(bytes.len());
                Ok(bytes[start..end].to_vec())
            } else if let Some(mut file) = file {
                file.seek(SeekFrom::Start(offset))
                    .map_err(fuser::Errno::from)?;
                let mut b = vec![0; size as usize];
                let n = file.read(&mut b).map_err(fuser::Errno::from)?;
                b.truncate(n);
                Ok(b)
            } else {
                self.engine
                    .read(
                        &OpContext::background(),
                        path.as_bytes(),
                        offset as i64,
                        size as usize,
                    )
                    .map_err(map_error)
            }
        })();
        match result {
            Ok(bytes) => reply.data(&bytes),
            Err(e) => reply.error(e),
        }
    }
    fn write(
        &self,
        _: &Request,
        ino: fuser::INodeNo,
        fh: fuser::FileHandle,
        offset: u64,
        data: &[u8],
        _write_flags: fuser::WriteFlags,
        _flags: fuser::OpenFlags,
        _lock_owner: Option<fuser::LockOwner>,
        reply: ReplyWrite,
    ) {
        if let Err(e) = self.ready(false) {
            reply.error(e);
            return;
        }
        let _guard = self.handle_ops.read().unwrap_or_else(|p| p.into_inner());
        let result = self.handle_file(fh.0).and_then(|(path, detached)| {
            if let Some(file) = detached {
                return file.write_at(data, offset).map_err(fuser::Errno::from);
            }
            self.pin_base_handles(ino, path.as_bytes())?;
            self.engine
                .write(
                    &OpContext::background(),
                    path.as_bytes(),
                    offset as i64,
                    data,
                )
                .map_err(map_error)
        });
        if result.is_ok() {
            if let Some(handle) = self
                .handles
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get_mut(&fh.0)
            {
                if handle.generation != -1 {
                    handle.pinned = None;
                    handle.generation = -1;
                }
            }
        }
        match result {
            Ok(n) => reply.written(n as u32),
            Err(e) => reply.error(e),
        }
    }
    fn opendir(&self, _: &Request, ino: fuser::INodeNo, _: fuser::OpenFlags, reply: ReplyOpen) {
        if let Err(error) = self.ready(ino == ROOT) {
            reply.error(error);
            return;
        }
        let _guard = self.handle_ops.read().unwrap_or_else(|p| p.into_inner());
        match self.inode(ino) {
            Ok(inode) => {
                let fh = self.alloc_handle(ino, inode.path, None, -1, None);
                reply.opened(fuser::FileHandle(fh), fuser::FopenFlags::empty());
            }
            Err(error) => reply.error(error),
        }
    }
    fn releasedir(
        &self,
        _: &Request,
        ino: fuser::INodeNo,
        fh: fuser::FileHandle,
        _: fuser::OpenFlags,
        reply: ReplyEmpty,
    ) {
        let _guard = self.handle_ops.read().unwrap_or_else(|p| p.into_inner());
        self.handles
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&fh.0);
        self.forget_inode(ino, 0);
        #[cfg(all(test, target_os = "linux"))]
        self.release_count
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        reply.ok();
    }
    fn readdir(
        &self,
        _: &Request,
        ino: fuser::INodeNo,
        _fh: fuser::FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        if let Err(e) = self.ready(false) {
            reply.error(e);
            return;
        }
        let _guard = self.handle_ops.read().unwrap_or_else(|p| p.into_inner());
        let result = (|| {
            let inode = self.inode(ino)?;
            if inode.is_detached() {
                return Ok(Vec::new());
            }
            self.resolver
                .readdir_typed(&OpContext::background(), inode.path.as_bytes())
                .map_err(map_error)
        })();
        match result {
            Ok(entries) => {
                let mut all: Vec<(fuser::INodeNo, FileType, Vec<u8>)> = vec![];
                if ino == ROOT {
                    all.push((ROOT, FileType::Directory, b".".to_vec()));
                    all.push((ROOT, FileType::Directory, b"..".to_vec()));
                    let git_ino = self.alloc(
                        model::clean_path(b".git"),
                        model::NodeType::File,
                        0o644,
                        self.resolver.generation(),
                    );
                    all.push((git_ino, FileType::RegularFile, b".git".to_vec()));
                }
                for entry in entries {
                    let mut child = self.inode_path_child(ino, &entry.name);
                    let child_ino = child.take().unwrap_or(fuser::INodeNo(0));
                    all.push((child_ino, file_type(entry.node_type), entry.name));
                }
                for (index, (child, kind, name)) in
                    all.into_iter().enumerate().skip(offset as usize)
                {
                    if reply.add(child, (index + 1) as u64, kind, OsStr::from_bytes(&name)) {
                        break;
                    }
                }
                reply.ok()
            }
            Err(e) => reply.error(e),
        }
    }
    fn release(
        &self,
        _: &Request,
        ino: fuser::INodeNo,
        fh: fuser::FileHandle,
        _flags: fuser::OpenFlags,
        _lock_owner: Option<fuser::LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        if let Err(e) = self.ready(true) {
            reply.error(e);
            return;
        }
        let _guard = self.handle_ops.read().unwrap_or_else(|p| p.into_inner());
        self.handles
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&fh.0);
        self.forget_inode(ino, 0);
        #[cfg(all(test, target_os = "linux"))]
        self.release_count
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        reply.ok()
    }
    fn flush(
        &self,
        _: &Request,
        _: fuser::INodeNo,
        _: fuser::FileHandle,
        _lock_owner: fuser::LockOwner,
        reply: ReplyEmpty,
    ) {
        reply.ok()
    }
    fn fsync(
        &self,
        _: &Request,
        _: fuser::INodeNo,
        fh: fuser::FileHandle,
        _datasync: bool,
        reply: ReplyEmpty,
    ) {
        let _guard = self.handle_ops.read().unwrap_or_else(|p| p.into_inner());
        let result = self.handle_file(fh.0).and_then(|(path, detached)| {
            if let Some(file) = detached {
                return file.sync_all().map_err(fuser::Errno::from);
            }
            self.engine
                .sync(&OpContext::background(), path.as_bytes())
                .map_err(map_error)
        });
        match result {
            Ok(()) => reply.ok(),
            Err(e) => reply.error(e),
        }
    }
    fn statfs(&self, _: &Request, _: fuser::INodeNo, reply: ReplyStatfs) {
        reply.statfs(
            1 << 40,
            1 << 40,
            1 << 40,
            1_000_000_000,
            1_000_000_000,
            4096,
            255,
            1 << 20,
        )
    }
}

impl ArtifactFuse {
    fn inode_path_child(&self, parent: fuser::INodeNo, name: &[u8]) -> Option<fuser::INodeNo> {
        let mut path = self
            .inodes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&parent)?
            .path
            .as_bytes()
            .to_vec();
        if path != b"." {
            path.push(b'/')
        } else {
            path.clear()
        }
        path.extend_from_slice(name);
        self.paths
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&model::clean_path(&path))
            .copied()
    }
    fn engine_resolver_blob(&self, node: &model::BaseNode) -> Result<Vec<u8>, fuser::Errno> {
        self.engine
            .hydrator_read_blob(
                &OpContext::background(),
                node,
                model::MAX_SYMLINK_TARGET_BYTES as i64,
            )
            .map_err(map_error)
    }
}

pub struct MountedSession {
    session: Mutex<Option<BackgroundSession>>,
    #[cfg(all(test, target_os = "linux"))]
    release_count: Arc<std::sync::atomic::AtomicUsize>,
}
impl MountedSession {
    pub fn unmount(&self) -> Result<(), Error> {
        let session = self
            .session
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(session) = session {
            session.umount_and_join().map_err(Error::filesystem)?;
        }
        Ok(())
    }

    #[cfg(test)]
    fn is_finished(&self) -> bool {
        self.session
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|session| session.guard.is_finished())
    }

    pub fn join(&self, ctx: &OpContext) -> Result<(), Error> {
        loop {
            ctx.check()?;
            let finished_session = {
                let mut session = self.session.lock().unwrap_or_else(|p| p.into_inner());
                match session.as_ref() {
                    None => return Ok(()),
                    Some(existing) if existing.guard.is_finished() => session.take(),
                    Some(_) => None,
                }
            };
            if let Some(session) = finished_session {
                return session.join().map_err(Error::filesystem);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
fn same_path_or_descendant(path: &[u8], root: &[u8]) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|suffix| suffix.first() == Some(&b'/'))
}

fn rewrite_inode_paths(
    inodes: &mut HashMap<fuser::INodeNo, Inode>,
    paths: &mut HashMap<model::RepoPath, fuser::INodeNo>,
    old: &[u8],
    new: &[u8],
) {
    let moving = paths
        .iter()
        .filter(|(path, _)| same_path_or_descendant(path.as_bytes(), old))
        .map(|(path, ino)| {
            let suffix = &path.as_bytes()[old.len()..];
            let mut new_path = new.to_vec();
            new_path.extend_from_slice(suffix);
            (path.clone(), *ino, model::clean_path(&new_path))
        })
        .collect::<Vec<_>>();
    let moving_ids = moving
        .iter()
        .map(|(_, ino, _)| *ino)
        .collect::<std::collections::HashSet<_>>();
    let replaced = paths
        .iter()
        .filter(|(path, ino)| {
            same_path_or_descendant(path.as_bytes(), new) && !moving_ids.contains(ino)
        })
        .map(|(path, ino)| (path.clone(), *ino))
        .collect::<Vec<_>>();
    for (path, ino) in replaced {
        paths.remove(&path);
        if inodes.get(&ino).is_some_and(|inode| !inode.is_detached()) {
            inodes.remove(&ino);
        }
    }
    for (old_path, _, _) in &moving {
        paths.remove(old_path);
    }
    for (_, ino, new_path) in moving {
        if let Some(inode) = inodes.get_mut(&ino) {
            inode.path = new_path.clone();
            paths.insert(new_path, ino);
        }
    }
}

fn forget_inode_state(
    inodes: &mut HashMap<fuser::INodeNo, Inode>,
    handles: &HashMap<u64, OpenFile>,
    ino: fuser::INodeNo,
    count: u64,
) {
    if let Some(inode) = inodes.get_mut(&ino) {
        inode.lookup_refs = inode.lookup_refs.saturating_sub(count);
        if inode.is_detached()
            && inode.lookup_refs == 0
            && !handles.values().any(|handle| handle.ino == ino)
        {
            inodes.remove(&ino);
        }
    }
}

fn detached_attrs(ino: fuser::INodeNo, file: &std::fs::File) -> Result<FileAttr, fuser::Errno> {
    let metadata = file.metadata().map_err(fuser::Errno::from)?;
    let mtime = metadata.modified().map_err(fuser::Errno::from)?;
    let ctime = SystemTime::UNIX_EPOCH
        + Duration::new(metadata.ctime().max(0) as u64, metadata.ctime_nsec() as u32);
    let mut attributes = attr(
        ino,
        FileType::RegularFile,
        metadata.mode(),
        metadata.len(),
        mtime,
        ctime,
    );
    attributes.nlink = 0;
    Ok(attributes)
}

fn attr(
    ino: fuser::INodeNo,
    kind: FileType,
    mode: u32,
    size: u64,
    mtime: SystemTime,
    ctime: SystemTime,
) -> FileAttr {
    let now = SystemTime::now();
    FileAttr {
        ino,
        size,
        blocks: size.div_ceil(512),
        atime: mtime,
        mtime,
        ctime,
        crtime: now,
        kind,
        perm: (mode & 0o777) as u16,
        nlink: 1,
        uid: unsafe { libc::getuid() },
        gid: unsafe { libc::getgid() },
        rdev: 0,
        blksize: 4096,
        flags: 0,
    }
}

fn file_type(kind: model::NodeType) -> FileType {
    match kind {
        model::NodeType::Dir => FileType::Directory,
        model::NodeType::File => FileType::RegularFile,
        model::NodeType::Symlink => FileType::Symlink,
    }
}

fn map_error(error: Error) -> fuser::Errno {
    if let Some(source) = std::error::Error::source(&error) {
        if let Some(io_error) = source.downcast_ref::<std::io::Error>() {
            if io_error.kind() == std::io::ErrorKind::NotFound {
                return fuser::Errno::ENOENT;
            }
            if io_error.kind() == std::io::ErrorKind::DirectoryNotEmpty {
                return fuser::Errno::ENOTEMPTY;
            }
        }
    }
    match error.kind() {
        ErrorKind::Filesystem { errno: Some(errno) } => fuser::Errno::from_i32(*errno),
        ErrorKind::NotReady
        | ErrorKind::Cancelled
        | ErrorKind::DeadlineExceeded
        | ErrorKind::Stopped => fuser::Errno::EIO,
        ErrorKind::BlobTooLarge => fuser::Errno::EFBIG,
        _ => fuser::Errno::EIO,
    }
}

pub fn mount_repo_with_gate(
    repo: RepoConfig,
    resolver: Arc<Resolver>,
    engine: Arc<Engine>,
    gate: Arc<ReadyGate>,
) -> Result<MountedSession, Error> {
    let mut config = Config::default();
    config
        .mount_options
        .push(MountOption::FSName(format!("artifact-fs:{}", repo.name)));
    config.mount_options.push(MountOption::RW);
    #[cfg(target_os = "linux")]
    super::platform_linux::configure(&mut config, &repo.name);
    #[cfg(target_os = "macos")]
    super::platform_darwin::configure(&mut config, &repo.name);
    let filesystem = ArtifactFuse::new(repo.clone(), resolver, engine, gate);
    #[cfg(all(test, target_os = "linux"))]
    let release_count = filesystem.release_count.clone();
    let session =
        fuser::spawn_mount(filesystem, &repo.mount_path, &config).map_err(Error::filesystem)?;
    Ok(MountedSession {
        session: Mutex::new(Some(session)),
        #[cfg(all(test, target_os = "linux"))]
        release_count,
    })
}

#[cfg(test)]
mod error_tests {
    use super::*;

    fn inode(path: &[u8], kind: model::NodeType) -> Inode {
        Inode {
            path: model::clean_path(path),
            kind,
            mode: 0o755,
            generation: 1,
            lookup_refs: 0,
            detached: None,
            unlinked_attr: None,
        }
    }

    #[test]
    fn rename_rewrites_inode_paths_and_stales_replaced_destination() {
        let source = fuser::INodeNo(2);
        let child = fuser::INodeNo(3);
        let sibling = fuser::INodeNo(4);
        let replaced = fuser::INodeNo(5);
        let replaced_child = fuser::INodeNo(6);
        let mut inodes = HashMap::from([
            (source, inode(b"source", model::NodeType::Dir)),
            (
                child,
                inode(b"source/nested/file.txt", model::NodeType::File),
            ),
            (
                sibling,
                inode(b"source-other/file.txt", model::NodeType::File),
            ),
            (replaced, inode(b"destination", model::NodeType::Dir)),
            (
                replaced_child,
                inode(b"destination/nested/file.txt", model::NodeType::File),
            ),
        ]);
        let mut paths = HashMap::from([
            (model::clean_path(b"source"), source),
            (model::clean_path(b"source/nested/file.txt"), child),
            (model::clean_path(b"source-other/file.txt"), sibling),
            (model::clean_path(b"destination"), replaced),
            (
                model::clean_path(b"destination/nested/file.txt"),
                replaced_child,
            ),
        ]);

        rewrite_inode_paths(&mut inodes, &mut paths, b"source", b"destination");

        assert_eq!(inodes[&source].path.as_bytes(), b"destination");
        assert_eq!(
            inodes[&child].path.as_bytes(),
            b"destination/nested/file.txt"
        );
        assert_eq!(inodes[&sibling].path.as_bytes(), b"source-other/file.txt");
        assert!(!inodes.contains_key(&replaced));
        assert!(!inodes.contains_key(&replaced_child));
        assert_eq!(paths[&model::clean_path(b"destination")], source);
        assert_eq!(
            paths[&model::clean_path(b"destination/nested/file.txt")],
            child
        );
        assert!(!paths.contains_key(&model::clean_path(b"source")));
    }

    #[test]
    fn missing_path_errors_map_to_enoent() {
        let error = Error::filesystem(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert_eq!(map_error(error), fuser::Errno::ENOENT);
    }

    #[test]
    fn displaced_inode_is_retained_until_lookup_and_open_references_are_released() {
        for forget_first in [true, false] {
            let source = fuser::INodeNo(2);
            let destination = fuser::INodeNo(3);
            let pinned = Arc::new(tempfile::tempfile().unwrap());
            let weak = Arc::downgrade(&pinned);
            let mut displaced = inode(b"destination", model::NodeType::File);
            displaced.lookup_refs = 1;
            displaced.unlinked_attr = Some(detached_attrs(destination, &pinned).unwrap());
            displaced.detached = Some(pinned);
            let mut inodes = HashMap::from([
                (source, inode(b"source", model::NodeType::File)),
                (destination, displaced),
            ]);
            let mut paths = HashMap::from([
                (model::clean_path(b"source"), source),
                (model::clean_path(b"destination"), destination),
            ]);
            let mut handles = HashMap::from([(
                1,
                OpenFile {
                    ino: destination,
                    path: model::clean_path(b"destination"),
                    pinned: None,
                    generation: -1,
                    synthetic: None,
                },
            )]);
            rewrite_inode_paths(&mut inodes, &mut paths, b"source", b"destination");
            assert_eq!(paths[&model::clean_path(b"destination")], source);
            assert!(inodes.contains_key(&destination));
            if forget_first {
                forget_inode_state(&mut inodes, &handles, destination, 1);
            } else {
                handles.clear();
                forget_inode_state(&mut inodes, &handles, destination, 0);
            }
            assert!(weak.upgrade().is_some());
            assert!(inodes.contains_key(&destination));
            handles.clear();
            forget_inode_state(&mut inodes, &handles, destination, 1);
            assert!(!inodes.contains_key(&destination));
            assert!(weak.upgrade().is_none());
            assert_eq!(paths[&model::clean_path(b"destination")], source);
        }
    }

    #[test]
    fn nonempty_directory_error_maps_to_enotempty() {
        let error = Error::filesystem(std::io::Error::from_raw_os_error(libc::ENOTEMPTY));
        assert_eq!(map_error(error), fuser::Errno::ENOTEMPTY);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod mounted_tests {
    use super::*;
    use crate::{
        gitstore::Store as GitStore,
        hydrator::Service as HydratorService,
        logging::Logger,
        model::{GitStore as GitStoreContract, Hydrator, OpContext, OverlayStore, SnapshotStore},
        overlay, snapshot,
        test_support::git_fixture::GitFixture,
    };
    use std::{
        fs,
        os::unix::fs::symlink,
        sync::{Arc, Condvar, Mutex},
        thread,
    };

    pub(super) fn test_repo(root: &Path, git_dir: &Path, mount_path: &Path) -> RepoConfig {
        RepoConfig {
            id: model::RepoId("mount-test".into()),
            name: "mount-test".into(),
            mount_root: root.to_path_buf(),
            mount_path: mount_path.to_path_buf(),
            remote_url: String::new(),
            remote_url_redacted: String::new(),
            branch: "main".into(),
            refresh_interval: Duration::from_secs(60),
            git_dir: git_dir.to_path_buf(),
            overlay_dir: root.join("overlay"),
            blob_cache_dir: root.join("cache"),
            meta_db_path: root.join("meta.db"),
            overlay_db_path: root.join("overlay.db"),
            enabled: true,
            prepared_git_dir: true,
            fetch_ref: String::new(),
            prepare_state: model::PREPARE_STATE_READY.into(),
            prepare_error: String::new(),
            required_commit: String::new(),
            history_depth: 0,
            remote_refresh_disabled: true,
            acquired_ref: String::new(),
            acquired_commit: String::new(),
            acquired_at: None,
            config_version: String::new(),
        }
    }

    fn start_mount_cleanup_watchdog(
        session: Arc<MountedSession>,
        mount_path: std::path::PathBuf,
    ) -> Arc<(Mutex<bool>, Condvar)> {
        let state = Arc::new((Mutex::new(false), Condvar::new()));
        let watchdog_state = state.clone();
        thread::spawn(move || {
            let (finished, wake) = &*watchdog_state;
            let guard = finished.lock().unwrap_or_else(|p| p.into_inner());
            let (guard, timed_out) = wake
                .wait_timeout_while(guard, Duration::from_secs(30), |finished| !*finished)
                .unwrap_or_else(|p| p.into_inner());
            if !timed_out.timed_out() || *guard {
                return;
            }
            drop(guard);
            let path = std::ffi::CString::new(mount_path.as_os_str().as_bytes())
                .expect("mount path has no NUL byte");
            unsafe {
                libc::umount2(path.as_ptr(), libc::MNT_DETACH);
            }
            let _ = session.unmount();
        });
        state
    }
    fn stop_mount_cleanup_watchdog(state: &Arc<(Mutex<bool>, Condvar)>) {
        let (finished, wake) = &**state;
        *finished.lock().unwrap_or_else(|p| p.into_inner()) = true;
        wake.notify_all();
    }
    #[test]
    fn rename_overwrite_keeps_open_destination_descriptors_independent() {
        use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt};

        let fixture = GitFixture::new();
        fixture.write("base-destination", b"original base contents");
        fixture.write("mixed-destination", b"mixed original");
        fixture.commit_all("rename destination");
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("mnt");
        fs::create_dir(&mount).unwrap();
        let repo = test_repo(root.path(), &fixture.git_dir, &mount);
        let ctx = OpContext::background();
        let logger = Logger::new(Box::new(std::io::sink()));
        let git = Arc::new(GitStore::new(logger.clone()));
        let (head, reference) = git.resolve_head(&ctx, &repo).unwrap();
        let nodes = git.build_tree_index(&ctx, &repo, &head).unwrap();
        let snapshot = Arc::new(snapshot::Store::open(&ctx, &repo.meta_db_path).unwrap());
        let generation = snapshot
            .publish_generation(&ctx, &head, &reference, &nodes)
            .unwrap();
        let overlay = Arc::new(overlay::Store::open(&ctx, &repo).unwrap());
        let hydrator = Arc::new(HydratorService::new(git.clone(), logger));
        hydrator.register_repo(repo.clone());
        hydrator.start(1);
        let resolver = Arc::new(Resolver::new(snapshot, overlay.clone(), generation, 0));
        let engine = Arc::new(Engine::new(
            resolver.clone(),
            repo.clone(),
            overlay.clone(),
            hydrator.clone(),
        ));
        let session = Arc::new(
            mount_repo_with_gate(repo, resolver, engine, Arc::new(ReadyGate::new(true))).unwrap(),
        );
        let cleanup_watchdog = start_mount_cleanup_watchdog(session.clone(), mount.clone());

        for name in ["base-destination", "overlay-destination"] {
            let destination = mount.join(name);
            if name.starts_with("overlay") {
                fs::write(&destination, b"original base contents").unwrap();
            }
            let first = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&destination)
                .unwrap();
            let second = fs::File::open(&destination).unwrap();
            let original_ino = first.metadata().unwrap().ino();
            let source = mount.join("source");
            fs::write(&source, b"replacement").unwrap();
            fs::rename(&source, &destination).unwrap();
            // Expire the entry and attribute cache so fstat reaches the adapter.
            thread::sleep(ATTR_TTL + Duration::from_millis(100));
            let metadata = first.metadata().unwrap();
            assert_eq!(metadata.ino(), original_ino);
            assert_eq!(metadata.len(), 22);
            assert_eq!(metadata.nlink(), 0);
            let mut bytes = [0; 22];
            assert_eq!(second.read_at(&mut bytes, 0).unwrap(), bytes.len());
            assert_eq!(&bytes, b"original base contents");
            assert_eq!(first.write_at(b"OLD", 0).unwrap(), 3);
            first.set_len(3).unwrap();
            first
                .set_permissions(fs::Permissions::from_mode(0o600))
                .unwrap();
            first.sync_all().unwrap();
            assert_eq!(first.metadata().unwrap().len(), 3);
            assert_eq!(
                first.metadata().unwrap().permissions().mode() & 0o777,
                0o600
            );
            let mut bytes = [0; 3];
            assert_eq!(second.read_at(&mut bytes, 0).unwrap(), bytes.len());
            assert_eq!(&bytes, b"OLD");
            assert_eq!(fs::read(&destination).unwrap(), b"replacement");
            assert_ne!(fs::metadata(&destination).unwrap().ino(), original_ino);
            drop(first);
            assert_eq!(second.metadata().unwrap().len(), 3);
            drop(second);
            assert_eq!(fs::read(&destination).unwrap(), b"replacement");
        }
        let read_only = mount.join("read-only-destination");
        fs::write(&read_only, b"read only").unwrap();
        fs::set_permissions(&read_only, fs::Permissions::from_mode(0o444)).unwrap();
        let old = fs::File::open(&read_only).unwrap();
        let source = mount.join("source");
        fs::write(&source, b"new").unwrap();
        fs::rename(source, &read_only).unwrap();
        thread::sleep(ATTR_TTL + Duration::from_millis(100));
        assert_eq!(old.metadata().unwrap().permissions().mode() & 0o777, 0o444);
        let mut bytes = [0; 9];
        assert_eq!(old.read_at(&mut bytes, 0).unwrap(), bytes.len());
        assert_eq!(&bytes, b"read only");
        assert_eq!(fs::read(read_only).unwrap(), b"new");
        drop(old);

        let write_only = mount.join("write-only-destination");
        fs::write(&write_only, b"original").unwrap();
        fs::set_permissions(&write_only, fs::Permissions::from_mode(0o200)).unwrap();
        let old = fs::OpenOptions::new()
            .write(true)
            .open(&write_only)
            .unwrap();
        old.set_permissions(fs::Permissions::from_mode(0o0))
            .unwrap();
        fs::write(mount.join("source"), b"new").unwrap();
        fs::rename(mount.join("source"), &write_only).unwrap();
        assert_eq!(old.write_at(b"OLD", 0).unwrap(), 3);
        old.set_len(3).unwrap();
        assert_eq!(old.metadata().unwrap().len(), 3);
        assert_eq!(fs::read(write_only).unwrap(), b"new");
        drop(old);

        let destination = mount.join("mixed-destination");
        let reader = fs::File::open(&destination).unwrap();
        let writer = fs::OpenOptions::new()
            .write(true)
            .open(&destination)
            .unwrap();
        assert!(
            overlay
                .lookup(&ctx, &model::clean_path(b"mixed-destination"))
                .unwrap()
                .is_none()
        );
        writer
            .set_permissions(fs::Permissions::from_mode(0o0))
            .unwrap();
        fs::write(mount.join("source"), b"new").unwrap();
        fs::rename(mount.join("source"), &destination).unwrap();
        assert_eq!(writer.write_at(b"OLD", 0).unwrap(), 3);
        writer.set_len(3).unwrap();
        let mut bytes = [0; 3];
        assert_eq!(reader.read_at(&mut bytes, 0).unwrap(), bytes.len());
        assert_eq!(&bytes, b"OLD");
        assert_eq!(fs::read(destination).unwrap(), b"new");
        drop(reader);
        drop(writer);

        use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
        let destination = mount.join("destination-directory");
        let source = mount.join("source-directory");
        fs::create_dir(&destination).unwrap();
        fs::create_dir(&source).unwrap();
        fs::write(source.join("child"), b"new directory").unwrap();
        let old = fs::File::open(&destination).unwrap();
        let old_ino = old.metadata().unwrap().ino();
        fs::rename(source, &destination).unwrap();
        thread::sleep(ATTR_TTL + Duration::from_millis(100));
        assert_eq!(old.metadata().unwrap().ino(), old_ino);
        let child = std::ffi::CString::new("child").unwrap();
        assert_eq!(
            unsafe { libc::openat(old.as_raw_fd(), child.as_ptr(), libc::O_RDONLY) },
            -1
        );
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ENOENT)
        );
        let directory_fd_path = format!("/proc/self/fd/{}", old.as_raw_fd());
        assert_eq!(fs::read_dir(directory_fd_path).unwrap().count(), 0);
        assert_eq!(
            fs::read(destination.join("child")).unwrap(),
            b"new directory"
        );
        drop(old);

        let destination = mount.join("path-only-destination");
        fs::write(&destination, b"old path-only contents").unwrap();
        let old = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH)
            .open(&destination)
            .unwrap();
        let old_ino = old.metadata().unwrap().ino();
        fs::write(mount.join("source"), b"new").unwrap();
        fs::rename(mount.join("source"), &destination).unwrap();
        thread::sleep(ATTR_TTL + Duration::from_millis(100));
        assert_eq!(old.metadata().unwrap().ino(), old_ino);
        assert_eq!(old.metadata().unwrap().len(), 22);
        assert_eq!(old.metadata().unwrap().nlink(), 0);
        assert_eq!(fs::read(destination).unwrap(), b"new");
        drop(old);
        session.unmount().unwrap();
        stop_mount_cleanup_watchdog(&cleanup_watchdog);
        hydrator.stop();
        git.close();
    }
    #[test]
    fn production_adapter_mounts_reads_writes_symlinks_and_unmounts() {
        let fixture = GitFixture::new();
        fixture.write("hello.txt", b"hello from mount\n");
        symlink("target", fixture.root.join("base-link")).unwrap();
        fixture.commit_all("mount test files");
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("mnt");
        fs::create_dir(&mount).unwrap();
        let repo = test_repo(root.path(), &fixture.git_dir, &mount);
        let ctx = OpContext::background();
        let logger = Logger::new(Box::new(std::io::sink()));
        let git = Arc::new(GitStore::new(logger.clone()));
        let (head, reference) = git.resolve_head(&ctx, &repo).unwrap();
        let mut nodes = git.build_tree_index(&ctx, &repo, &head).unwrap();
        let hello = model::clean_path(b"hello.txt");
        let hello_node = nodes.iter_mut().find(|node| node.path == hello).unwrap();
        hello_node.size_state = model::SizeState::Unknown;
        hello_node.size_bytes = 0;
        let snapshot = Arc::new(snapshot::Store::open(&ctx, &repo.meta_db_path).unwrap());
        let generation = snapshot
            .publish_generation(&ctx, &head, &reference, &nodes)
            .unwrap();
        let overlay = Arc::new(overlay::Store::open(&ctx, &repo).unwrap());
        let hydrator = Arc::new(HydratorService::new(git.clone(), logger));
        hydrator.register_repo(repo.clone());
        hydrator.start(1);
        let snapshot_view: Arc<dyn SnapshotStore> = snapshot.clone();
        let overlay_view: Arc<dyn OverlayStore> = overlay.clone();
        let hydrator_view: Arc<dyn Hydrator> = hydrator.clone();
        let resolver = Arc::new(Resolver::new(
            snapshot_view,
            overlay_view.clone(),
            generation,
            0,
        ));
        let engine = Arc::new(Engine::new(
            resolver.clone(),
            repo.clone(),
            overlay_view,
            hydrator_view,
        ));
        let session = Arc::new(
            mount_repo_with_gate(repo, resolver, engine, Arc::new(ReadyGate::new(true))).unwrap(),
        );
        let cleanup_watchdog = start_mount_cleanup_watchdog(session.clone(), mount.clone());
        let join_context = ctx.with_timeout(Duration::from_millis(20));
        assert_eq!(
            session.join(&join_context).unwrap_err().kind(),
            &ErrorKind::DeadlineExceeded
        );
        assert!(!session.is_finished());

        symlink("target", mount.join("ascii-link-immediate")).unwrap();
        assert_eq!(
            fs::read(mount.join("hello.txt")).unwrap(),
            b"hello from mount\n"
        );
        assert_eq!(
            fs::read_link(mount.join("base-link"))
                .unwrap()
                .as_os_str()
                .as_bytes(),
            b"target"
        );
        assert_eq!(
            fs::symlink_metadata(mount.join("base-link")).unwrap().len(),
            b"target".len() as u64
        );
        fs::write(mount.join("hello.txt"), b"changed through FUSE").unwrap();
        assert_eq!(
            fs::read(mount.join("hello.txt")).unwrap(),
            b"changed through FUSE"
        );
        fs::write(mount.join("created.txt"), b"created through FUSE").unwrap();
        assert_eq!(
            fs::read(mount.join("created.txt")).unwrap(),
            b"created through FUSE"
        );
        symlink("target", mount.join("ascii-link")).unwrap();
        let raw_target = std::ffi::OsStr::from_bytes(b"target-\xff");
        symlink(raw_target, mount.join("raw-link")).unwrap();
        assert_eq!(
            fs::read_link(mount.join("raw-link"))
                .unwrap()
                .as_os_str()
                .as_bytes(),
            b"target-\xff"
        );
        assert!(
            fs::read_dir(&mount)
                .unwrap()
                .any(|entry| entry.unwrap().file_name() == "raw-link")
        );

        session.unmount().unwrap();
        stop_mount_cleanup_watchdog(&cleanup_watchdog);
        hydrator.stop();
        git.close();
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "dispatch_tests.rs"]
mod dispatch_tests;
