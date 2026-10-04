//! SQLite metadata and backing-file store for writable overlay entries.
use crate::{
    meta::{self, DbPool},
    model::{
        self, BaseNode, Error, ErrorKind, OpContext, OverlayEntry, OverlayKind, OverlayStore,
        RepoConfig, RepoPath,
    },
};
use rusqlite::{OptionalExtension, Transaction, params};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS overlay_entries(path TEXT PRIMARY KEY,kind TEXT NOT NULL,backing_path TEXT,mode INTEGER NOT NULL,size_bytes INTEGER NOT NULL DEFAULT 0,mtime_unix_ns INTEGER NOT NULL,ctime_unix_ns INTEGER NOT NULL,source_oid TEXT,source_mode INTEGER NOT NULL DEFAULT 0,target_path TEXT); CREATE INDEX IF NOT EXISTS idx_overlay_kind ON overlay_entries(kind);";
const COLS: &str = "path,kind,backing_path,mode,size_bytes,mtime_unix_ns,ctime_unix_ns,source_oid,source_mode,target_path";
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RenamePublicationPoint {
    BeforeCommit,
    AfterCommit,
}

pub struct Store {
    db: DbPool,
    repo: RepoConfig,
    upper: PathBuf,
    mutation: Mutex<()>,
    #[cfg(test)]
    publication_hook: Option<Box<dyn Fn(RenamePublicationPoint) + Send + Sync>>,
}
impl Store {
    pub fn open(ctx: &OpContext, cfg: &RepoConfig) -> Result<Self, Error> {
        meta::check(ctx)?;
        let db = meta::open_db(&cfg.overlay_db_path)?;
        let setup = (|| {
            let mut c = db.get().map_err(meta::sql_error)?;
            meta::exec_migrations(&mut c, &[SCHEMA])?;
            ensure_schema(&c)?;
            Ok(())
        })();
        if let Err(e) = setup {
            drop(db);
            return Err(e);
        }
        let upper = cfg.overlay_dir.join("upper");
        fs::create_dir_all(&upper).map_err(Error::filesystem)?;
        Ok(Self {
            db,
            repo: cfg.clone(),
            upper,
            mutation: Mutex::new(()),
            #[cfg(test)]
            publication_hook: None,
        })
    }
    pub fn close(&self) -> Result<(), Error> {
        // r2d2 closes each connection when its final pool/lease owner drops.
        Ok(())
    }
    pub fn dirty_count(&self, ctx: &OpContext) -> Result<i64, Error> {
        meta::check(ctx)?;
        self.db
            .get()
            .map_err(meta::sql_error)?
            .query_row(
                "SELECT count(*) FROM overlay_entries WHERE kind<>'delete'",
                [],
                |r| r.get(0),
            )
            .map_err(meta::sql_error)
    }
    pub fn list_by_prefix(
        &self,
        ctx: &OpContext,
        prefix: &RepoPath,
    ) -> Result<Vec<OverlayEntry>, Error> {
        meta::check(ctx)?;
        let c = self.db.get().map_err(meta::sql_error)?;
        if prefix.as_bytes() == b"." {
            let mut s = c
                .prepare(&format!("SELECT {COLS} FROM overlay_entries ORDER BY path"))
                .map_err(meta::sql_error)?;
            let rows = s
                .query_map([], |r| scan_entry(r, &self.repo.id))
                .map_err(meta::sql_error)?;
            return rows.map(|x| x.map_err(meta::sql_error)).collect();
        }
        let bytes = prefix.as_bytes();
        let len = bytes.len() as i64;
        let mut s = c
            .prepare(&format!(
                "SELECT {COLS} FROM overlay_entries WHERE substr(CAST(path AS BLOB),1,?1)=CAST(?2 AS BLOB) AND substr(CAST(path AS BLOB),?3,1)=x'2f' ORDER BY path"
            ))
            .map_err(meta::sql_error)?;
        let rows = s
            .query_map(params![len, meta::text_bytes(bytes), len + 1], |r| {
                scan_entry(r, &self.repo.id)
            })
            .map_err(meta::sql_error)?;
        rows.map(|x| x.map_err(meta::sql_error)).collect()
    }
    pub fn list_all(&self, ctx: &OpContext) -> Result<Vec<OverlayEntry>, Error> {
        meta::check(ctx)?;
        let c = self.db.get().map_err(meta::sql_error)?;
        let mut s = c
            .prepare(&format!("SELECT {COLS} FROM overlay_entries ORDER BY path"))
            .map_err(meta::sql_error)?;
        let rows = s
            .query_map([], |r| scan_entry(r, &self.repo.id))
            .map_err(meta::sql_error)?;
        rows.map(|r| r.map_err(meta::sql_error)).collect()
    }
    fn lookup_inner(&self, path: &RepoPath) -> Result<Option<OverlayEntry>, Error> {
        let c = self.db.get().map_err(meta::sql_error)?;
        c.query_row(
            &format!("SELECT {COLS} FROM overlay_entries WHERE path=?"),
            [meta::text_bytes(path.as_bytes())],
            |r| scan_entry(r, &self.repo.id),
        )
        .optional()
        .map_err(meta::sql_error)
    }
    fn upsert(&self, e: &OverlayEntry) -> Result<(), Error> {
        let c = self.db.get().map_err(meta::sql_error)?;
        c.execute("INSERT INTO overlay_entries(path,kind,backing_path,mode,size_bytes,mtime_unix_ns,ctime_unix_ns,source_oid,source_mode,target_path) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) ON CONFLICT(path) DO UPDATE SET kind=excluded.kind,backing_path=excluded.backing_path,mode=excluded.mode,size_bytes=excluded.size_bytes,mtime_unix_ns=excluded.mtime_unix_ns,ctime_unix_ns=excluded.ctime_unix_ns,source_oid=excluded.source_oid,source_mode=excluded.source_mode,target_path=excluded.target_path",params![meta::text_bytes(e.path.as_bytes()),e.kind.as_str(),meta::path_text(&e.backing_path),e.mode as i64,e.size_bytes,e.mtime_unix_ns,e.ctime_unix_ns,e.source_oid,e.source_mode as i64,meta::text_bytes(&e.target_path)]).map_err(meta::sql_error)?;
        Ok(())
    }
    fn entry(&self, path: &RepoPath, kind: OverlayKind) -> OverlayEntry {
        OverlayEntry {
            repo_id: self.repo.id.clone(),
            path: path.clone(),
            kind,
            backing_path: PathBuf::new(),
            mode: 0,
            size_bytes: 0,
            mtime_unix_ns: now_ns(),
            ctime_unix_ns: now_ns(),
            source_oid: String::new(),
            source_mode: 0,
            target_path: Vec::new(),
        }
    }
    fn new_backing(&self, dir: bool) -> Result<PathBuf, Error> {
        if dir {
            let p = self.upper.join(format!("entry-{}", unique()));
            fs::create_dir(&p).map_err(Error::filesystem)?;
            Ok(p)
        } else {
            let p = self.upper.join(format!("entry-{}", unique()));
            OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&p)
                .map_err(Error::filesystem)?;
            Ok(p)
        }
    }
    fn rename_under_lock(
        &self,
        ctx: &OpContext,
        old: &RepoPath,
        new: &RepoPath,
    ) -> Result<(), Error> {
        self.rename_under_lock_with_snapshot_hook(ctx, old, new, || {})
    }
    fn rename_under_lock_with_snapshot_hook<F>(
        &self,
        ctx: &OpContext,
        old: &RepoPath,
        new: &RepoPath,
        after_snapshot: F,
    ) -> Result<(), Error>
    where
        F: FnOnce(),
    {
        meta::check(ctx)?;
        let mut e = self
            .lookup_inner(old)?
            .filter(|v| !v.is_deleted())
            .ok_or_else(not_found)?;
        if old == new {
            return Ok(());
        }
        if e.kind == OverlayKind::Mkdir {
            return self.rename_tree_under_lock(ctx, old, new, &[], &[]);
        }
        let previous = e.clone();
        let replaced = self.lookup_inner(new)?;
        after_snapshot();
        let (write_whiteout, source_target) = match e.kind {
            OverlayKind::Create => {
                e.target_path.clear();
                e.source_oid.clear();
                e.source_mode = 0;
                (false, old.as_bytes().to_vec())
            }
            OverlayKind::Symlink => {
                let tracked = !e.source_oid.is_empty();
                e.source_oid.clear();
                e.source_mode = 0;
                (tracked, old.as_bytes().to_vec())
            }
            OverlayKind::Rename => (
                true,
                if e.target_path.is_empty() {
                    old.as_bytes().to_vec()
                } else {
                    e.target_path.clone()
                },
            ),
            _ => (true, old.as_bytes().to_vec()),
        };
        if e.kind != OverlayKind::Create && e.kind != OverlayKind::Symlink {
            e.kind = OverlayKind::Rename;
            e.target_path = source_target.clone();
        }
        e.path = new.clone();
        e.ctime_unix_ns = now_ns();
        let mut c = self.db.get().map_err(meta::sql_error)?;
        let tx = c
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(meta::sql_error)?;
        let current_source = tx
            .query_row(
                &format!("SELECT {COLS} FROM overlay_entries WHERE path=?"),
                [meta::text_bytes(old.as_bytes())],
                |r| scan_entry(r, &self.repo.id),
            )
            .optional()
            .map_err(meta::sql_error)?;
        let current_destination = tx
            .query_row(
                &format!("SELECT {COLS} FROM overlay_entries WHERE path=?"),
                [meta::text_bytes(new.as_bytes())],
                |r| scan_entry(r, &self.repo.id),
            )
            .optional()
            .map_err(meta::sql_error)?;
        if current_source.as_ref() != Some(&previous) || current_destination != replaced {
            return Err(Error::repo_changed(
                "overlay source or destination changed during rename",
            ));
        }
        tx.execute(
            "DELETE FROM overlay_entries WHERE path=?",
            [meta::text_bytes(old.as_bytes())],
        )
        .map_err(meta::sql_error)?;
        tx.execute(
            "DELETE FROM overlay_entries WHERE path=?",
            [meta::text_bytes(new.as_bytes())],
        )
        .map_err(meta::sql_error)?;
        insert_tx(&tx, &e)?;
        if write_whiteout {
            let mut gone = self.entry(old, OverlayKind::Delete);
            gone.target_path = source_target;
            insert_tx(&tx, &gone)?;
        }
        #[cfg(test)]
        if let Some(hook) = &self.publication_hook {
            hook(RenamePublicationPoint::BeforeCommit);
        }
        tx.commit().map_err(meta::sql_error)?;
        #[cfg(test)]
        if let Some(hook) = &self.publication_hook {
            hook(RenamePublicationPoint::AfterCommit);
        }
        if let Some(dst) = replaced {
            if dst.backing_path != previous.backing_path && !dst.backing_path.as_os_str().is_empty()
            {
                let _ = remove_path(&dst.backing_path);
            }
        }
        Ok(())
    }
    fn rename_tree_under_lock(
        &self,
        ctx: &OpContext,
        old: &RepoPath,
        new: &RepoPath,
        source_base: &[RepoPath],
        destination_base: &[RepoPath],
    ) -> Result<(), Error> {
        self.rename_tree_under_lock_with_snapshot_hook(
            ctx,
            old,
            new,
            source_base,
            destination_base,
            || {},
        )
    }
    fn rename_tree_under_lock_with_snapshot_hook<F>(
        &self,
        ctx: &OpContext,
        old: &RepoPath,
        new: &RepoPath,
        source_base: &[RepoPath],
        destination_base: &[RepoPath],
        after_snapshot: F,
    ) -> Result<(), Error>
    where
        F: FnOnce(),
    {
        meta::check(ctx)?;
        let all = self.list_all(ctx)?;
        let under = |candidate: &[u8], root: &[u8]| {
            candidate == root
                || (candidate.starts_with(root) && candidate.get(root.len()) == Some(&b'/'))
        };
        let source: Vec<_> = all
            .iter()
            .filter(|e| under(e.path.as_bytes(), old.as_bytes()))
            .cloned()
            .collect();
        let root = source
            .iter()
            .find(|e| e.path == *old && !e.is_deleted())
            .ok_or_else(not_found)?;
        if root.kind != OverlayKind::Mkdir {
            return Err(Error::filesystem(std::io::Error::from(
                std::io::ErrorKind::InvalidInput,
            )));
        }
        if old == new {
            return Ok(());
        }
        if old.as_bytes() == b"."
            || new.as_bytes() == b"."
            || under(new.as_bytes(), old.as_bytes())
            || under(old.as_bytes(), new.as_bytes())
        {
            return Err(Error::filesystem(std::io::Error::from(
                std::io::ErrorKind::InvalidInput,
            )));
        }
        let destination: Vec<_> = all
            .iter()
            .filter(|e| under(e.path.as_bytes(), new.as_bytes()))
            .cloned()
            .collect();
        for entry in &destination {
            if entry.is_deleted() || (entry.path == *new && entry.kind == OverlayKind::Mkdir) {
                continue;
            }
            return Err(Error::filesystem(std::io::Error::from(
                std::io::ErrorKind::AlreadyExists,
            )));
        }
        let tracked: Vec<_> = source_base
            .iter()
            .filter(|p| under(p.as_bytes(), old.as_bytes()))
            .cloned()
            .collect();
        let replaced: Vec<_> = destination_base
            .iter()
            .filter(|p| p.as_bytes().starts_with(&[new.as_bytes(), b"/"].concat()))
            .cloned()
            .collect();
        let now = now_ns();
        let mut moved = Vec::new();
        for mut entry in source.iter().filter(|e| !e.is_deleted()).cloned() {
            let original = entry.path.as_bytes().to_vec();
            let mut translated = new.as_bytes().to_vec();
            translated.extend_from_slice(&original[old.as_bytes().len()..]);
            entry.path = model::clean_path(&translated);
            entry.ctime_unix_ns = now;
            if tracked.iter().any(|p| p.as_bytes() == original) {
                if entry.kind == OverlayKind::Modify {
                    entry.kind = OverlayKind::Rename;
                    if entry.target_path.is_empty() {
                        entry.target_path = original;
                    }
                }
                if entry.kind == OverlayKind::Symlink {
                    entry.source_oid.clear();
                    entry.source_mode = 0;
                }
            }
            if entry.kind == OverlayKind::Mkdir
                && entry.mode & 0o170000 == 0o40000
                && entry.mode & 0o777 == 0
            {
                entry.mode = 0o755;
                if !entry.backing_path.as_os_str().is_empty() {
                    set_path_mode(&entry.backing_path, entry.mode).map_err(Error::filesystem)?;
                }
            }
            moved.push(entry);
        }
        let moved_paths: std::collections::HashSet<Vec<u8>> =
            moved.iter().map(|e| e.path.as_bytes().to_vec()).collect();
        after_snapshot();
        let mut c = self.db.get().map_err(meta::sql_error)?;
        let tx = c
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(meta::sql_error)?;
        let current_entries = {
            let mut statement = tx
                .prepare(&format!("SELECT {COLS} FROM overlay_entries ORDER BY path"))
                .map_err(meta::sql_error)?;
            let rows = statement
                .query_map([], |row| scan_entry(row, &self.repo.id))
                .map_err(meta::sql_error)?;
            rows.map(|row| row.map_err(meta::sql_error))
                .collect::<Result<Vec<_>, _>>()?
        };
        let current_source: Vec<_> = current_entries
            .iter()
            .filter(|entry| under(entry.path.as_bytes(), old.as_bytes()))
            .cloned()
            .collect();
        let current_destination: Vec<_> = current_entries
            .iter()
            .filter(|entry| under(entry.path.as_bytes(), new.as_bytes()))
            .cloned()
            .collect();
        if current_source != source || current_destination != destination {
            return Err(Error::repo_changed(
                "overlay source or destination tree changed during rename",
            ));
        }
        let mut old_rows = std::collections::HashSet::new();
        for e in source.iter().chain(destination.iter()) {
            old_rows.insert(e.path.as_bytes().to_vec());
        }
        for path in old_rows {
            tx.execute(
                "DELETE FROM overlay_entries WHERE path=?",
                [meta::text_bytes(&path)],
            )
            .map_err(meta::sql_error)?;
        }
        for e in &moved {
            insert_tx(&tx, e)?;
        }
        for path in &tracked {
            let mut e = self.entry(path, OverlayKind::Delete);
            e.target_path = path.as_bytes().to_vec();
            insert_tx(&tx, &e)?;
        }
        for path in &replaced {
            if !moved_paths.contains(path.as_bytes()) {
                let mut e = self.entry(path, OverlayKind::Delete);
                e.target_path = path.as_bytes().to_vec();
                insert_tx(&tx, &e)?;
            }
        }
        tx.commit().map_err(meta::sql_error)?;
        let moved_backings: std::collections::HashSet<PathBuf> =
            moved.iter().map(|e| e.backing_path.clone()).collect();
        for e in destination {
            if !e.backing_path.as_os_str().is_empty() && !moved_backings.contains(&e.backing_path) {
                let _ = remove_path(&e.backing_path);
            }
        }
        Ok(())
    }
}
impl OverlayStore for Store {
    fn get(&self, path: &RepoPath) -> Option<OverlayEntry> {
        self.lookup_inner(path).ok().flatten()
    }
    fn lookup(&self, ctx: &OpContext, path: &RepoPath) -> Result<Option<OverlayEntry>, Error> {
        meta::check(ctx)?;
        self.lookup_inner(&model::clean_path(path.as_bytes()))
    }
    fn dirty_count(&self, ctx: &OpContext) -> Result<i64, Error> {
        Store::dirty_count(self, ctx)
    }
    fn ensure_copy_on_write(
        &self,
        ctx: &OpContext,
        repo: &RepoConfig,
        path: &RepoPath,
        base: &BaseNode,
    ) -> Result<OverlayEntry, Error> {
        let src = if base.object_oid.is_empty() {
            None
        } else {
            Some(
                File::open(repo.blob_cache_dir.join(&base.object_oid))
                    .map_err(Error::filesystem)?,
            )
        };
        match src.as_ref() {
            Some(f) => self.ensure_copy_on_write_from(ctx, repo, path, base, f),
            None => {
                let empty = self.new_backing(false)?;
                let f = File::open(&empty).map_err(Error::filesystem)?;
                let result = self.ensure_copy_on_write_from(ctx, repo, path, base, &f);
                let _ = fs::remove_file(empty);
                result
            }
        }
    }
    fn ensure_copy_on_write_from(
        &self,
        ctx: &OpContext,
        _repo: &RepoConfig,
        path: &RepoPath,
        base: &BaseNode,
        src: &File,
    ) -> Result<OverlayEntry, Error> {
        meta::check(ctx)?;
        let _g = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let path = model::clean_path(path.as_bytes());
        if let Some(e) = self.lookup_inner(&path)? {
            if !e.is_deleted() {
                return Ok(e);
            }
        }
        let mut e = self.entry(
            &path,
            if base.node_type == model::NodeType::Symlink {
                OverlayKind::Symlink
            } else {
                OverlayKind::Modify
            },
        );
        e.mode = base.mode;
        e.source_oid = base.object_oid.clone();
        e.source_mode = base.mode;
        if base.node_type == model::NodeType::Symlink {
            let mut buf = vec![0; model::MAX_SYMLINK_TARGET_BYTES + 1];
            let n = read_at(src, &mut buf, 0).map_err(Error::filesystem)?;
            buf.truncate(n);
            if n > model::MAX_SYMLINK_TARGET_BYTES {
                return Err(Error::new(ErrorKind::Other, "symlink target too long"));
            }
            e.target_path = buf;
            e.size_bytes = n as i64;
        } else {
            let dest = self.new_backing(false)?;
            let result = (|| {
                let mut f = OpenOptions::new()
                    .write(true)
                    .open(&dest)
                    .map_err(Error::filesystem)?;
                let mut offset = 0u64;
                let mut buf = [0u8; 65536];
                loop {
                    let n = read_at(src, &mut buf, offset).map_err(Error::filesystem)?;
                    if n == 0 {
                        break;
                    }
                    f.write_all(&buf[..n]).map_err(Error::filesystem)?;
                    offset += n as u64;
                }
                set_mode(&f, base.mode).map_err(Error::filesystem)?;
                f.sync_all().map_err(Error::filesystem)?;
                e.backing_path = dest.clone();
                e.size_bytes = offset as i64;
                Ok(())
            })();
            if let Err(err) = result {
                let _ = fs::remove_file(&dest);
                return Err(err);
            }
        }
        self.upsert(&e)?;
        Ok(e)
    }
    fn create_file(
        &self,
        ctx: &OpContext,
        path: &RepoPath,
        mode: u32,
    ) -> Result<OverlayEntry, Error> {
        meta::check(ctx)?;
        let _guard = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let p = model::clean_path(path.as_bytes());
        let backing = self.new_backing(false)?;
        let mut e = self.entry(&p, OverlayKind::Create);
        e.backing_path = backing.clone();
        e.mode = mode;
        if let Err(err) = set_path_mode(&backing, mode) {
            let _ = fs::remove_file(&backing);
            return Err(Error::filesystem(err));
        }
        if let Err(err) = self.upsert(&e) {
            let _ = fs::remove_file(backing);
            return Err(err);
        }
        Ok(e)
    }
    fn create_symlink(
        &self,
        ctx: &OpContext,
        path: &RepoPath,
        target: &[u8],
    ) -> Result<OverlayEntry, Error> {
        meta::check(ctx)?;
        let _guard = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        if target.len() > model::MAX_SYMLINK_TARGET_BYTES {
            return Err(Error::new(ErrorKind::Other, "symlink target too long"));
        }
        let p = model::clean_path(path.as_bytes());
        let mut e = self.entry(&p, OverlayKind::Symlink);
        e.mode = 0o120000;
        e.size_bytes = target.len() as i64;
        e.target_path = target.to_vec();
        self.upsert(&e)?;
        Ok(e)
    }
    fn write_file(
        &self,
        ctx: &OpContext,
        path: &RepoPath,
        offset: i64,
        data: &[u8],
    ) -> Result<usize, Error> {
        meta::check(ctx)?;
        let _guard = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        if offset < 0 {
            return Err(Error::filesystem(std::io::Error::from(
                std::io::ErrorKind::InvalidInput,
            )));
        }
        let mut e = self
            .lookup_inner(&model::clean_path(path.as_bytes()))?
            .filter(|e| !e.is_deleted())
            .ok_or_else(not_found)?;
        let mut f = OpenOptions::new()
            .write(true)
            .open(&e.backing_path)
            .map_err(Error::filesystem)?;
        f.seek(SeekFrom::Start(offset as u64))
            .map_err(Error::filesystem)?;
        f.write_all(data).map_err(Error::filesystem)?;
        e.size_bytes = f.metadata().map_err(Error::filesystem)?.len() as i64;
        e.mtime_unix_ns = now_ns();
        e.ctime_unix_ns = e.mtime_unix_ns;
        if e.kind != OverlayKind::Create {
            e.kind = OverlayKind::Modify
        }
        self.upsert(&e)?;
        Ok(data.len())
    }
    fn sync_file(&self, ctx: &OpContext, path: &RepoPath) -> Result<(), Error> {
        meta::check(ctx)?;
        let _guard = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let e = self
            .lookup_inner(&model::clean_path(path.as_bytes()))?
            .filter(|e| !e.is_deleted())
            .ok_or_else(not_found)?;
        OpenOptions::new()
            .read(true)
            .write(true)
            .open(e.backing_path)
            .map_err(Error::filesystem)?
            .sync_all()
            .map_err(Error::filesystem)?;
        sync_upper_directory(&self.upper).map_err(Error::filesystem)
    }
    fn truncate(&self, ctx: &OpContext, path: &RepoPath, size: i64) -> Result<(), Error> {
        meta::check(ctx)?;
        let _guard = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let mut e = self
            .lookup_inner(&model::clean_path(path.as_bytes()))?
            .filter(|e| !e.is_deleted())
            .ok_or_else(not_found)?;
        if size < 0 {
            return Err(Error::filesystem(std::io::Error::from(
                std::io::ErrorKind::InvalidInput,
            )));
        }
        let f = OpenOptions::new()
            .write(true)
            .open(&e.backing_path)
            .map_err(Error::filesystem)?;
        f.set_len(size as u64).map_err(Error::filesystem)?;
        e.size_bytes = size;
        e.mtime_unix_ns = now_ns();
        e.ctime_unix_ns = e.mtime_unix_ns;
        if e.kind != OverlayKind::Create {
            e.kind = OverlayKind::Modify
        }
        self.upsert(&e)
    }
    fn remove(&self, ctx: &OpContext, path: &RepoPath) -> Result<(), Error> {
        meta::check(ctx)?;
        let _guard = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let p = model::clean_path(path.as_bytes());
        let old = self.lookup_inner(&p)?;
        let e = self.entry(&p, OverlayKind::Delete);
        self.upsert(&e)?;
        if let Some(old) = old {
            if !old.backing_path.as_os_str().is_empty() {
                let _ = remove_path(&old.backing_path);
            }
        }
        Ok(())
    }
    fn rename(&self, ctx: &OpContext, old: &RepoPath, new: &RepoPath) -> Result<(), Error> {
        let _g = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        self.rename_under_lock(
            ctx,
            &model::clean_path(old.as_bytes()),
            &model::clean_path(new.as_bytes()),
        )
    }
    fn rename_tree(
        &self,
        ctx: &OpContext,
        old: &RepoPath,
        new: &RepoPath,
        source: &[RepoPath],
        dest: &[RepoPath],
    ) -> Result<(), Error> {
        let _g = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        self.rename_tree_under_lock(
            ctx,
            &model::clean_path(old.as_bytes()),
            &model::clean_path(new.as_bytes()),
            source,
            dest,
        )
    }
    fn rename_and_mark_modified_from_base(
        &self,
        ctx: &OpContext,
        old: &RepoPath,
        new: &RepoPath,
        oid: &str,
        mode: u32,
    ) -> Result<(), Error> {
        meta::check(ctx)?;
        let _guard = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let old = model::clean_path(old.as_bytes());
        let new = model::clean_path(new.as_bytes());
        let mut entry = self
            .lookup_inner(&old)?
            .filter(|e| !e.is_deleted())
            .ok_or_else(not_found)?;
        let kind = if entry.kind == OverlayKind::Symlink {
            OverlayKind::Symlink
        } else {
            OverlayKind::Modify
        };
        if old == new {
            entry.kind = kind;
            entry.source_oid = oid.to_owned();
            entry.source_mode = mode;
            if kind != OverlayKind::Symlink {
                entry.target_path.clear();
            }
            return self.upsert(&entry);
        }
        let previous_source = !entry.source_oid.is_empty();
        let replaced = self.lookup_inner(&new)?;
        entry.path = new.clone();
        entry.kind = kind;
        entry.source_oid = oid.to_owned();
        entry.source_mode = mode;
        entry.ctime_unix_ns = now_ns();
        if kind != OverlayKind::Symlink {
            entry.target_path.clear();
        }
        let mut c = self.db.get().map_err(meta::sql_error)?;
        let tx = c.transaction().map_err(meta::sql_error)?;
        tx.execute(
            "DELETE FROM overlay_entries WHERE path=?",
            [meta::text_bytes(old.as_bytes())],
        )
        .map_err(meta::sql_error)?;
        tx.execute(
            "DELETE FROM overlay_entries WHERE path=?",
            [meta::text_bytes(new.as_bytes())],
        )
        .map_err(meta::sql_error)?;
        insert_tx(&tx, &entry)?;
        if kind == OverlayKind::Symlink && previous_source {
            let mut whiteout = self.entry(&old, OverlayKind::Delete);
            whiteout.target_path = old.as_bytes().to_vec();
            insert_tx(&tx, &whiteout)?;
        }
        tx.commit().map_err(meta::sql_error)?;
        if let Some(replaced) = replaced {
            if replaced.backing_path != entry.backing_path
                && !replaced.backing_path.as_os_str().is_empty()
            {
                let _ = remove_path(&replaced.backing_path);
            }
        }
        Ok(())
    }

