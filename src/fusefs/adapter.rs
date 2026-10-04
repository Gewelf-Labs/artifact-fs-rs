use super::{Engine, ReadyGate, Resolver, merged::ResolvedNode};
use crate::model::{self, Error, ErrorKind, OpContext, RepoConfig};
use fuser::{
    BackgroundSession, Config, FileAttr, FileType, Filesystem, MountOption, ReplyAttr, ReplyCreate,
    ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, ReplyStatfs, ReplyWrite, Request,
    TimeOrNow,
};
use std::os::unix::ffi::OsStrExt;
use std::{
    collections::HashMap,
    ffi::OsStr,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::{Arc, Mutex},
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
}
struct OpenFile {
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
                },
            )])),
            paths: Mutex::new(HashMap::from([(root, ROOT)])),
            handles: Mutex::new(HashMap::new()),
            next_inode: Mutex::new(2),
            next_handle: Mutex::new(1),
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
                },
            );
        self.paths
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(path, id);
        id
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
        Ok((id, self.attrs(id)?))
    }
    fn git_file_contents(&self) -> Vec<u8> {
        let mut contents = b"gitdir: ".to_vec();
        contents.extend_from_slice(self.repo.git_dir.as_os_str().as_bytes());
        contents.push(b'\n');
        contents
    }
    fn handle_path(&self, fh: u64) -> Result<model::RepoPath, fuser::Errno> {
        self.handles
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&fh)
            .map(|h| h.path.clone())
            .ok_or(fuser::Errno::EBADF)
    }
    fn alloc_handle(
        &self,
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
        if parent == ROOT && name.as_bytes() == b".git" {
            let id = self.alloc(
                model::clean_path(b".git"),
                model::NodeType::File,
                0o644,
                self.resolver.generation(),
            );
            match self.attrs(id) {
                Ok(attr) => reply.entry(&ATTR_TTL, &attr, fuser::Generation(0)),
                Err(error) => reply.error(error),
            }
            return;
        }
        match self.insert_node(parent, name) {
            Ok((_ino, attr)) => reply.entry(&ATTR_TTL, &attr, fuser::Generation(0)),
            Err(e) => reply.error(e),
        }
    }
    fn forget(&self, _: &Request, _: fuser::INodeNo, _: u64) {}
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
        _fh: Option<fuser::FileHandle>,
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
        let result = (|| {
            let inode = self.inode(ino)?;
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
        let result = (|| {
            let path = self.path_child(parent, name)?;
            self.engine
                .mkdir(&OpContext::background(), path.as_bytes(), mode)
                .map_err(map_error)?;
            let id = self.alloc(path, model::NodeType::Dir, mode, self.resolver.generation());
            Ok((id, self.attrs(id)?))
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
            Ok(attr) => reply.entry(&ATTR_TTL, &attr, fuser::Generation(0)),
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
        let result = (|| {
            let from = self.path_child(parent, name)?;
            let to = self.path_child(newparent, newname)?;
            self.engine
                .rename(&OpContext::background(), from.as_bytes(), to.as_bytes())
                .map_err(map_error)?;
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
        _flags: i32,
        reply: ReplyCreate,
    ) {
        if let Err(error) = self.ready(false) {
            reply.error(error);
            return;
        }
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
                .base_cache_file(&OpContext::background(), path.as_bytes())
                .map_err(map_error)?;
            let fh = self.alloc_handle(path, pinned, generation, None);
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
    fn open(&self, _: &Request, ino: fuser::INodeNo, _flags: fuser::OpenFlags, reply: ReplyOpen) {
        if let Err(e) = self.ready(false) {
            reply.error(e);
            return;
        }
        match self.inode(ino) {
            Ok(i) => {
                let (pinned, generation, synthetic) = if i.path.as_bytes() == b".git" {
                    (None, -1, Some(self.git_file_contents()))
                } else {
                    match self
                        .engine
                        .base_cache_file(&OpContext::background(), i.path.as_bytes())
                    {
                        Ok((file, generation)) => (file, generation, None),
                        Err(error) => {
                            reply.error(map_error(error));
                            return;
                        }
                    }
                };
                let fh = self.alloc_handle(i.path, pinned, generation, synthetic);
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
        let result = (|| {
            let (file, path, synthetic) = {
                let handles = self.handles.lock().unwrap_or_else(|p| p.into_inner());
                let handle = handles.get(&fh.0).ok_or(fuser::Errno::EBADF)?;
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
        _ino: fuser::INodeNo,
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
        let result = self.handle_path(fh.0).and_then(|path| {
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
                handle.pinned = None;
                handle.generation = -1;
            }
        }
        match result {
            Ok(n) => reply.written(n as u32),
            Err(e) => reply.error(e),
        }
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
        let result = (|| {
            let inode = self.inode(ino)?;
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
        _: fuser::INodeNo,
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
        self.handles
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&fh.0);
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
        let result = self.handle_path(fh.0).and_then(|path| {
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
    let session = fuser::spawn_mount(
        ArtifactFuse::new(repo.clone(), resolver, engine, gate),
        &repo.mount_path,
        &config,
    )
    .map_err(Error::filesystem)?;
    Ok(MountedSession {
        session: Mutex::new(Some(session)),
    })
}

#[cfg(test)]
mod error_tests {
    use super::*;

    #[test]
    fn missing_path_errors_map_to_enoent() {
        let error = Error::filesystem(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert_eq!(map_error(error), fuser::Errno::ENOENT);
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

    fn test_repo(root: &Path, git_dir: &Path, mount_path: &Path) -> RepoConfig {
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
    fn production_adapter_mounts_reads_writes_symlinks_and_unmounts() {
        let fixture = GitFixture::new();
        fixture.write("hello.txt", b"hello from mount\n");
        fixture.commit_all("mount test files");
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
