//! SQLite-backed immutable base-tree generations.
use crate::{
    meta::{self, DbPool},
    model::{self, BaseNode, Error, NodeType, OpContext, RepoPath, SizeState, SnapshotStore},
};
use rusqlite::{OptionalExtension, Transaction, params};
use std::{collections::HashMap, path::Path};

const MIGRATIONS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS repo_state(key TEXT PRIMARY KEY,value TEXT NOT NULL);",
    "CREATE TABLE IF NOT EXISTS base_nodes(generation INTEGER NOT NULL,path TEXT NOT NULL,parent_path TEXT NOT NULL DEFAULT '',type TEXT NOT NULL,mode INTEGER NOT NULL,object_oid TEXT NOT NULL,size_state TEXT NOT NULL,size_bytes INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(generation,path));",
    "CREATE INDEX IF NOT EXISTS idx_base_nodes_gen_parent ON base_nodes(generation,parent_path);",
    "CREATE INDEX IF NOT EXISTS idx_base_nodes_gen_oid ON base_nodes(generation,object_oid);",
    "DROP TABLE IF EXISTS learned_path_stats;",
    "DROP TABLE IF EXISTS blob_cache_index;",
];

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PublicationPoint {
    BeforeCommit,
    AfterCommit,
}
#[derive(Clone)]
pub struct Store {
    db: DbPool,
    #[cfg(test)]
    publication_hook: Option<std::sync::Arc<dyn Fn(PublicationPoint) + Send + Sync>>,
}
impl Store {
    pub fn open(ctx: &OpContext, path: &Path) -> Result<Self, Error> {
        meta::check(ctx)?;
        let db = meta::open_db(path)?;
        let mut c = db.get().map_err(meta::sql_error)?;
        if let Err(e) = meta::exec_migrations(&mut c, MIGRATIONS) {
            drop(c);
            drop(db);
            return Err(e);
        }
        Ok(Self {
            db,
            #[cfg(test)]
            publication_hook: None,
        })
    }
    pub fn close(&self) -> Result<(), Error> {
        Ok(())
    }
    pub fn current_generation(&self, ctx: &OpContext) -> Result<i64, Error> {
        meta::check(ctx)?;
        let c = self.db.get().map_err(meta::sql_error)?;
        Ok(state_i64(&c, "current_generation")?.unwrap_or(0))
    }
    pub fn read_state(&self, ctx: &OpContext) -> Result<(String, String, i64), Error> {
        meta::check(ctx)?;
        let c = self.db.get().map_err(meta::sql_error)?;
        Ok((
            state_value(&c, "head_oid")?.unwrap_or_default(),
            state_value(&c, "head_ref")?.unwrap_or_default(),
            state_i64(&c, "current_generation")?.unwrap_or(0),
        ))
    }
    pub fn update_head_ref(&self, ctx: &OpContext, reference: &str) -> Result<(), Error> {
        meta::check(ctx)?;
        let c = self.db.get().map_err(meta::sql_error)?;
        c.execute("INSERT INTO repo_state(key,value) VALUES('head_ref',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",[reference]).map_err(meta::sql_error)?;
        Ok(())
    }
    pub fn prune_generations(&self, ctx: &OpContext, keep_from: i64) -> Result<(), Error> {
        meta::check(ctx)?;
        if keep_from <= 1 {
            return Ok(());
        }
        self.db
            .get()
            .map_err(meta::sql_error)?
            .execute("DELETE FROM base_nodes WHERE generation<?", [keep_from])
            .map_err(meta::sql_error)?;
        Ok(())
    }
    pub fn update_size(&self, generation: i64, oid: &str, size: i64) {
        let _ = self.update_sizes(
            &OpContext::background(),
            generation,
            &HashMap::from([(oid.to_owned(), size)]),
        );
    }
    pub fn update_sizes(
        &self,
        ctx: &OpContext,
        generation: i64,
        sizes: &HashMap<String, i64>,
    ) -> Result<(), Error> {
        meta::check(ctx)?;
        if sizes.is_empty() {
            return Ok(());
        }
        let mut c = self.db.get().map_err(meta::sql_error)?;
        let tx = c.transaction().map_err(meta::sql_error)?;
        {
            let mut st=tx.prepare("UPDATE base_nodes SET size_bytes=?1,size_state='known' WHERE generation=?2 AND object_oid=?3").map_err(meta::sql_error)?;
            for (oid, size) in sizes {
                meta::check(ctx)?;
                st.execute(params![size, generation, oid])
                    .map_err(meta::sql_error)?;
            }
        }
        tx.commit().map_err(meta::sql_error)?;
        Ok(())
    }
    fn lookup(&self, generation: i64, path: &RepoPath) -> Result<Option<BaseNode>, Error> {
        let c = self.db.get().map_err(meta::sql_error)?;
        let raw = path.as_bytes();
        c.query_row("SELECT path,type,mode,object_oid,size_state,size_bytes FROM base_nodes WHERE generation=?1 AND path=?2",params![generation,meta::text_bytes(raw)],|r|node_from_row(r,None)).optional().map_err(meta::sql_error)
    }
}
impl SnapshotStore for Store {
    fn publish_generation(
        &self,
        ctx: &OpContext,
        head_oid: &str,
        reference: &str,
        nodes: &[BaseNode],
    ) -> Result<i64, Error> {
        meta::check(ctx)?;
        let mut c = self.db.get().map_err(meta::sql_error)?;
        let tx = c.transaction().map_err(meta::sql_error)?;
        let generation = state_i64(&tx, "current_generation")?.unwrap_or(0) + 1;
        tx.execute("DELETE FROM base_nodes WHERE generation=?", [generation])
            .map_err(meta::sql_error)?;
        {
            let mut st=tx.prepare("INSERT INTO base_nodes(generation,path,parent_path,type,mode,object_oid,size_state,size_bytes) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)").map_err(meta::sql_error)?;
            for n in nodes {
                meta::check(ctx)?;
                st.execute(params![
                    generation,
                    meta::text_bytes(n.path.as_bytes()),
                    meta::text_bytes(&parent_dir(n.path.as_bytes())),
                    n.node_type.as_str(),
                    n.mode as i64,
                    n.object_oid,
                    n.size_state.as_str(),
                    n.size_bytes
                ])
                .map_err(meta::sql_error)?;
            }
        }
        upsert_state(&tx, "current_generation", &generation.to_string())?;
        upsert_state(&tx, "head_oid", head_oid)?;
        upsert_state(&tx, "head_ref", reference)?;
        #[cfg(test)]
        if let Some(hook) = &self.publication_hook {
            hook(PublicationPoint::BeforeCommit);
        }
        tx.commit().map_err(meta::sql_error)?;
        #[cfg(test)]
        if let Some(hook) = &self.publication_hook {
            hook(PublicationPoint::AfterCommit);
        }
        Ok(generation)
    }
    fn get_node(&self, generation: i64, path: &RepoPath) -> Option<BaseNode> {
        self.lookup(generation, path).ok().flatten()
    }
    fn lookup_node(
        &self,
        ctx: &OpContext,
        generation: i64,
        path: &RepoPath,
    ) -> Result<Option<BaseNode>, Error> {
        meta::check(ctx)?;
        self.lookup(generation, path)
    }
    fn list_children(&self, generation: i64, parent: &RepoPath) -> Result<Vec<BaseNode>, Error> {
        let c = self.db.get().map_err(meta::sql_error)?;
        let mut st=c.prepare("SELECT path,type,mode,object_oid,size_state,size_bytes FROM base_nodes WHERE generation=?1 AND parent_path=?2 ORDER BY path").map_err(meta::sql_error)?;
        let rows = st
            .query_map(
                params![generation, meta::text_bytes(parent.as_bytes())],
                |r| node_from_row(r, None),
            )
            .map_err(meta::sql_error)?;
        rows.map(|r| r.map_err(meta::sql_error)).collect()
    }
}
fn parent_dir(path: &[u8]) -> Vec<u8> {
    if path.is_empty() || path == b"." || path == b"/" {
        return Vec::new();
    }
    match path.iter().rposition(|b| *b == b'/') {
        None => b".".to_vec(),
        Some(0) => b".".to_vec(),
        Some(i) => path[..i].to_vec(),
    }
}
fn state_value(q: &dyn ConnectionLike, key: &str) -> Result<Option<String>, Error> {
    q.get(key)
}
trait ConnectionLike {
    fn get(&self, key: &str) -> Result<Option<String>, Error>;
}
impl ConnectionLike for rusqlite::Connection {
    fn get(&self, key: &str) -> Result<Option<String>, Error> {
        self.query_row("SELECT value FROM repo_state WHERE key=?", [key], |r| {
            r.get(0)
        })
        .optional()
        .map_err(meta::sql_error)
    }
}
impl ConnectionLike for meta::DbConnection {
    fn get(&self, key: &str) -> Result<Option<String>, Error> {
        (**self).get(key)
    }
}
impl ConnectionLike for Transaction<'_> {
    fn get(&self, key: &str) -> Result<Option<String>, Error> {
        self.query_row("SELECT value FROM repo_state WHERE key=?", [key], |r| {
            r.get(0)
        })
        .optional()
        .map_err(meta::sql_error)
    }
}
fn state_i64(q: &dyn ConnectionLike, key: &str) -> Result<Option<i64>, Error> {
    state_value(q, key)?
        .map(|v| {
            v.parse::<i64>().map_err(|e| {
                Error::with_source(
                    crate::model::ErrorKind::Sqlite,
                    "invalid snapshot state integer",
                    e,
                )
            })
        })
        .transpose()
}
fn upsert_state(tx: &Transaction<'_>, key: &str, value: &str) -> Result<(), Error> {
    tx.execute("INSERT INTO repo_state(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![key,value]).map_err(meta::sql_error)?;
    Ok(())
}
fn node_from_row(
    r: &rusqlite::Row<'_>,
    repo_id: Option<model::RepoId>,
) -> rusqlite::Result<BaseNode> {
    let p = r.get_ref(0)?.as_bytes()?.to_vec();
    let kind: String = r.get(1)?;
    let state: String = r.get(4)?;
    Ok(BaseNode {
        repo_id: repo_id.unwrap_or_default(),
        path: model::clean_path(&p),
        node_type: match kind.as_str() {
            "dir" => NodeType::Dir,
            "symlink" => NodeType::Symlink,
            _ => NodeType::File,
        },
        mode: r.get::<_, i64>(2)? as u32,
        object_oid: r.get(3)?,
        size_state: if state == "known" {
            SizeState::Known
        } else {
            SizeState::Unknown
        },
        size_bytes: r.get(5)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    fn node(path: &[u8], oid: &str) -> BaseNode {
        BaseNode {
            repo_id: Default::default(),
            path: model::clean_path(path),
            node_type: NodeType::File,
            mode: 0o100644,
            object_oid: oid.into(),
            size_state: SizeState::Unknown,
            size_bytes: 0,
        }
    }
    #[test]
    fn generations_publish_lookup_children_and_sizes_isolated() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(&OpContext::background(), &d.path().join("s.db")).unwrap();
        assert_eq!(s.current_generation(&OpContext::background()).unwrap(), 0);
        let g1 = s
            .publish_generation(
                &OpContext::background(),
                "a",
                "refs/heads/main",
                &[node(b"a", "same"), node(b"d/b", "same")],
            )
            .unwrap();
        let g2 = s
            .publish_generation(
                &OpContext::background(),
                "b",
                "refs/heads/next",
                &[node(b"a", "same")],
            )
            .unwrap();
        assert_eq!((g1, g2), (1, 2));
        let children = s.list_children(g1, &model::clean_path(b".")).unwrap();
        assert_eq!(children.len(), 1);
        s.update_sizes(
            &OpContext::background(),
            g1,
            &HashMap::from([("same".into(), 9)]),
        )
        .unwrap();
        assert_eq!(
            s.lookup_node(&OpContext::background(), g1, &model::clean_path(b"a"))
                .unwrap()
                .unwrap()
                .size_bytes,
            9
        );
        assert_eq!(
            s.lookup_node(&OpContext::background(), g2, &model::clean_path(b"a"))
                .unwrap()
                .unwrap()
                .size_bytes,
            0
        );
    }
    #[test]
    fn failed_publish_rolls_back_state_and_nodes() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(&OpContext::background(), &d.path().join("s.db")).unwrap();
        let n = node(b"a", "oid");
        s.publish_generation(
            &OpContext::background(),
            "old",
            "oldref",
            std::slice::from_ref(&n),
        )
        .unwrap();
        let err = s
            .publish_generation(&OpContext::background(), "new", "newref", &[n.clone(), n])
            .unwrap_err();
        assert_eq!(err.kind(), &crate::model::ErrorKind::Sqlite);
        assert_eq!(
            s.read_state(&OpContext::background()).unwrap(),
            ("old".into(), "oldref".into(), 1)
        );
    }
    #[test]
    fn migration_drops_legacy_tables_and_size_index_is_used() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("s.db");
        let mut c = Connection::open(&p).unwrap();
        meta::exec_migrations(
            &mut c,
            &[
                "CREATE TABLE learned_path_stats(x)",
                "CREATE TABLE blob_cache_index(x)",
            ],
        )
        .unwrap();
        drop(c);
        let s = Store::open(&OpContext::background(), &p).unwrap();
        let c = s.db.get().unwrap();
        let count:i64=c.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('learned_path_stats','blob_cache_index')",[],|r|r.get(0)).unwrap();
        assert_eq!(count, 0);
        let plan:String=c.query_row("EXPLAIN QUERY PLAN UPDATE base_nodes SET size_bytes=1 WHERE generation=1 AND object_oid='x'",[],|r|r.get::<_,String>(3)).unwrap();
        assert!(plan.contains("idx_base_nodes_gen_oid"), "{plan}");
    }
}