    fn mkdir(&self, ctx: &OpContext, path: &RepoPath, mode: u32) -> Result<(), Error> {
        meta::check(ctx)?;
        let _guard = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let p = model::clean_path(path.as_bytes());
        let backing = self.new_backing(true)?;
        let mut e = self.entry(&p, OverlayKind::Mkdir);
        e.backing_path = backing.clone();
        e.mode = if mode & 0o170000 == 0o40000 && mode & 0o777 == 0 {
            0o755
        } else {
            mode
        };
        if let Err(err) = set_path_mode(&backing, e.mode) {
            let _ = fs::remove_dir(&backing);
            return Err(Error::filesystem(err));
        }
        if let Err(x) = self.upsert(&e) {
            let _ = fs::remove_dir(backing);
            return Err(x);
        }
        Ok(())
    }
    fn set_mode(&self, ctx: &OpContext, path: &RepoPath, mode: u32) -> Result<(), Error> {
        meta::check(ctx)?;
        let _guard = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let mut e = self
            .lookup_inner(&model::clean_path(path.as_bytes()))?
            .filter(|e| !e.is_deleted())
            .ok_or_else(not_found)?;
        e.mode = (e.mode & !0o777) | (mode & 0o777);
        if !e.backing_path.as_os_str().is_empty() {
            set_path_mode(&e.backing_path, e.mode).map_err(Error::filesystem)?
        }
        e.ctime_unix_ns = now_ns();
        self.upsert(&e)
    }
    fn set_mtime(&self, ctx: &OpContext, path: &RepoPath, time: SystemTime) -> Result<(), Error> {
        meta::check(ctx)?;
        let _guard = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let mut e = self
            .lookup_inner(&model::clean_path(path.as_bytes()))?
            .ok_or_else(not_found)?;
        if e.kind == OverlayKind::Mkdir && e.mode & 0o170000 == 0o40000 && e.mode & 0o777 == 0 {
            e.mode = 0o755;
            set_path_mode(&e.backing_path, e.mode).map_err(Error::filesystem)?;
        }
        e.mtime_unix_ns = system_ns(time);
        e.ctime_unix_ns = now_ns();
        self.upsert(&e)
    }
    fn reconcile(
        &self,
        ctx: &OpContext,
        lookup: &dyn Fn(&RepoPath) -> Option<BaseNode>,
    ) -> Result<(), Error> {
        self.reconcile_checked(ctx, &|p| Ok(lookup(p)))
    }
    fn reconcile_checked(
        &self,
        ctx: &OpContext,
        lookup: &dyn Fn(&RepoPath) -> Result<Option<BaseNode>, Error>,
    ) -> Result<(), Error> {
        meta::check(ctx)?;
        let _guard = self.mutation.lock().unwrap_or_else(|e| e.into_inner());
        let entries = self.list_all(ctx)?;
        let mut removals: Vec<OverlayEntry> = Vec::new();
        let mut updates: Vec<(OverlayEntry, OverlayEntry)> = Vec::new();
        let mut stale_sources: std::collections::HashSet<Vec<u8>> =
            std::collections::HashSet::new();

        for entry in &entries {
            meta::check(ctx)?;
            match entry.kind {
                OverlayKind::Modify => {
                    let base = lookup(&entry.path)?;
                    if let Some(base) = base {
                        if entry.source_oid != base.object_oid || entry.source_mode != base.mode {
                            if entry_matches_base(entry, &base)? {
                                removals.push(entry.clone());
                            } else {
                                let mut after = entry.clone();
                                after.source_oid = base.object_oid;
                                after.source_mode = base.mode;
                                updates.push((entry.clone(), after));
                            }
                        }
                    } else {
                        let mut after = entry.clone();
                        after.kind = OverlayKind::Create;
                        after.source_oid.clear();
                        after.source_mode = 0;
                        updates.push((entry.clone(), after));
                    }
                }
                OverlayKind::Rename => {
                    let destination = lookup(&entry.path)?;
                    let source_path = if entry.target_path.is_empty() {
                        entry.path.clone()
                    } else {
                        model::clean_path(&entry.target_path)
                    };
                    let source = lookup(&source_path)?;
                    if let (Some(destination), None) = (&destination, &source) {
                        if entry_matches_base(entry, destination)? {
                            removals.push(entry.clone());
                            stale_sources.insert(entry.target_path.clone());
                            continue;
                        }
                    }
                    if let Some(source) = source {
                        if entry.source_oid != source.object_oid || entry.source_mode != source.mode
                        {
                            let mut after = entry.clone();
                            after.source_oid = source.object_oid;
                            after.source_mode = source.mode;
                            updates.push((entry.clone(), after));
                        }
                    } else {
                        let mut after = entry.clone();
                        if let Some(destination) = destination {
                            after.kind = OverlayKind::Modify;
                            after.source_oid = destination.object_oid;
                            after.source_mode = destination.mode;
                        } else {
                            after.kind = OverlayKind::Create;
                            after.source_oid.clear();
                            after.source_mode = 0;
                        }
                        after.target_path.clear();
                        updates.push((entry.clone(), after));
                        stale_sources.insert(source_path.as_bytes().to_vec());
                    }
                }
                _ => {}
            }
        }

        for entry in &entries {
            meta::check(ctx)?;
            let base = lookup(&entry.path)?;
            match entry.kind {
                OverlayKind::Delete => {
                    let stale = stale_sources.contains(entry.path.as_bytes())
                        || stale_sources.contains(&entry.target_path);
                    if (!entry.target_path.is_empty() && entry.path.as_bytes() != entry.target_path)
                        || stale
                        || base.is_none()
                    {
                        removals.push(entry.clone());
                    }
                }
                OverlayKind::Create => {
                    if let Some(base) = base {
                        if entry_matches_base(entry, &base)? {
                            removals.push(entry.clone());
                        } else {
                            let mut after = entry.clone();
                            after.kind = OverlayKind::Modify;
                            after.source_oid = base.object_oid;
                            after.source_mode = base.mode;
                            updates.push((entry.clone(), after));
                        }
                    }
                }
                OverlayKind::Mkdir => {
                    if base.is_some_and(|node| node.node_type == model::NodeType::Dir) {
                        removals.push(entry.clone());
                    }
                }
                OverlayKind::Symlink => {
                    if let Some(base) =
                        base.filter(|node| node.node_type == model::NodeType::Symlink)
                    {
                        if entry_matches_base(entry, &base)? {
                            removals.push(entry.clone());
                        } else if entry.source_oid != base.object_oid
                            || entry.source_mode != base.mode
                        {
                            let mut after = entry.clone();
                            after.source_oid = base.object_oid;
                            after.source_mode = base.mode;
                            updates.push((entry.clone(), after));
                        }
                    }
                }
                _ => {}
            }
        }

        if removals.is_empty() && updates.is_empty() {
            return Ok(());
        }
        let mut c = self.db.get().map_err(meta::sql_error)?;
        let tx = c.transaction().map_err(meta::sql_error)?;
        let mut removed_after_commit = Vec::new();
        {
            let mut statement = tx.prepare(
                "DELETE FROM overlay_entries WHERE path=?1 AND kind=?2 AND source_oid=?3 AND source_mode=?4 AND mode=?5 AND mtime_unix_ns=?6 AND ctime_unix_ns=?7",
            ).map_err(meta::sql_error)?;
            for entry in &removals {
                let count = statement
                    .execute(params![
                        meta::text_bytes(entry.path.as_bytes()),
                        entry.kind.as_str(),
                        entry.source_oid,
                        entry.source_mode as i64,
                        entry.mode as i64,
                        entry.mtime_unix_ns,
                        entry.ctime_unix_ns
                    ])
                    .map_err(meta::sql_error)?;
                if count > 0 {
                    removed_after_commit.push(entry.clone());
                }
            }
        }
        {
            let mut statement = tx.prepare(
                "UPDATE overlay_entries SET kind=?1,source_oid=?2,source_mode=?3,target_path=?4 WHERE path=?5 AND kind=?6 AND source_oid=?7 AND source_mode=?8 AND mode=?9 AND mtime_unix_ns=?10 AND ctime_unix_ns=?11",
            ).map_err(meta::sql_error)?;
            for (before, after) in updates {
                statement
                    .execute(params![
                        after.kind.as_str(),
                        after.source_oid,
                        after.source_mode as i64,
                        meta::text_bytes(&after.target_path),
                        meta::text_bytes(before.path.as_bytes()),
                        before.kind.as_str(),
                        before.source_oid,
                        before.source_mode as i64,
                        before.mode as i64,
                        before.mtime_unix_ns,
                        before.ctime_unix_ns
                    ])
                    .map_err(meta::sql_error)?;
            }
        }
        tx.commit().map_err(meta::sql_error)?;
        removed_after_commit.sort_by(|a, b| a.path.cmp(&b.path));
        for entry in removed_after_commit.into_iter().rev() {
            if !entry.backing_path.as_os_str().is_empty() {
                let _ = remove_path(&entry.backing_path);
            }
        }
        Ok(())
    }
    fn list_by_prefix(
        &self,
        ctx: &OpContext,
        prefix: &RepoPath,
    ) -> Result<Vec<OverlayEntry>, Error> {
        Store::list_by_prefix(self, ctx, prefix)
    }
}

fn ensure_schema(c: &rusqlite::Connection) -> Result<(), Error> {
    let mut s = c
        .prepare("PRAGMA table_info(overlay_entries)")
        .map_err(meta::sql_error)?;
    let rows = s
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(meta::sql_error)?;
    let mut cols = std::collections::HashSet::new();
    for r in rows {
        cols.insert(r.map_err(meta::sql_error)?);
    }
    if !cols.contains("ctime_unix_ns") {
        c.execute(
            "ALTER TABLE overlay_entries ADD COLUMN ctime_unix_ns INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(meta::sql_error)?;
    }
    if !cols.contains("source_mode") {
        c.execute(
            "ALTER TABLE overlay_entries ADD COLUMN source_mode INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(meta::sql_error)?;
        c.execute(
            "UPDATE overlay_entries SET source_mode=mode WHERE source_oid<>''",
            [],
        )
        .map_err(meta::sql_error)?;
    }
    // Go scans backing_path into string. Preserve its empty-TEXT convention,
    // including databases written by Rust before this representation was fixed.
    c.execute(
        "UPDATE overlay_entries SET backing_path='' WHERE backing_path IS NULL",
        [],
    )
    .map_err(meta::sql_error)?;
    c.execute(
        "UPDATE overlay_entries SET ctime_unix_ns=? WHERE ctime_unix_ns=0",
        [now_ns()],
    )
    .map_err(meta::sql_error)?;
    Ok(())
}
fn scan_entry(r: &rusqlite::Row<'_>, id: &model::RepoId) -> rusqlite::Result<OverlayEntry> {
    let path = r.get_ref(0)?.as_bytes()?.to_vec();
    let k: String = r.get(1)?;
    let target = match r.get_ref(9)? {
        rusqlite::types::ValueRef::Null => Vec::new(),
        value => value.as_bytes()?.to_vec(),
    };
    Ok(OverlayEntry {
        repo_id: id.clone(),
        path: model::clean_path(&path),
        kind: match k.as_str() {
            "create" => OverlayKind::Create,
            "modify" => OverlayKind::Modify,
            "delete" => OverlayKind::Delete,
            "rename" => OverlayKind::Rename,
            "mkdir" => OverlayKind::Mkdir,
            "symlink" => OverlayKind::Symlink,
            _ => OverlayKind::Modify,
        },
        backing_path: match r.get_ref(2)? {
            rusqlite::types::ValueRef::Null => PathBuf::new(),
            value => meta::path_from_text(value.as_bytes()?),
        },
        mode: r.get::<_, i64>(3)? as u32,
        size_bytes: r.get(4)?,
        mtime_unix_ns: r.get(5)?,
        ctime_unix_ns: r.get(6)?,
        source_oid: r.get::<_, Option<String>>(7)?.unwrap_or_default(),
        source_mode: r.get::<_, i64>(8)? as u32,
        target_path: target,
    })
}
fn insert_tx(tx: &Transaction<'_>, e: &OverlayEntry) -> Result<(), Error> {
    tx.execute("INSERT INTO overlay_entries(path,kind,backing_path,mode,size_bytes,mtime_unix_ns,ctime_unix_ns,source_oid,source_mode,target_path) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",params![meta::text_bytes(e.path.as_bytes()),e.kind.as_str(),meta::path_text(&e.backing_path),e.mode as i64,e.size_bytes,e.mtime_unix_ns,e.ctime_unix_ns,e.source_oid,e.source_mode as i64,meta::text_bytes(&e.target_path)]).map_err(meta::sql_error)?;
    Ok(())
}
fn entry_matches_base(entry: &OverlayEntry, base: &BaseNode) -> Result<bool, Error> {
    if base.mode != 0 && entry.mode & 0o777 != base.mode & 0o777 {
        return Ok(false);
    }
    if entry.kind == OverlayKind::Symlink {
        return blob_matches_bytes(&entry.target_path, &base.object_oid);
    }
    if entry.backing_path.as_os_str().is_empty() {
        return Ok(false);
    }
    let file = File::open(&entry.backing_path).map_err(Error::filesystem)?;
    let size = file.metadata().map_err(Error::filesystem)?.len();
    blob_matches_reader(file, size, &base.object_oid)
}
fn blob_matches_bytes(bytes: &[u8], oid: &str) -> Result<bool, Error> {
    blob_matches_reader(std::io::Cursor::new(bytes), bytes.len() as u64, oid)
}
fn blob_matches_reader(mut reader: impl Read, size: u64, oid: &str) -> Result<bool, Error> {
    let header = format!("blob {size}\0");
    let mut buffer = [0u8; 64 * 1024];
    let digest = match oid.len() {
        40 => {
            let mut hash = Sha1::new();
            hash.update(header.as_bytes());
            loop {
                let n = reader.read(&mut buffer).map_err(Error::filesystem)?;
                if n == 0 {
                    break;
                }
                hash.update(&buffer[..n]);
            }
            hash.finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        }
        64 => {
            let mut hash = Sha256::new();
            hash.update(header.as_bytes());
            loop {
                let n = reader.read(&mut buffer).map_err(Error::filesystem)?;
                if n == 0 {
                    break;
                }
                hash.update(&buffer[..n]);
            }
            hash.finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        }
        _ => return Ok(false),
    };
    Ok(digest.eq_ignore_ascii_case(oid))
}

fn remove_path(path: &Path) -> std::io::Result<()> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}
#[cfg(unix)]
fn sync_upper_directory(path: &Path) -> std::io::Result<()> {
    File::open(path)?.sync_all()
}
#[cfg(not(unix))]
fn sync_upper_directory(_: &Path) -> std::io::Result<()> {
    Ok(())
}

fn now_ns() -> i64 {
    system_ns(SystemTime::now())
}
fn system_ns(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .min(i64::MAX as u128) as i64
}
fn unique() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}
fn not_found() -> Error {
    Error::filesystem(std::io::Error::from(std::io::ErrorKind::NotFound))
}
#[cfg(unix)]
use std::os::unix::{fs::FileExt, fs::PermissionsExt};
#[cfg(windows)]
use std::os::windows::fs::FileExt;
#[cfg(unix)]
fn set_mode(file: &File, mode: u32) -> std::io::Result<()> {
    file.set_permissions(std::fs::Permissions::from_mode(mode))
}
#[cfg(windows)]
fn set_mode(file: &File, mode: u32) -> std::io::Result<()> {
    let mut permissions = file.metadata()?.permissions();
    permissions.set_readonly(mode & 0o222 == 0);
    file.set_permissions(permissions)
}
#[cfg(not(any(unix, windows)))]
fn set_mode(_: &File, _: u32) -> std::io::Result<()> {
    Ok(())
}
#[cfg(unix)]
fn set_path_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}
#[cfg(windows)]
fn set_path_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_readonly(mode & 0o222 == 0);
    fs::set_permissions(path, permissions)
}
#[cfg(not(any(unix, windows)))]
fn set_path_mode(_: &Path, _: u32) -> std::io::Result<()> {
    Ok(())
}
#[cfg(unix)]
fn read_at(f: &File, b: &mut [u8], offset: u64) -> std::io::Result<usize> {
    f.read_at(b, offset)
}
#[cfg(windows)]
fn read_at(f: &File, b: &mut [u8], offset: u64) -> std::io::Result<usize> {
    // Windows seek_read uses the handle's file pointer. Restore it so this helper
    // has the same caller-visible contract as Unix pread.
    let mut borrowed = f;
    let original = borrowed.stream_position()?;
    let read = f.seek_read(b, offset);
    let restore = borrowed.seek(SeekFrom::Start(original));
    match (read, restore) {
        (Err(e), _) => Err(e),
        (Ok(_), Err(e)) => Err(e),
        (Ok(n), Ok(_)) => Ok(n),
    }
}
#[cfg(not(any(unix, windows)))]
fn read_at(f: &File, b: &mut [u8], offset: u64) -> std::io::Result<usize> {
    let mut f = f.try_clone()?;
    f.seek(SeekFrom::Start(offset))?;
    f.read(b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    pub(super) fn cfg(root: &Path) -> RepoConfig {
        RepoConfig {
            id: model::RepoId("r".into()),
            name: "r".into(),
            mount_root: root.into(),
            mount_path: root.into(),
            remote_url: String::new(),
            remote_url_redacted: String::new(),
            branch: "main".into(),
            refresh_interval: Duration::from_secs(1),
            git_dir: root.into(),
            overlay_dir: root.join("ov"),
            blob_cache_dir: root.join("cache"),
            meta_db_path: root.join("m.db"),
            overlay_db_path: root.join("o.db"),
            enabled: true,
            prepared_git_dir: false,
            fetch_ref: String::new(),
            prepare_state: String::new(),
            prepare_error: String::new(),
            required_commit: String::new(),
            history_depth: 0,
            remote_refresh_disabled: false,
            acquired_ref: String::new(),
            acquired_commit: String::new(),
            acquired_at: None,
            config_version: String::new(),
        }
    }
    #[test]
    fn create_write_delete_and_reopen_preserve_overlay_state() {
        let d = tempfile::tempdir().unwrap();
        let c = cfg(d.path());
        let s = Store::open(&OpContext::background(), &c).unwrap();
        let p = model::clean_path(b"a");
        let e = s.create_file(&OpContext::background(), &p, 0o644).unwrap();
        assert_eq!(e.kind, OverlayKind::Create);
        assert_eq!(e.path, p);
        assert!(!e.backing_path.as_os_str().is_empty());
        assert_eq!(s.get(&p), Some(e.clone()));
        assert_eq!(
            s.write_file(&OpContext::background(), &p, 0, b"hello")
                .unwrap(),
            5
        );
        assert_eq!(fs::read(&e.backing_path).unwrap(), b"hello");
        let written = s.lookup(&OpContext::background(), &p).unwrap().unwrap();
        assert_eq!(written.size_bytes, 5);
        assert_eq!(written.mtime_unix_ns, written.ctime_unix_ns);
        assert!(written.mtime_unix_ns >= e.mtime_unix_ns);
        s.remove(&OpContext::background(), &p).unwrap();
        assert_eq!(
            s.lookup(&OpContext::background(), &p)
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Delete
        );
    }
    #[test]
    fn empty_backing_paths_use_go_compatible_text_and_repair_old_nulls() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = cfg(dir.path());
        let ctx = OpContext::background();
        let store = Store::open(&ctx, &cfg).unwrap();
        let old = model::clean_path(b"old-link");
        let new = model::clean_path(b"new-link");
        store.create_symlink(&ctx, &old, b"../target-\xff").unwrap();
        store.rename(&ctx, &old, &new).unwrap();
        store.remove(&ctx, &model::clean_path(b"deleted")).unwrap();
        let db = rusqlite::Connection::open(&cfg.overlay_db_path).unwrap();
        let read_backings = || {
            db.prepare("SELECT backing_path FROM overlay_entries ORDER BY path")
                .unwrap()
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .expect("Go scans absent backing paths into strings, requiring empty TEXT")
        };
        assert_eq!(read_backings(), vec!["", ""]);
        // Earlier Rust versions wrote NULL for these rows; opening the store
        // repairs their representation before handing the database back to Go.
        db.execute("UPDATE overlay_entries SET backing_path=NULL", [])
            .unwrap();
        drop(store);
        let reopened = Store::open(&ctx, &cfg).unwrap();
        assert_eq!(read_backings(), vec!["", ""]);
        assert_eq!(
            reopened.lookup(&ctx, &new).unwrap().unwrap().target_path,
            b"../target-\xff"
        );
        assert!(
            reopened
                .lookup(&ctx, &model::clean_path(b"deleted"))
                .unwrap()
                .unwrap()
                .is_deleted()
        );
    }
    #[test]
    fn paths_and_symlink_targets_remain_raw_text_bytes() {
        let d = tempfile::tempdir().unwrap();
        let c = cfg(d.path());
        let s = Store::open(&OpContext::background(), &c).unwrap();
        let p = model::clean_path(b"raw-\xff");
        let target = b"../target-\xfe";
        let created = s
            .create_symlink(&OpContext::background(), &p, target)
            .unwrap();
        let read = s.lookup(&OpContext::background(), &p).unwrap().unwrap();
        assert_eq!(read.path.as_bytes(), b"raw-\xff");
        assert_eq!(read.target_path, target);
        assert_eq!(created.size_bytes, target.len() as i64);
    }

    #[cfg(unix)]
    #[test]
    fn backing_paths_round_trip_non_utf8_bytes_after_reopen() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};

        let d = tempfile::tempdir().unwrap();
        let root = d
            .path()
            .join(std::ffi::OsString::from_vec(b"root-\xff".to_vec()));
        fs::create_dir(&root).unwrap();
        let config = cfg(&root);
        let path = model::clean_path(b"directory");
        let expected;
        {
            let store = Store::open(&OpContext::background(), &config).unwrap();
            store.mkdir(&OpContext::background(), &path, 0o755).unwrap();
            expected = store
                .lookup(&OpContext::background(), &path)
                .unwrap()
                .unwrap();
            assert!(expected.backing_path.as_os_str().as_bytes().contains(&0xff));
        }
        let reopened = Store::open(&OpContext::background(), &config).unwrap();
        let got = reopened
            .lookup(&OpContext::background(), &path)
            .unwrap()
            .unwrap();
        assert_eq!(
            got.backing_path.as_os_str().as_bytes(),
            expected.backing_path.as_os_str().as_bytes()
        );
        assert!(got.backing_path.is_dir());
    }

    #[test]
    fn remove_cleans_up_mkdir_backing_directory() {
        let d = tempfile::tempdir().unwrap();
        let config = cfg(d.path());
        let store = Store::open(&OpContext::background(), &config).unwrap();
        let path = model::clean_path(b"directory");
        store.mkdir(&OpContext::background(), &path, 0o755).unwrap();
        let backing = store
            .lookup(&OpContext::background(), &path)
            .unwrap()
            .unwrap()
            .backing_path;
        assert!(backing.is_dir());

        store.remove(&OpContext::background(), &path).unwrap();

        assert!(!backing.exists());
        assert_eq!(
            store
                .lookup(&OpContext::background(), &path)
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Delete
        );
    }

    #[test]
    fn list_by_prefix_uses_path_components_not_sql_wildcards() {
        let d = tempfile::tempdir().unwrap();
        let c = cfg(d.path());
        let s = Store::open(&OpContext::background(), &c).unwrap();
        for name in ["src/a", "src/b", "src_extra/c", "src%/d", "readme"] {
            s.create_file(
                &OpContext::background(),
                &model::clean_path(name.as_bytes()),
                0o644,
            )
            .unwrap();
        }
        let listed = s
            .list_by_prefix(&OpContext::background(), &model::clean_path(b"src"))
            .unwrap();
        let paths: Vec<_> = listed.iter().map(|entry| entry.path.as_bytes()).collect();
        assert_eq!(paths, [b"src/a".as_slice(), b"src/b".as_slice()]);
        let all = s
            .list_by_prefix(&OpContext::background(), &model::clean_path(b"."))
            .unwrap();
        assert_eq!(all.len(), 5);
    }

    #[test]
    fn sync_file_flushes_backing_file_and_upper_directory() {
        let d = tempfile::tempdir().unwrap();
        let c = cfg(d.path());
        let s = Store::open(&OpContext::background(), &c).unwrap();
        let path = model::clean_path(b"sync-me");
        s.create_file(&OpContext::background(), &path, 0o644)
            .unwrap();
        s.write_file(&OpContext::background(), &path, 0, b"durable")
            .unwrap();
        s.sync_file(&OpContext::background(), &path).unwrap();
    }

    #[test]
    fn negative_write_offset_is_rejected_without_mutating_backing() {
        let d = tempfile::tempdir().unwrap();
        let c = cfg(d.path());
        let s = Store::open(&OpContext::background(), &c).unwrap();
        let path = model::clean_path(b"offset");
        let entry = s
            .create_file(&OpContext::background(), &path, 0o644)
            .unwrap();
        s.write_file(&OpContext::background(), &path, 0, b"original")
            .unwrap();
        assert!(
            s.write_file(&OpContext::background(), &path, -1, b"changed")
                .is_err()
        );
        assert_eq!(fs::read(entry.backing_path).unwrap(), b"original");
    }
}