#[cfg(test)]
mod state_pruning_tests {
    use super::*;
    fn n(path: &[u8], oid: &str) -> BaseNode {
        BaseNode {
            repo_id: Default::default(),
            path: model::clean_path(path),
            node_type: NodeType::File,
            mode: 0o100644,
            object_oid: oid.into(),
            size_state: SizeState::Unknown,
            size_bytes: 0,
        }
    }
    #[test]
    fn head_ref_update_is_independent_of_generation_and_prune_keeps_cutoff() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::open(&OpContext::background(), &d.path().join("snap.db")).unwrap();
        let g1 = store
            .publish_generation(
                &OpContext::background(),
                "one",
                "refs/heads/main",
                &[n(b"a", "1")],
            )
            .unwrap();
        let g2 = store
            .publish_generation(
                &OpContext::background(),
                "two",
                "refs/heads/main",
                &[n(b"a", "2")],
            )
            .unwrap();
        let g3 = store
            .publish_generation(
                &OpContext::background(),
                "three",
                "refs/heads/main",
                &[n(b"a", "3")],
            )
            .unwrap();
        store
            .update_head_ref(&OpContext::background(), "refs/heads/other")
            .unwrap();
        assert_eq!(
            store.read_state(&OpContext::background()).unwrap(),
            ("three".into(), "refs/heads/other".into(), g3)
        );
        store
            .prune_generations(&OpContext::background(), g2)
            .unwrap();
        assert!(
            store
                .lookup_node(&OpContext::background(), g1, &model::clean_path(b"a"))
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .lookup_node(&OpContext::background(), g2, &model::clean_path(b"a"))
                .unwrap()
                .is_some()
        );
        assert_eq!((g1, g2, g3), (1, 2, 3));
    }
}

#[cfg(all(test, unix))]
#[path = "snapshot/publication_crash_tests.rs"]
mod publication_crash_tests;