#[cfg(test)]
mod boundary_tests {
    use super::*;
    use crate::model::ErrorKind;
    use std::io::Seek;
    fn repo(root: &Path) -> RepoConfig {
        super::tests::cfg(root)
    }

    #[test]
    fn copy_on_write_reads_the_pinned_source_file_positionally() {
        let d = tempfile::tempdir().unwrap();
        let cfg = repo(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let pinned_path = d.path().join("pinned");
        fs::write(&pinned_path, b"verified bytes").unwrap();
        let source = File::open(&pinned_path).unwrap();
        let replacement = d.path().join("replacement");
        fs::write(&replacement, b"attacker bytes").unwrap();
        fs::rename(&replacement, &pinned_path).unwrap();
        let mut source = source;
        source.seek(SeekFrom::Start(4)).unwrap();
        let path = model::clean_path(b"file");
        let base = BaseNode {
            repo_id: cfg.id.clone(),
            path: path.clone(),
            node_type: model::NodeType::File,
            mode: 0o100644,
            object_oid: "oid".into(),
            size_state: model::SizeState::Known,
            size_bytes: 14,
        };
        let entry = store
            .ensure_copy_on_write_from(&OpContext::background(), &cfg, &path, &base, &source)
            .unwrap();
        assert_eq!(fs::read(entry.backing_path).unwrap(), b"verified bytes");
        assert_eq!(entry.size_bytes, 14);
        assert_eq!(source.stream_position().unwrap(), 4);
    }

    #[test]
    fn failed_rename_transaction_preserves_both_rows_and_backing_bytes() {
        let d = tempfile::tempdir().unwrap();
        let cfg = repo(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let old = model::clean_path(b"old");
        let new = model::clean_path(b"new");
        let src = store
            .create_file(&OpContext::background(), &old, 0o644)
            .unwrap();
        store
            .write_file(&OpContext::background(), &old, 0, b"source")
            .unwrap();
        let dst = store
            .create_file(&OpContext::background(), &new, 0o644)
            .unwrap();
        store
            .write_file(&OpContext::background(), &new, 0, b"destination")
            .unwrap();
        store.db.get().unwrap().execute_batch("CREATE TRIGGER reject_new BEFORE INSERT ON overlay_entries WHEN NEW.path='new' BEGIN SELECT RAISE(ABORT,'test failure'); END;").unwrap();
        assert!(store.rename(&OpContext::background(), &old, &new).is_err());
        assert_eq!(fs::read(&src.backing_path).unwrap(), b"source");
        assert_eq!(fs::read(&dst.backing_path).unwrap(), b"destination");
        assert_eq!(
            store
                .lookup(&OpContext::background(), &old)
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Create
        );
        assert_eq!(
            store
                .lookup(&OpContext::background(), &new)
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Create
        );
    }

    #[test]
    fn rename_refuses_to_overwrite_destination_changed_after_snapshot() {
        let d = tempfile::tempdir().unwrap();
        let cfg = repo(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let concurrent = Store::open(&OpContext::background(), &cfg).unwrap();
        let old = model::clean_path(b"source");
        let new = model::clean_path(b"destination");
        store
            .create_file(&OpContext::background(), &old, 0o644)
            .unwrap();
        let destination = store
            .create_file(&OpContext::background(), &new, 0o644)
            .unwrap();
        let result = store.rename_under_lock_with_snapshot_hook(
            &OpContext::background(),
            &old,
            &new,
            || {
                concurrent
                    .set_mode(&OpContext::background(), &new, 0o755)
                    .unwrap();
            },
        );
        assert_eq!(result.unwrap_err().kind(), &ErrorKind::RepoChanged);
        assert_eq!(
            store
                .lookup(&OpContext::background(), &old)
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Create
        );
        let retained = store
            .lookup(&OpContext::background(), &new)
            .unwrap()
            .unwrap();
        assert_eq!(retained.mode & 0o777, 0o755);
        assert_eq!(retained.backing_path, destination.backing_path);
    }
}

#[cfg(test)]
mod tree_rename_tests {
    use super::*;
    use sha1::{Digest, Sha1};

    fn blob_oid(bytes: &[u8]) -> String {
        let mut hash = Sha1::new();
        hash.update(format!("blob {}\0", bytes.len()).as_bytes());
        hash.update(bytes);
        hash.finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
    #[test]
    fn rename_tree_moves_overlay_subtree_and_rejects_nonempty_destination() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let source = model::clean_path(b"src");
        let child = model::clean_path(b"src/a");
        let destination = model::clean_path(b"dst");
        store
            .mkdir(&OpContext::background(), &source, 0o755)
            .unwrap();
        rusqlite::Connection::open(&cfg.overlay_db_path)
            .unwrap()
            .execute(
                "UPDATE overlay_entries SET mode=?1 WHERE path=?2",
                rusqlite::params![0o040000, meta::text_bytes(source.as_bytes())],
            )
            .unwrap();
        let file = store
            .create_file(&OpContext::background(), &child, 0o644)
            .unwrap();
        store
            .write_file(&OpContext::background(), &child, 0, b"payload")
            .unwrap();
        store
            .rename_tree(&OpContext::background(), &source, &destination, &[], &[])
            .unwrap();
        assert!(
            store
                .lookup(&OpContext::background(), &source)
                .unwrap()
                .is_none()
        );
        let moved_root = store
            .lookup(&OpContext::background(), &destination)
            .unwrap()
            .unwrap();
        assert_eq!(moved_root.kind, OverlayKind::Mkdir);
        assert_eq!(moved_root.mode, 0o755);
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&moved_root.backing_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        let moved = store
            .lookup(&OpContext::background(), &model::clean_path(b"dst/a"))
            .unwrap()
            .unwrap();
        assert_eq!(fs::read(&moved.backing_path).unwrap(), b"payload");
        assert_eq!(moved.backing_path, file.backing_path);

        let other = model::clean_path(b"other");
        let occupied = model::clean_path(b"occupied");
        store
            .mkdir(&OpContext::background(), &other, 0o755)
            .unwrap();
        store
            .mkdir(&OpContext::background(), &occupied, 0o755)
            .unwrap();
        let existing_path = model::clean_path(b"occupied/existing");
        let existing = store
            .create_file(&OpContext::background(), &existing_path, 0o644)
            .unwrap();
        store
            .write_file(&OpContext::background(), &existing_path, 0, b"kept")
            .unwrap();
        assert!(
            store
                .rename_tree(&OpContext::background(), &other, &occupied, &[], &[])
                .is_err()
        );
        assert!(
            store
                .lookup(&OpContext::background(), &other)
                .unwrap()
                .is_some()
        );
        let existing_after = store
            .lookup(&OpContext::background(), &existing_path)
            .unwrap()
            .unwrap();
        assert_eq!(existing_after.kind, OverlayKind::Create);
        assert_eq!(existing_after.backing_path, existing.backing_path);
        assert_eq!(fs::read(existing_after.backing_path).unwrap(), b"kept");
        assert!(
            store
                .lookup(&OpContext::background(), &model::clean_path(b"occupied/a"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn tree_rename_preserves_source_provenance_and_hides_replaced_base_paths() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let source = model::clean_path(b"src");
        let tracked = model::clean_path(b"src/tracked");
        let destination = model::clean_path(b"dst");
        let backing = d.path().join("tracked-base");
        fs::write(&backing, b"base bytes").unwrap();
        let base = BaseNode {
            repo_id: cfg.id.clone(),
            path: tracked.clone(),
            node_type: model::NodeType::File,
            mode: 0o100644,
            object_oid: "source-oid".into(),
            size_state: model::SizeState::Known,
            size_bytes: 10,
        };
        store
            .mkdir(&OpContext::background(), &source, 0o755)
            .unwrap();
        store
            .ensure_copy_on_write_from(
                &OpContext::background(),
                &cfg,
                &tracked,
                &base,
                &File::open(backing).unwrap(),
            )
            .unwrap();
        store
            .write_file(&OpContext::background(), &tracked, 0, b"local bytes")
            .unwrap();
        let local = model::clean_path(b"src/local");
        store
            .create_file(&OpContext::background(), &local, 0o644)
            .unwrap();
        let source_base = vec![source.clone(), tracked.clone()];
        let replaced_base = vec![
            model::clean_path(b"dst/tracked"),
            model::clean_path(b"dst/legacy"),
        ];
        store
            .rename_tree(
                &OpContext::background(),
                &source,
                &destination,
                &source_base,
                &replaced_base,
            )
            .unwrap();
        let gone_source = store
            .lookup(&OpContext::background(), &tracked)
            .unwrap()
            .unwrap();
        assert_eq!(gone_source.kind, OverlayKind::Delete);
        let moved = store
            .lookup(&OpContext::background(), &model::clean_path(b"dst/tracked"))
            .unwrap()
            .unwrap();
        assert_eq!(moved.kind, OverlayKind::Rename);
        assert_eq!(moved.target_path, b"src/tracked");
        assert_eq!(fs::read(&moved.backing_path).unwrap(), b"local bytes");
        assert_eq!(
            store
                .lookup(&OpContext::background(), &model::clean_path(b"dst/legacy"),)
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Delete
        );
        assert_eq!(
            store
                .lookup(&OpContext::background(), &model::clean_path(b"dst/local"))
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Create
        );
        drop(store);
        let reopened = Store::open(&OpContext::background(), &cfg).unwrap();
        let persisted = reopened
            .lookup(&OpContext::background(), &model::clean_path(b"dst/tracked"))
            .unwrap()
            .unwrap();
        assert_eq!(persisted.kind, OverlayKind::Rename);
        assert_eq!(persisted.target_path, b"src/tracked");
        assert_eq!(fs::read(persisted.backing_path).unwrap(), b"local bytes");
    }

    #[test]
    fn tree_rename_replaces_empty_or_deleted_overlay_destination_and_rejects_cycles() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let source = model::clean_path(b"source");
        let child = model::clean_path(b"source/file");
        let destination = model::clean_path(b"destination");
        let tombstone = model::clean_path(b"destination/old-file");
        store
            .mkdir(&OpContext::background(), &source, 0o755)
            .unwrap();
        let file = store
            .create_file(&OpContext::background(), &child, 0o644)
            .unwrap();
        store
            .write_file(&OpContext::background(), &child, 0, b"preserved")
            .unwrap();
        store
            .mkdir(&OpContext::background(), &destination, 0o755)
            .unwrap();
        let old_destination_backing = store
            .lookup(&OpContext::background(), &destination)
            .unwrap()
            .unwrap()
            .backing_path;
        store
            .create_file(&OpContext::background(), &tombstone, 0o644)
            .unwrap();
        store.remove(&OpContext::background(), &tombstone).unwrap();
        assert!(
            store
                .rename_tree(
                    &OpContext::background(),
                    &source,
                    &model::clean_path(b"source/nested"),
                    &[],
                    &[],
                )
                .is_err()
        );
        store
            .rename_tree(&OpContext::background(), &source, &destination, &[], &[])
            .unwrap();
        let moved = store
            .lookup(
                &OpContext::background(),
                &model::clean_path(b"destination/file"),
            )
            .unwrap()
            .unwrap();
        assert_eq!(moved.backing_path, file.backing_path);
        assert_eq!(fs::read(moved.backing_path).unwrap(), b"preserved");
        assert!(!old_destination_backing.exists());
        assert!(
            store
                .lookup(&OpContext::background(), &tombstone)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn tree_rename_whiteouts_tracked_entries_and_drops_source_tombstones() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let source = model::clean_path(b"src");
        let destination = model::clean_path(b"dst");
        let tracked_file = model::clean_path(b"src/file");
        let deleted = model::clean_path(b"src/deleted");
        let link_path = model::clean_path(b"src/link");
        let local_path = model::clean_path(b"src/local");
        let utf8_deleted = model::clean_path("src/ü-stale".as_bytes());
        let stale = model::clean_path(b"src-extended/stale");
        let hidden_destination = model::clean_path(b"dst/legacy");
        store
            .mkdir(&OpContext::background(), &source, 0o755)
            .unwrap();

        let file_bytes = b"tracked source";
        let file_cache = d.path().join("tree-file-cache");
        fs::write(&file_cache, file_bytes).unwrap();
        let file_base = BaseNode {
            repo_id: cfg.id.clone(),
            path: tracked_file.clone(),
            node_type: model::NodeType::File,
            mode: 0o100644,
            object_oid: blob_oid(file_bytes),
            size_state: model::SizeState::Known,
            size_bytes: file_bytes.len() as i64,
        };
        store
            .ensure_copy_on_write_from(
                &OpContext::background(),
                &cfg,
                &tracked_file,
                &file_base,
                &File::open(file_cache).unwrap(),
            )
            .unwrap();
        store
            .write_file(&OpContext::background(), &tracked_file, 0, b"local change")
            .unwrap();
        store.remove(&OpContext::background(), &deleted).unwrap();

        let link_target = b"../symlink-target";
        let link_cache = d.path().join("tree-link-cache");
        fs::write(&link_cache, link_target).unwrap();
        let link_base = BaseNode {
            repo_id: cfg.id.clone(),
            path: link_path.clone(),
            node_type: model::NodeType::Symlink,
            mode: 0o120000,
            object_oid: blob_oid(link_target),
            size_state: model::SizeState::Known,
            size_bytes: link_target.len() as i64,
        };
        store
            .ensure_copy_on_write_from(
                &OpContext::background(),
                &cfg,
                &link_path,
                &link_base,
                &File::open(link_cache).unwrap(),
            )
            .unwrap();
        store
            .create_file(&OpContext::background(), &local_path, 0o644)
            .unwrap();
        store
            .create_file(&OpContext::background(), &utf8_deleted, 0o644)
            .unwrap();
        store
            .remove(&OpContext::background(), &utf8_deleted)
            .unwrap();
        store
            .create_file(&OpContext::background(), &stale, 0o644)
            .unwrap();
        store.remove(&OpContext::background(), &stale).unwrap();

        let source_base = vec![
            source.clone(),
            tracked_file.clone(),
            deleted.clone(),
            link_path.clone(),
        ];
        store
            .rename_tree(
                &OpContext::background(),
                &source,
                &destination,
                &source_base,
                std::slice::from_ref(&hidden_destination),
            )
            .unwrap();

        for path in [&source, &tracked_file, &deleted, &link_path] {
            assert_eq!(
                store
                    .lookup(&OpContext::background(), path)
                    .unwrap()
                    .unwrap()
                    .kind,
                OverlayKind::Delete
            );
        }
        let moved_file = store
            .lookup(&OpContext::background(), &model::clean_path(b"dst/file"))
            .unwrap()
            .unwrap();
        assert_eq!(moved_file.kind, OverlayKind::Rename);
        assert_eq!(moved_file.target_path, b"src/file");
        let moved_link = store
            .lookup(&OpContext::background(), &model::clean_path(b"dst/link"))
            .unwrap()
            .unwrap();
        assert_eq!(moved_link.kind, OverlayKind::Symlink);
        assert_eq!(moved_link.target_path, link_target);
        assert!(moved_link.source_oid.is_empty());
        assert_eq!(
            store
                .lookup(&OpContext::background(), &model::clean_path(b"dst/local"),)
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Create
        );
        assert_eq!(
            store
                .lookup(&OpContext::background(), &hidden_destination)
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Delete
        );
        assert!(
            store
                .lookup(&OpContext::background(), &model::clean_path(b"dst/deleted"))
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .lookup(&OpContext::background(), &utf8_deleted)
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .lookup(&OpContext::background(), &stale)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn tree_rename_reconciles_destination_root_and_rebases_tracked_child() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let source = model::clean_path(b"old-dir");
        let tracked = model::clean_path(b"old-dir/file");
        let destination = model::clean_path(b"new-dir");
        store
            .mkdir(&OpContext::background(), &source, 0o755)
            .unwrap();
        let original = b"old content";
        let source_path = d.path().join("tree-reconcile-source");
        fs::write(&source_path, original).unwrap();
        let source_base = BaseNode {
            repo_id: cfg.id.clone(),
            path: tracked.clone(),
            node_type: model::NodeType::File,
            mode: 0o100644,
            object_oid: blob_oid(original),
            size_state: model::SizeState::Known,
            size_bytes: original.len() as i64,
        };
        store
            .ensure_copy_on_write_from(
                &OpContext::background(),
                &cfg,
                &tracked,
                &source_base,
                &File::open(source_path).unwrap(),
            )
            .unwrap();
        store
            .write_file(&OpContext::background(), &tracked, 0, b"local content")
            .unwrap();
        store
            .rename_tree(
                &OpContext::background(),
                &source,
                &destination,
                &[source.clone(), tracked.clone()],
                &[],
            )
            .unwrap();
        let upstream = BaseNode {
            object_oid: "new-source-oid".into(),
            mode: 0o100755,
            ..source_base
        };
        let destination_dir = BaseNode {
            repo_id: cfg.id.clone(),
            path: destination.clone(),
            node_type: model::NodeType::Dir,
            mode: 0o040000,
            object_oid: "tree-oid".into(),
            size_state: model::SizeState::Unknown,
            size_bytes: 0,
        };
        let destination_child = BaseNode {
            path: model::clean_path(b"new-dir/file"),
            ..upstream.clone()
        };
        store
            .reconcile_checked(&OpContext::background(), &|path| {
                if path == &destination {
                    Ok(Some(destination_dir.clone()))
                } else if path == &tracked {
                    Ok(Some(upstream.clone()))
                } else if path == &destination_child.path {
                    Ok(Some(destination_child.clone()))
                } else {
                    Ok(None)
                }
            })
            .unwrap();
        assert!(
            store
                .lookup(&OpContext::background(), &destination)
                .unwrap()
                .is_none()
        );
        let rebased = store
            .lookup(
                &OpContext::background(),
                &model::clean_path(b"new-dir/file"),
            )
            .unwrap()
            .unwrap();
        assert_eq!(rebased.kind, OverlayKind::Rename);
        assert_eq!(rebased.target_path, tracked.as_bytes());
        assert_eq!(rebased.source_oid, upstream.object_oid);
        assert_eq!(rebased.source_mode, upstream.mode);
        assert_eq!(
            store
                .lookup(&OpContext::background(), &tracked)
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Delete
        );
    }

    #[test]
    fn tree_rename_refuses_destination_changed_after_snapshot() {
        use crate::model::ErrorKind;

        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let concurrent = Store::open(&OpContext::background(), &cfg).unwrap();
        let source = model::clean_path(b"source-tree");
        let source_child = model::clean_path(b"source-tree/file");
        let destination = model::clean_path(b"destination-tree");
        store
            .mkdir(&OpContext::background(), &source, 0o755)
            .unwrap();
        let source_entry = store
            .create_file(&OpContext::background(), &source_child, 0o644)
            .unwrap();
        store
            .mkdir(&OpContext::background(), &destination, 0o755)
            .unwrap();
        let concurrent_child = model::clean_path(b"destination-tree/concurrent");
        let result = store.rename_tree_under_lock_with_snapshot_hook(
            &OpContext::background(),
            &source,
            &destination,
            &[],
            &[],
            || {
                concurrent
                    .create_file(&OpContext::background(), &concurrent_child, 0o644)
                    .unwrap();
            },
        );
        assert_eq!(result.unwrap_err().kind(), &ErrorKind::RepoChanged);
        let retained_source = store
            .lookup(&OpContext::background(), &source_child)
            .unwrap()
            .unwrap();
        assert_eq!(retained_source.backing_path, source_entry.backing_path);
        assert!(
            store
                .lookup(&OpContext::background(), &source)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            store
                .lookup(&OpContext::background(), &concurrent_child)
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Create
        );
        assert!(
            store
                .lookup(
                    &OpContext::background(),
                    &model::clean_path(b"destination-tree/file")
                )
                .unwrap()
                .is_none()
        );
    }
}

#[cfg(test)]
mod reconcile_tests {
    use super::*;
    use sha1::{Digest, Sha1};
    fn oid(bytes: &[u8]) -> String {
        let mut h = Sha1::new();
        h.update(format!("blob {}\0", bytes.len()).as_bytes());
        h.update(bytes);
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }
    fn cfg(root: &Path) -> RepoConfig {
        super::tests::cfg(root)
    }
    fn base(cfg: &RepoConfig, path: &RepoPath, bytes: &[u8], mode: u32) -> BaseNode {
        BaseNode {
            repo_id: cfg.id.clone(),
            path: path.clone(),
            node_type: model::NodeType::File,
            mode,
            object_oid: oid(bytes),
            size_state: model::SizeState::Known,
            size_bytes: bytes.len() as i64,
        }
    }
    #[test]
    fn reconcile_removes_committed_content_and_rebases_divergent_content() {
        let d = tempfile::tempdir().unwrap();
        let cfg = cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let path = model::clean_path(b"file");
        let original = b"old base";
        let old = base(&cfg, &path, original, 0o100644);
        let srcpath = d.path().join("source");
        fs::write(&srcpath, original).unwrap();
        let src = File::open(srcpath).unwrap();
        let entry = store
            .ensure_copy_on_write_from(&OpContext::background(), &cfg, &path, &old, &src)
            .unwrap();
        store
            .write_file(&OpContext::background(), &path, 0, b"committed")
            .unwrap();
        let committed = base(&cfg, &path, b"committed", 0o100644);
        store
            .reconcile_checked(&OpContext::background(), &|p| {
                Ok((p == &path).then(|| committed.clone()))
            })
            .unwrap();
        assert!(
            store
                .lookup(&OpContext::background(), &path)
                .unwrap()
                .is_none()
        );
        assert!(!entry.backing_path.exists());

        let path2 = model::clean_path(b"other");
        let old2 = base(&cfg, &path2, b"old", 0o100644);
        let src2path = d.path().join("source2");
        fs::write(&src2path, b"old").unwrap();
        let src2 = File::open(src2path).unwrap();
        let local = store
            .ensure_copy_on_write_from(&OpContext::background(), &cfg, &path2, &old2, &src2)
            .unwrap();
        store
            .write_file(&OpContext::background(), &path2, 0, b"local divergent")
            .unwrap();
        let changed_base = base(&cfg, &path2, b"upstream", 0o100600);
        store
            .reconcile_checked(&OpContext::background(), &|p| {
                Ok((p == &path2).then(|| changed_base.clone()))
            })
            .unwrap();
        let got = store
            .lookup(&OpContext::background(), &path2)
            .unwrap()
            .unwrap();
        assert_eq!(got.source_oid, changed_base.object_oid);
        assert_eq!(got.source_mode, changed_base.mode);
        assert_eq!(fs::read(got.backing_path).unwrap(), b"local divergent");
        assert!(local.backing_path.exists());
    }

    #[test]
    fn reconcile_does_not_delete_a_concurrent_mode_change() {
        let d = tempfile::tempdir().unwrap();
        let cfg = cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let concurrent = Store::open(&OpContext::background(), &cfg).unwrap();
        let path = model::clean_path(b"file");
        let initial = base(&cfg, &path, b"old", 0o100644);
        let source_path = d.path().join("source");
        fs::write(&source_path, b"old").unwrap();
        store
            .ensure_copy_on_write_from(
                &OpContext::background(),
                &cfg,
                &path,
                &initial,
                &File::open(source_path).unwrap(),
            )
            .unwrap();
        store
            .write_file(&OpContext::background(), &path, 0, b"committed")
            .unwrap();
        let committed = base(&cfg, &path, b"committed", 0o100644);
        let injected = std::sync::atomic::AtomicBool::new(false);
        store
            .reconcile_checked(&OpContext::background(), &|candidate| {
                if candidate == &path && !injected.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    concurrent.set_mode(&OpContext::background(), &path, 0o755)?;
                }
                Ok((candidate == &path).then(|| committed.clone()))
            })
            .unwrap();
        let retained = store
            .lookup(&OpContext::background(), &path)
            .unwrap()
            .expect("concurrent mode update must fence reconcile deletion");
        assert_eq!(retained.mode & 0o777, 0o755);
    }

    #[test]
    fn committed_symlink_target_clears_inline_overlay_entry() {
        let d = tempfile::tempdir().unwrap();
        let cfg = cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let path = model::clean_path(b"link");
        let target = b"../target";
        let entry = store
            .create_symlink(&OpContext::background(), &path, target)
            .unwrap();
        assert_eq!(entry.mode, 0o120000);
        assert_eq!(entry.target_path, target);
        assert_eq!(entry.size_bytes, target.len() as i64);
        assert!(entry.backing_path.as_os_str().is_empty());
        let committed = BaseNode {
            repo_id: cfg.id.clone(),
            path: path.clone(),
            node_type: model::NodeType::Symlink,
            mode: 0o120000,
            object_oid: oid(target),
            size_state: model::SizeState::Known,
            size_bytes: target.len() as i64,
        };
        store
            .reconcile_checked(&OpContext::background(), &|candidate| {
                Ok((candidate == &path).then(|| committed.clone()))
            })
            .unwrap();
        assert!(
            store
                .lookup(&OpContext::background(), &path)
                .unwrap()
                .is_none()
        );
    }
}

#[cfg(test)]
mod migration_tests {
    use super::*;
    use rusqlite::Connection;
    #[test]
    fn legacy_overlay_backfills_source_mode_and_change_time() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        {
            let c = Connection::open(&cfg.overlay_db_path).unwrap();
            c.execute_batch("CREATE TABLE overlay_entries(path TEXT PRIMARY KEY,kind TEXT NOT NULL,backing_path TEXT,mode INTEGER NOT NULL,size_bytes INTEGER NOT NULL DEFAULT 0,mtime_unix_ns INTEGER NOT NULL,source_oid TEXT,target_path TEXT);").unwrap();
            c.execute("INSERT INTO overlay_entries(path,kind,mode,size_bytes,mtime_unix_ns,source_oid,target_path) VALUES('legacy','modify',33188,3,1,'old-oid','')",[]).unwrap();
        }
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let e = store
            .lookup(&OpContext::background(), &model::clean_path(b"legacy"))
            .unwrap()
            .unwrap();
        assert_eq!(e.source_mode, 0o100644);
        assert_ne!(e.ctime_unix_ns, 0);
    }
}

#[cfg(test)]
mod source_behavior_tests {
    use super::*;
    use sha1::{Digest, Sha1};
    use std::time::Duration;

    fn blob_oid(bytes: &[u8]) -> String {
        let mut hash = Sha1::new();
        hash.update(format!("blob {}\0", bytes.len()).as_bytes());
        hash.update(bytes);
        hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn create_rename_and_recreate_keep_independent_backing_files() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let from = model::clean_path(b"from");
        let to = model::clean_path(b"to");
        let missing = model::clean_path(b"missing");
        assert!(
            store
                .rename(&OpContext::background(), &missing, &missing)
                .is_err()
        );

        let created = store
            .create_file(&OpContext::background(), &from, 0o644)
            .unwrap();
        store
            .write_file(&OpContext::background(), &from, 0, b"renamed")
            .unwrap();
        store
            .rename(&OpContext::background(), &from, &from)
            .unwrap();
        assert_eq!(
            store
                .lookup(&OpContext::background(), &from)
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Create
        );
        store.rename(&OpContext::background(), &from, &to).unwrap();
        store
            .reconcile(&OpContext::background(), &|_| None)
            .unwrap();
        let moved = store
            .lookup(&OpContext::background(), &to)
            .unwrap()
            .unwrap();
        assert_eq!(moved.kind, OverlayKind::Create);
        assert!(
            store
                .lookup(&OpContext::background(), &from)
                .unwrap()
                .is_none()
        );
        assert_eq!(fs::read(&moved.backing_path).unwrap(), b"renamed");

        let recreated = store
            .create_file(&OpContext::background(), &from, 0o600)
            .unwrap();
        assert_ne!(recreated.backing_path, moved.backing_path);
        assert_eq!(fs::read(&moved.backing_path).unwrap(), b"renamed");
        assert!(created.backing_path.exists());
    }

    #[test]
    fn chmod_time_truncate_dirty_count_and_prefix_match_source_contract() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        assert_eq!(store.dirty_count(&OpContext::background()).unwrap(), 0);
        let root = model::clean_path(b"src");
        let path = model::clean_path(b"src/file");
        let sibling = model::clean_path(b"srclib/file");
        let entry = store
            .create_file(&OpContext::background(), &path, 0o644)
            .unwrap();
        store
            .write_file(&OpContext::background(), &path, 0, b"hello")
            .unwrap();
        store
            .create_file(&OpContext::background(), &sibling, 0o644)
            .unwrap();
        assert_eq!(store.dirty_count(&OpContext::background()).unwrap(), 2);
        store
            .set_mode(&OpContext::background(), &path, 0o755)
            .unwrap();
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(
                &store
                    .lookup(&OpContext::background(), &path)
                    .unwrap()
                    .unwrap()
                    .backing_path
            )
            .unwrap()
            .permissions()
            .mode()
                & 0o777,
            0o755
        );
        let desired_time = UNIX_EPOCH + Duration::new(1_700_000_000, 123_000_000);
        store
            .set_mtime(&OpContext::background(), &path, desired_time)
            .unwrap();
        let timed = store
            .lookup(&OpContext::background(), &path)
            .unwrap()
            .unwrap();
        assert_eq!(timed.mode & 0o777, 0o755);
        assert_eq!(timed.mtime_unix_ns, system_ns(desired_time));
        assert_ne!(timed.ctime_unix_ns, timed.mtime_unix_ns);
        store.truncate(&OpContext::background(), &path, 2).unwrap();
        let truncated = store
            .lookup(&OpContext::background(), &path)
            .unwrap()
            .unwrap();
        assert_eq!(truncated.size_bytes, 2);
        assert_eq!(fs::metadata(&entry.backing_path).unwrap().len(), 2);
        assert_eq!(truncated.mtime_unix_ns, truncated.ctime_unix_ns);
        let listed = store
            .list_by_prefix(&OpContext::background(), &root)
            .unwrap();
        assert_eq!(listed.len(), 1);
        store.remove(&OpContext::background(), &sibling).unwrap();
        assert_eq!(store.dirty_count(&OpContext::background()).unwrap(), 1);
    }

    #[test]
    fn mkdir_modes_and_mtime_repair_git_tree_permissions() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let malformed = model::clean_path(b"tree");
        store
            .mkdir(&OpContext::background(), &malformed, 0o040000)
            .unwrap();
        let repaired = store
            .lookup(&OpContext::background(), &malformed)
            .unwrap()
            .unwrap();
        assert_eq!(repaired.mode, 0o755);
        rusqlite::Connection::open(&cfg.overlay_db_path)
            .unwrap()
            .execute(
                "UPDATE overlay_entries SET mode=?1 WHERE path=?2",
                rusqlite::params![0o040000, meta::text_bytes(malformed.as_bytes())],
            )
            .unwrap();
        store
            .set_mtime(
                &OpContext::background(),
                &malformed,
                UNIX_EPOCH + Duration::from_secs(1_700_000_001),
            )
            .unwrap();
        assert_eq!(
            store
                .lookup(&OpContext::background(), &malformed)
                .unwrap()
                .unwrap()
                .mode,
            0o755
        );
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&repaired.backing_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );

        let explicit_zero = model::clean_path(b"zero");
        store
            .mkdir(&OpContext::background(), &explicit_zero, 0)
            .unwrap();
        assert_eq!(
            store
                .lookup(&OpContext::background(), &explicit_zero)
                .unwrap()
                .unwrap()
                .mode,
            0
        );
    }

    #[test]
    fn reconcile_nil_lookup_and_live_whiteout_behave_as_noops_until_base_changes() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let local_path = model::clean_path(b"local");
        store
            .create_file(&OpContext::background(), &local_path, 0o644)
            .unwrap();
        store
            .reconcile(&OpContext::background(), &|_| None)
            .unwrap();
        assert_eq!(
            store
                .lookup(&OpContext::background(), &local_path)
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Create
        );
        let path = model::clean_path(b"tracked");
        store.remove(&OpContext::background(), &path).unwrap();
        let base = BaseNode {
            repo_id: cfg.id,
            path: path.clone(),
            node_type: model::NodeType::File,
            mode: 0o100644,
            object_oid: "still-present".into(),
            size_state: model::SizeState::Unknown,
            size_bytes: 0,
        };
        store
            .reconcile_checked(&OpContext::background(), &|_| Ok(Some(base.clone())))
            .unwrap();
        assert_eq!(
            store
                .lookup(&OpContext::background(), &path)
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Delete
        );
        store
            .reconcile(&OpContext::background(), &|_| None)
            .unwrap();
        assert!(
            store
                .lookup(&OpContext::background(), &path)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn chmod_is_retained_until_matching_committed_mode_and_content() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let path = model::clean_path(b"mode-file");
        let base = BaseNode {
            repo_id: cfg.id.clone(),
            path: path.clone(),
            node_type: model::NodeType::File,
            mode: 0o100644,
            object_oid: "initial".into(),
            size_state: model::SizeState::Known,
            size_bytes: 5,
        };
        let source_path = d.path().join("mode-source");
        fs::write(&source_path, b"bytes").unwrap();
        store
            .ensure_copy_on_write_from(
                &OpContext::background(),
                &cfg,
                &path,
                &base,
                &File::open(source_path).unwrap(),
            )
            .unwrap();
        store
            .set_mode(&OpContext::background(), &path, 0o755)
            .unwrap();
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(
                &store
                    .lookup(&OpContext::background(), &path)
                    .unwrap()
                    .unwrap()
                    .backing_path
            )
            .unwrap()
            .permissions()
            .mode()
                & 0o777,
            0o755
        );
        store
            .reconcile_checked(&OpContext::background(), &|_| Ok(Some(base.clone())))
            .unwrap();
        assert!(
            store
                .lookup(&OpContext::background(), &path)
                .unwrap()
                .is_some()
        );
        let committed = BaseNode {
            mode: 0o100755,
            object_oid: blob_oid(b"bytes"),
            ..base
        };
        store
            .reconcile_checked(&OpContext::background(), &|_| Ok(Some(committed.clone())))
            .unwrap();
        assert!(
            store
                .lookup(&OpContext::background(), &path)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn reconcile_committed_create_becomes_modify_when_base_differs() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let path = model::clean_path(b"new-file");
        let entry = store
            .create_file(&OpContext::background(), &path, 0o644)
            .unwrap();
        store
            .write_file(&OpContext::background(), &path, 0, b"local")
            .unwrap();
        let base = BaseNode {
            repo_id: cfg.id,
            path: path.clone(),
            node_type: model::NodeType::File,
            mode: 0o100644,
            object_oid: "different-base".into(),
            size_state: model::SizeState::Unknown,
            size_bytes: 0,
        };
        store
            .reconcile_checked(&OpContext::background(), &|_| Ok(Some(base.clone())))
            .unwrap();
        let retained = store
            .lookup(&OpContext::background(), &path)
            .unwrap()
            .unwrap();
        assert_eq!(retained.kind, OverlayKind::Modify);
        assert_eq!(retained.source_oid, base.object_oid);
        assert!(entry.backing_path.exists());
    }

    #[test]
    fn chained_file_rename_keeps_original_source_and_drops_intermediate_whiteout() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let a = model::clean_path(b"a");
        let b = model::clean_path(b"b");
        let c = model::clean_path(b"c");
        let original = b"source bytes";
        let source_path = d.path().join("chain-source");
        fs::write(&source_path, original).unwrap();
        let base = BaseNode {
            repo_id: cfg.id.clone(),
            path: a.clone(),
            node_type: model::NodeType::File,
            mode: 0o100644,
            object_oid: blob_oid(original),
            size_state: model::SizeState::Known,
            size_bytes: original.len() as i64,
        };
        store
            .ensure_copy_on_write_from(
                &OpContext::background(),
                &cfg,
                &a,
                &base,
                &File::open(source_path).unwrap(),
            )
            .unwrap();
        store
            .write_file(&OpContext::background(), &a, 0, b"local bytes")
            .unwrap();
        store.rename(&OpContext::background(), &a, &b).unwrap();
        store.rename(&OpContext::background(), &b, &c).unwrap();
        let renamed = store.lookup(&OpContext::background(), &c).unwrap().unwrap();
        assert_eq!(renamed.kind, OverlayKind::Rename);
        assert_eq!(renamed.target_path, b"a");
        let changed_base = BaseNode {
            object_oid: "upstream-changed".into(),
            ..base
        };
        store
            .reconcile_checked(&OpContext::background(), &|path| {
                Ok((path == &a).then(|| changed_base.clone()))
            })
            .unwrap();
        let kept = store.lookup(&OpContext::background(), &c).unwrap().unwrap();
        assert_eq!(kept.target_path, b"a");
        assert_eq!(kept.source_oid, "upstream-changed");
        assert!(
            store
                .lookup(&OpContext::background(), &a)
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .lookup(&OpContext::background(), &b)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn rename_and_mark_modified_from_base_preserves_backing_and_times() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let old = model::clean_path(b"old-name");
        let new = model::clean_path(b"new-name");
        let created = store
            .create_file(&OpContext::background(), &old, 0o644)
            .unwrap();
        store
            .write_file(&OpContext::background(), &old, 0, b"payload")
            .unwrap();
        let before = store
            .lookup(&OpContext::background(), &old)
            .unwrap()
            .unwrap();
        store
            .rename_and_mark_modified_from_base(
                &OpContext::background(),
                &old,
                &new,
                "new-object",
                0o100755,
            )
            .unwrap();
        let moved = store
            .lookup(&OpContext::background(), &new)
            .unwrap()
            .unwrap();
        assert_eq!(moved.kind, OverlayKind::Modify);
        assert_eq!(moved.source_oid, "new-object");
        assert_eq!(moved.source_mode, 0o100755);
        assert_eq!(moved.backing_path, created.backing_path);
        assert_eq!(moved.mtime_unix_ns, before.mtime_unix_ns);
        assert_eq!(fs::read(moved.backing_path).unwrap(), b"payload");
        assert!(
            store
                .lookup(&OpContext::background(), &old)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn tracked_file_rename_keeps_mtime_and_records_source_whiteout() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let old = model::clean_path(b"tracked-old");
        let new = model::clean_path(b"tracked-new");
        let base_bytes = b"base";
        let source_path = d.path().join("tracked-source");
        fs::write(&source_path, base_bytes).unwrap();
        let base = BaseNode {
            repo_id: cfg.id.clone(),
            path: old.clone(),
            node_type: model::NodeType::File,
            mode: 0o100644,
            object_oid: blob_oid(base_bytes),
            size_state: model::SizeState::Known,
            size_bytes: base_bytes.len() as i64,
        };
        store
            .ensure_copy_on_write_from(
                &OpContext::background(),
                &cfg,
                &old,
                &base,
                &File::open(source_path).unwrap(),
            )
            .unwrap();
        store
            .write_file(&OpContext::background(), &old, 0, b"destination bytes")
            .unwrap();
        let user_mtime = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        store
            .set_mtime(&OpContext::background(), &old, user_mtime)
            .unwrap();
        store.rename(&OpContext::background(), &old, &new).unwrap();
        let renamed = store
            .lookup(&OpContext::background(), &new)
            .unwrap()
            .unwrap();
        assert_eq!(renamed.kind, OverlayKind::Rename);
        assert_eq!(renamed.mtime_unix_ns, system_ns(user_mtime));
        assert!(renamed.ctime_unix_ns > renamed.mtime_unix_ns);
        assert_eq!(renamed.size_bytes, 17);
        assert_eq!(
            fs::read(renamed.backing_path).unwrap(),
            b"destination bytes"
        );
        let whiteout = store
            .lookup(&OpContext::background(), &old)
            .unwrap()
            .unwrap();
        assert_eq!(whiteout.kind, OverlayKind::Delete);
        assert_eq!(whiteout.target_path, old.as_bytes());
        assert_ne!(whiteout.mtime_unix_ns, system_ns(user_mtime));
    }

    #[test]
    fn tracked_symlink_rename_reconciles_when_new_base_commits_target() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let old = model::clean_path(b"old-link");
        let new = model::clean_path(b"new-link");
        let target = b"../target";
        let cache = d.path().join("link-cache");
        fs::write(&cache, target).unwrap();
        let base = BaseNode {
            repo_id: cfg.id.clone(),
            path: old.clone(),
            node_type: model::NodeType::Symlink,
            mode: 0o120000,
            object_oid: blob_oid(target),
            size_state: model::SizeState::Known,
            size_bytes: target.len() as i64,
        };
        store
            .ensure_copy_on_write_from(
                &OpContext::background(),
                &cfg,
                &old,
                &base,
                &File::open(cache).unwrap(),
            )
            .unwrap();
        store.rename(&OpContext::background(), &old, &new).unwrap();
        let moved = store
            .lookup(&OpContext::background(), &new)
            .unwrap()
            .unwrap();
        assert_eq!(moved.kind, OverlayKind::Symlink);
        assert_eq!(moved.target_path, target);
        assert!(moved.source_oid.is_empty());
        let committed = BaseNode {
            path: new.clone(),
            ..base
        };
        store
            .reconcile_checked(&OpContext::background(), &|path| {
                Ok((path == &new).then(|| committed.clone()))
            })
            .unwrap();
        assert!(
            store
                .lookup(&OpContext::background(), &new)
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .lookup(&OpContext::background(), &old)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn base_origin_symlink_rename_reconciles_after_commit() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let old = model::clean_path(b"old-link");
        let new = model::clean_path(b"new-link");
        let target = b"../target";
        let cache = d.path().join("base-origin-link-cache");
        fs::write(&cache, target).unwrap();
        let base = BaseNode {
            repo_id: cfg.id.clone(),
            path: old.clone(),
            node_type: model::NodeType::Symlink,
            mode: 0o120000,
            object_oid: blob_oid(target),
            size_state: model::SizeState::Known,
            size_bytes: target.len() as i64,
        };
        store
            .ensure_copy_on_write_from(
                &OpContext::background(),
                &cfg,
                &old,
                &base,
                &File::open(cache).unwrap(),
            )
            .unwrap();
        store
            .rename_and_mark_modified_from_base(
                &OpContext::background(),
                &old,
                &new,
                &base.object_oid,
                base.mode,
            )
            .unwrap();
        let committed = BaseNode {
            path: new.clone(),
            ..base
        };
        store
            .reconcile_checked(&OpContext::background(), &|path| {
                Ok((path == &new).then(|| committed.clone()))
            })
            .unwrap();
        assert!(
            store
                .lookup(&OpContext::background(), &new)
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .lookup(&OpContext::background(), &old)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn committed_create_and_tracked_file_rename_are_removed_from_overlay() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let created_path = model::clean_path(b"created");
        let created = store
            .create_file(&OpContext::background(), &created_path, 0o644)
            .unwrap();
        store
            .write_file(
                &OpContext::background(),
                &created_path,
                0,
                b"committed create",
            )
            .unwrap();
        let committed_create = BaseNode {
            repo_id: cfg.id.clone(),
            path: created_path.clone(),
            node_type: model::NodeType::File,
            mode: 0o100644,
            object_oid: blob_oid(b"committed create"),
            size_state: model::SizeState::Known,
            size_bytes: 16,
        };
        store
            .reconcile_checked(&OpContext::background(), &|path| {
                Ok((path == &created_path).then(|| committed_create.clone()))
            })
            .unwrap();
        assert!(
            store
                .lookup(&OpContext::background(), &created_path)
                .unwrap()
                .is_none()
        );
        assert!(!created.backing_path.exists());

        let old = model::clean_path(b"old-file");
        let new = model::clean_path(b"new-file");
        let original = b"renamed source";
        let source_file = d.path().join("rename-source");
        fs::write(&source_file, original).unwrap();
        let source_base = BaseNode {
            repo_id: cfg.id.clone(),
            path: old.clone(),
            node_type: model::NodeType::File,
            mode: 0o100644,
            object_oid: blob_oid(original),
            size_state: model::SizeState::Known,
            size_bytes: original.len() as i64,
        };
        store
            .ensure_copy_on_write_from(
                &OpContext::background(),
                &cfg,
                &old,
                &source_base,
                &File::open(source_file).unwrap(),
            )
            .unwrap();
        store.rename(&OpContext::background(), &old, &new).unwrap();
        let committed_destination = BaseNode {
            path: new.clone(),
            ..source_base
        };
        store
            .reconcile_checked(&OpContext::background(), &|path| {
                Ok((path == &new).then(|| committed_destination.clone()))
            })
            .unwrap();
        assert!(
            store
                .lookup(&OpContext::background(), &new)
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .lookup(&OpContext::background(), &old)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn reconcile_rebases_content_while_preserving_local_executable_mode() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let path = model::clean_path(b"script");
        let original = b"old contents";
        let source_path = d.path().join("script-source");
        fs::write(&source_path, original).unwrap();
        let original_base = BaseNode {
            repo_id: cfg.id.clone(),
            path: path.clone(),
            node_type: model::NodeType::File,
            mode: 0o100644,
            object_oid: blob_oid(original),
            size_state: model::SizeState::Known,
            size_bytes: original.len() as i64,
        };
        store
            .ensure_copy_on_write_from(
                &OpContext::background(),
                &cfg,
                &path,
                &original_base,
                &File::open(source_path).unwrap(),
            )
            .unwrap();
        store
            .write_file(&OpContext::background(), &path, 0, b"local contents")
            .unwrap();
        store
            .set_mode(&OpContext::background(), &path, 0o755)
            .unwrap();
        let changed_base = BaseNode {
            mode: 0o100644,
            object_oid: blob_oid(b"upstream contents"),
            ..original_base
        };
        store
            .reconcile_checked(&OpContext::background(), &|_| {
                Ok(Some(changed_base.clone()))
            })
            .unwrap();
        let rebased = store
            .lookup(&OpContext::background(), &path)
            .unwrap()
            .unwrap();
        assert_eq!(rebased.mode & 0o777, 0o755);
        assert_eq!(rebased.source_oid, changed_base.object_oid);
        assert_eq!(rebased.source_mode, changed_base.mode);
        assert_eq!(fs::read(rebased.backing_path).unwrap(), b"local contents");
    }

    #[test]
    fn failed_directory_mode_repair_leaves_source_row_unmoved() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let source = model::clean_path(b"bad-tree");
        let destination = model::clean_path(b"new-tree");
        store
            .mkdir(&OpContext::background(), &source, 0o755)
            .unwrap();
        let row = store
            .lookup(&OpContext::background(), &source)
            .unwrap()
            .unwrap();
        rusqlite::Connection::open(&cfg.overlay_db_path)
            .unwrap()
            .execute(
                "UPDATE overlay_entries SET mode=?1 WHERE path=?2",
                rusqlite::params![0o040000, meta::text_bytes(source.as_bytes())],
            )
            .unwrap();
        fs::remove_dir(&row.backing_path).unwrap();
        assert!(
            store
                .rename_tree(&OpContext::background(), &source, &destination, &[], &[],)
                .is_err()
        );
        let unchanged = store
            .lookup(&OpContext::background(), &source)
            .unwrap()
            .unwrap();
        assert_eq!(unchanged.mode, 0o040000);
        assert!(
            store
                .lookup(&OpContext::background(), &destination)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn reconcile_keeps_uncommitted_modify_create_whiteout_and_identical_rename() {
        let d = tempfile::tempdir().unwrap();
        let cfg = super::tests::cfg(d.path());
        let store = Store::open(&OpContext::background(), &cfg).unwrap();
        let modify_path = model::clean_path(b"modify");
        let create_path = model::clean_path(b"local-create");
        let deleted_path = model::clean_path(b"hidden");
        let rename_source = model::clean_path(b"original");
        let rename_dest = model::clean_path(b"renamed");

        let modify_bytes = b"unchanged";
        let modify_cache = d.path().join("modify-cache");
        fs::write(&modify_cache, modify_bytes).unwrap();
        let modify_base = BaseNode {
            repo_id: cfg.id.clone(),
            path: modify_path.clone(),
            node_type: model::NodeType::File,
            mode: 0o100644,
            object_oid: blob_oid(modify_bytes),
            size_state: model::SizeState::Known,
            size_bytes: modify_bytes.len() as i64,
        };
        store
            .ensure_copy_on_write_from(
                &OpContext::background(),
                &cfg,
                &modify_path,
                &modify_base,
                &File::open(modify_cache).unwrap(),
            )
            .unwrap();
        store
            .create_file(&OpContext::background(), &create_path, 0o644)
            .unwrap();
        store
            .remove(&OpContext::background(), &deleted_path)
            .unwrap();

        let rename_bytes = b"same bytes";
        let rename_cache = d.path().join("rename-cache");
        fs::write(&rename_cache, rename_bytes).unwrap();
        let rename_base = BaseNode {
            repo_id: cfg.id.clone(),
            path: rename_source.clone(),
            node_type: model::NodeType::File,
            mode: 0o100644,
            object_oid: blob_oid(rename_bytes),
            size_state: model::SizeState::Known,
            size_bytes: rename_bytes.len() as i64,
        };
        store
            .ensure_copy_on_write_from(
                &OpContext::background(),
                &cfg,
                &rename_source,
                &rename_base,
                &File::open(rename_cache).unwrap(),
            )
            .unwrap();
        store
            .rename(&OpContext::background(), &rename_source, &rename_dest)
            .unwrap();

        store
            .reconcile_checked(&OpContext::background(), &|path| {
                let node = if path == &modify_path {
                    Some(modify_base.clone())
                } else if path == &deleted_path {
                    Some(BaseNode {
                        repo_id: cfg.id.clone(),
                        path: deleted_path.clone(),
                        node_type: model::NodeType::File,
                        mode: 0o100644,
                        object_oid: "still-present".into(),
                        size_state: model::SizeState::Unknown,
                        size_bytes: 0,
                    })
                } else if path == &rename_source || path == &rename_dest {
                    Some(BaseNode {
                        path: path.clone(),
                        ..rename_base.clone()
                    })
                } else {
                    None
                };
                Ok(node)
            })
            .unwrap();
        assert_eq!(
            store
                .lookup(&OpContext::background(), &modify_path)
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Modify
        );
        assert_eq!(
            store
                .lookup(&OpContext::background(), &create_path)
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Create
        );
        assert_eq!(
            store
                .lookup(&OpContext::background(), &deleted_path)
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Delete
        );
        assert_eq!(
            store
                .lookup(&OpContext::background(), &rename_dest)
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Rename
        );
        assert_eq!(
            store
                .lookup(&OpContext::background(), &rename_source)
                .unwrap()
                .unwrap()
                .kind,
            OverlayKind::Delete
        );
    }
}

#[cfg(all(test, unix))]
mod persistence_tests {
    use super::*;
    use std::{
        process::{Child, Command, Stdio},
        sync::{Arc, mpsc},
        thread,
        time::{Duration, Instant},
    };

    fn seeded(root: &Path) -> (RepoConfig, Store, OverlayEntry, OverlayEntry) {
        let cfg = super::tests::cfg(root);
        let ctx = OpContext::background();
        let store = Store::open(&ctx, &cfg).unwrap();
        for (path, bytes) in [
            (b"old".as_slice(), b"source".as_slice()),
            (b"new", b"destination"),
        ] {
            let path = model::clean_path(path);
            store.create_file(&ctx, &path, 0o644).unwrap();
            store.write_file(&ctx, &path, 0, bytes).unwrap();
            store.sync_file(&ctx, &path).unwrap();
        }
        let old = store
            .lookup(&ctx, &model::clean_path(b"old"))
            .unwrap()
            .unwrap();
        let new = store
            .lookup(&ctx, &model::clean_path(b"new"))
            .unwrap()
            .unwrap();
        (cfg, store, old, new)
    }

    fn assert_committed_pair(store: &Store, old: &OverlayEntry, new: &OverlayEntry) {
        let ctx = OpContext::background();
        assert_eq!(store.lookup(&ctx, &old.path).unwrap().as_ref(), Some(old));
        assert_eq!(store.lookup(&ctx, &new.path).unwrap().as_ref(), Some(new));
        assert_eq!(fs::read(&old.backing_path).unwrap(), b"source");
        assert_eq!(fs::read(&new.backing_path).unwrap(), b"destination");
    }

    struct ChildGuard(Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    #[ignore = "explicit SIGKILL persistence acceptance; run the reliability gate"]
    fn reliability_storage_abrupt_rename_transaction_recovery() {
        const NAME: &str =
            "overlay::persistence_tests::reliability_storage_abrupt_rename_transaction_recovery";
        if let Some(root) = std::env::var_os("AFS_OVERLAY_CRASH_ROOT") {
            let phase = std::env::var("AFS_OVERLAY_CRASH_PHASE").unwrap();
            let point = match phase.as_str() {
                "before" => RenamePublicationPoint::BeforeCommit,
                "after" => RenamePublicationPoint::AfterCommit,
                _ => panic!("unknown crash phase"),
            };
            let cfg = super::tests::cfg(Path::new(&root));
            let mut store = Store::open(&OpContext::background(), &cfg).unwrap();
            let ready = Path::new(&root).join("ready");
            store.publication_hook = Some(Box::new(move |observed| {
                if observed == point {
                    fs::write(&ready, phase.as_bytes()).unwrap();
                    loop {
                        thread::park();
                    }
                }
            }));
            store
                .rename(
                    &OpContext::background(),
                    &model::clean_path(b"old"),
                    &model::clean_path(b"new"),
                )
                .unwrap();
            panic!("publication hook was not reached");
        }
        for phase in ["before", "after"] {
            let root = tempfile::tempdir().unwrap();
            let (cfg, store, old, new) = seeded(root.path());
            drop(store);
            let mut child = ChildGuard(
                Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", NAME, "--ignored", "--nocapture"])
                    .env("AFS_OVERLAY_CRASH_ROOT", root.path())
                    .env("AFS_OVERLAY_CRASH_PHASE", phase)
                    .stdout(Stdio::null())
                    .stderr(Stdio::inherit())
                    .spawn()
                    .unwrap(),
            );
            let deadline = Instant::now() + Duration::from_secs(15);
            while !root.path().join("ready").exists() {
                assert!(
                    Instant::now() < deadline,
                    "child did not reach {phase} commit boundary"
                );
                assert!(
                    child.0.try_wait().unwrap().is_none(),
                    "child exited before crash boundary"
                );
                thread::sleep(Duration::from_millis(10));
            }
            child.0.kill().unwrap();
            let status = child.0.wait().unwrap();
            use std::os::unix::process::ExitStatusExt;
            assert_eq!(status.signal(), Some(libc::SIGKILL));
            let reopened = Store::open(&OpContext::background(), &cfg).unwrap();
            let ctx = OpContext::background();
            if phase == "before" {
                assert_committed_pair(&reopened, &old, &new);
                reopened.rename(&ctx, &old.path, &new.path).unwrap();
                assert!(
                    !new.backing_path.exists(),
                    "successful retry cleans replaced backing"
                );
            } else {
                assert!(reopened.lookup(&ctx, &old.path).unwrap().is_none());
                // A crash after commit may leave the displaced, unreferenced file;
                // live committed content must never point to missing backing data.
                assert_eq!(fs::read(&new.backing_path).unwrap(), b"destination");
            }
            let moved = reopened.lookup(&ctx, &new.path).unwrap().unwrap();
            assert_eq!(moved.backing_path, old.backing_path);
            assert_eq!(fs::read(&moved.backing_path).unwrap(), b"source");
            let integrity: String = reopened
                .db
                .get()
                .unwrap()
                .query_row("PRAGMA integrity_check", [], |row| row.get(0))
                .unwrap();
            assert_eq!(integrity, "ok");
            drop(reopened);
            let reopened = Store::open(&ctx, &cfg).unwrap();
            assert_eq!(reopened.lookup(&ctx, &new.path).unwrap().unwrap(), moved);
            reopened
                .rename(&ctx, &new.path, &model::clean_path(b"retried"))
                .unwrap();
            assert_eq!(
                fs::read(
                    reopened
                        .lookup(&ctx, &model::clean_path(b"retried"))
                        .unwrap()
                        .unwrap()
                        .backing_path
                )
                .unwrap(),
                b"source"
            );
        }
    }

    #[test]
    fn sqlite_writer_contention_is_bounded_and_retry_preserves_committed_files() {
        let root = tempfile::tempdir().unwrap();
        let (cfg, store, old, new) = seeded(root.path());
        let store = Arc::new(store);
        let mut blocker = rusqlite::Connection::open(&cfg.overlay_db_path).unwrap();
        let transaction = blocker
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        let (send, receive) = mpsc::channel();
        let worker_store = store.clone();
        let started = Instant::now();
        let worker = thread::spawn(move || {
            send.send(worker_store.rename(
                &OpContext::background(),
                &model::clean_path(b"old"),
                &model::clean_path(b"new"),
            ))
            .unwrap();
        });
        assert!(
            matches!(
                receive.recv_timeout(Duration::from_millis(100)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ),
            "writer did not contend on the real SQLite lock"
        );
        let error = receive
            .recv_timeout(Duration::from_secs(8))
            .expect("SQLite writer exceeded its 5-second busy timeout")
            .unwrap_err();
        assert_eq!(error.kind(), &ErrorKind::Sqlite);
        assert!(started.elapsed() >= Duration::from_secs(4));
        assert!(started.elapsed() < Duration::from_secs(9));
        assert_committed_pair(&store, &old, &new);
        transaction.rollback().unwrap();
        worker.join().unwrap();
        store
            .rename(&OpContext::background(), &old.path, &new.path)
            .unwrap();
        drop(store);
        let reopened = Store::open(&OpContext::background(), &cfg).unwrap();
        let moved = reopened
            .lookup(&OpContext::background(), &new.path)
            .unwrap()
            .unwrap();
        assert_eq!(moved.backing_path, old.backing_path);
        assert_eq!(fs::read(moved.backing_path).unwrap(), b"source");
        assert!(!new.backing_path.exists());
    }

    #[cfg(target_os = "linux")]
    fn fault_directory() -> tempfile::TempDir {
        use std::os::unix::ffi::OsStrExt;
        let root = std::env::var_os("AFS_FAULT_DIR").expect(
            "this explicit gate requires AFS_FAULT_DIR on a private tmpfs of at most 64 MiB",
        );
        let path = std::ffi::CString::new(root.as_os_str().as_bytes()).unwrap();
        let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
        assert_eq!(
            unsafe { libc::statfs(path.as_ptr(), info.as_mut_ptr()) },
            0,
            "statfs(AFS_FAULT_DIR)"
        );
        let info = unsafe { info.assume_init() };
        assert_eq!(
            info.f_type,
            libc::TMPFS_MAGIC,
            "AFS_FAULT_DIR must be private tmpfs, never the host filesystem"
        );
        assert!(
            info.f_blocks * info.f_bsize as u64 <= 64 * 1024 * 1024,
            "AFS_FAULT_DIR must be capped at 64 MiB"
        );
        tempfile::tempdir_in(root).unwrap()
    }

    #[cfg(target_os = "linux")]
    fn fill_tmpfs(dir: &Path) -> PathBuf {
        let path = dir.join("filler");
        let mut filler = File::create(&path).unwrap();
        let chunk = [0x5a; 64 * 1024];
        let mut written = 0;
        loop {
            match filler.write_all(&chunk) {
                Ok(()) => {
                    written += chunk.len();
                    assert!(written <= 64 * 1024 * 1024, "tmpfs size cap violated");
                }
                Err(error) => {
                    assert_eq!(error.raw_os_error(), Some(libc::ENOSPC));
                    break;
                }
            }
        }
        path
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires explicit AFS_FAULT_DIR private capped tmpfs; run the reliability gate"]
    fn reliability_storage_copy_on_write_enospc_preserves_committed_state() {
        let root = tempfile::tempdir().unwrap();
        let fault = fault_directory();
        let mut cfg = super::tests::cfg(root.path());
        cfg.overlay_dir = fault.path().join("overlay");
        let ctx = OpContext::background();
        let store = Store::open(&ctx, &cfg).unwrap();
        let prior = model::clean_path(b"prior");
        store.create_file(&ctx, &prior, 0o644).unwrap();
        store.write_file(&ctx, &prior, 0, b"committed").unwrap();
        store.sync_file(&ctx, &prior).unwrap();
        let prior_entry = store.lookup(&ctx, &prior).unwrap().unwrap();
        let source_path = root.path().join("source");
        let source_bytes = vec![0x42; 1024 * 1024];
        fs::write(&source_path, &source_bytes).unwrap();
        let source = File::open(source_path).unwrap();
        let path = model::clean_path(b"copy");
        let base = BaseNode {
            repo_id: cfg.id.clone(),
            path: path.clone(),
            node_type: model::NodeType::File,
            mode: 0o100644,
            object_oid: "e".repeat(40),
            size_state: model::SizeState::Known,
            size_bytes: source_bytes.len() as i64,
        };
        let before: Vec<_> = fs::read_dir(&store.upper)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        let filler = fill_tmpfs(fault.path());
        let error = store
            .ensure_copy_on_write_from(&ctx, &cfg, &path, &base, &source)
            .unwrap_err();
        assert_eq!(
            error.kind(),
            &ErrorKind::Filesystem {
                errno: Some(libc::ENOSPC)
            }
        );
        assert!(store.lookup(&ctx, &path).unwrap().is_none());
        assert_eq!(store.lookup(&ctx, &prior).unwrap().unwrap(), prior_entry);
        assert_eq!(fs::read(&prior_entry.backing_path).unwrap(), b"committed");
        let after: Vec<_> = fs::read_dir(&store.upper)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(
            after, before,
            "failed copy must remove its unpublished backing file"
        );
        fs::remove_file(filler).unwrap();
        drop(store);
        let reopened = Store::open(&ctx, &cfg).unwrap();
        let copied = reopened
            .ensure_copy_on_write_from(&ctx, &cfg, &path, &base, &source)
            .unwrap();
        assert_eq!(fs::read(copied.backing_path).unwrap(), source_bytes);
        assert_eq!(fs::read(prior_entry.backing_path).unwrap(), b"committed");
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires explicit AFS_FAULT_DIR private capped tmpfs; run the reliability gate"]
    fn reliability_storage_sqlite_full_preserves_committed_overlay() {
        let root = tempfile::tempdir().unwrap();
        let fault = fault_directory();
        let mut cfg = super::tests::cfg(root.path());
        cfg.overlay_db_path = fault.path().join("overlay.db");
        let ctx = OpContext::background();
        let store = Store::open(&ctx, &cfg).unwrap();
        let path = model::clean_path(b"committed");
        store.create_file(&ctx, &path, 0o644).unwrap();
        store
            .write_file(&ctx, &path, 0, b"persisted before full disk")
            .unwrap();
        store.sync_file(&ctx, &path).unwrap();
        let before = store.lookup(&ctx, &path).unwrap().unwrap();
        store
            .db
            .get()
            .unwrap()
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        let filler = fill_tmpfs(fault.path());
        let error = store.remove(&ctx, &path).unwrap_err();
        assert_eq!(error.kind(), &ErrorKind::Sqlite);
        let source = std::error::Error::source(&error)
            .unwrap()
            .downcast_ref::<rusqlite::Error>()
            .unwrap();
        assert_eq!(
            source.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DiskFull)
        );
        assert_eq!(store.lookup(&ctx, &path).unwrap().unwrap(), before);
        assert_eq!(
            fs::read(&before.backing_path).unwrap(),
            b"persisted before full disk"
        );
        fs::remove_file(filler).unwrap();
        drop(store);
        let reopened = Store::open(&ctx, &cfg).unwrap();
        assert_eq!(reopened.lookup(&ctx, &path).unwrap().unwrap(), before);
        reopened.remove(&ctx, &path).unwrap();
        assert!(reopened.lookup(&ctx, &path).unwrap().unwrap().is_deleted());
        assert!(!before.backing_path.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "explicit non-root permission failure acceptance; run the reliability gate"]
    fn reliability_storage_permission_denied_preserves_committed_state() {
        const NAME: &str = "overlay::persistence_tests::reliability_storage_permission_denied_preserves_committed_state";
        if unsafe { libc::geteuid() } == 0 {
            use std::os::unix::process::CommandExt;
            assert!(
                std::env::var_os("AFS_PERMISSION_CHILD").is_none(),
                "permission child must be non-root"
            );
            let status = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--ignored", "--nocapture"])
                .env("AFS_PERMISSION_CHILD", "1")
                // The runner inherits TMPDIR beneath a root-owned 0700 directory.
                // Let the dropped child create its own private fixture in /tmp.
                .env("TMPDIR", "/tmp")
                .uid(65534)
                .gid(65534)
                .status()
                .unwrap();
            assert!(status.success(), "non-root permission child failed");
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let (cfg, store, old, new) = seeded(root.path());
        fs::set_permissions(&store.upper, fs::Permissions::from_mode(0o555)).unwrap();
        let attempted = model::clean_path(b"cannot-create");
        let result = store.create_file(&OpContext::background(), &attempted, 0o644);
        // Restore directory permissions before asserting the expected failure.
        fs::set_permissions(&store.upper, fs::Permissions::from_mode(0o755)).unwrap();
        let error = result.unwrap_err();
        assert_eq!(
            error.kind(),
            &ErrorKind::Filesystem {
                errno: Some(libc::EACCES)
            }
        );
        assert_committed_pair(&store, &old, &new);
        assert!(
            store
                .lookup(&OpContext::background(), &attempted)
                .unwrap()
                .is_none()
        );
        drop(store);
        let reopened = Store::open(&OpContext::background(), &cfg).unwrap();
        assert_committed_pair(&reopened, &old, &new);
        reopened
            .create_file(&OpContext::background(), &attempted, 0o644)
            .unwrap();
    }
}
