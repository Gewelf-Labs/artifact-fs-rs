//! Persistent repository registry, including preparation compare-and-swap fences.
use crate::{
    meta::{self, DbPool},
    model::{Error, ErrorKind, OpContext, PreparedSource, Registry, RepoConfig, RepoId},
};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use std::{
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS repos (
 repo_id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, mount_root TEXT NOT NULL, mount_path TEXT NOT NULL,
 remote_url TEXT NOT NULL DEFAULT '', remote_url_redacted TEXT NOT NULL, remote_url_secret_ref TEXT,
 branch TEXT NOT NULL, refresh_interval_seconds INTEGER NOT NULL, refresh_interval_ns INTEGER NOT NULL DEFAULT 0,
 git_dir TEXT NOT NULL, overlay_dir TEXT NOT NULL, blob_cache_dir TEXT NOT NULL, meta_db_path TEXT NOT NULL,
 overlay_db_path TEXT NOT NULL, enabled INTEGER NOT NULL DEFAULT 1, prepared_gitdir INTEGER NOT NULL DEFAULT 0,
 fetch_ref TEXT NOT NULL DEFAULT '', prepare_state TEXT NOT NULL DEFAULT '', prepare_error TEXT NOT NULL DEFAULT '',
 required_commit TEXT NOT NULL DEFAULT '', history_depth INTEGER NOT NULL DEFAULT 0,
 refresh_disabled INTEGER NOT NULL DEFAULT 0, acquired_ref TEXT NOT NULL DEFAULT '', acquired_commit TEXT NOT NULL DEFAULT '',
 acquired_at_ns INTEGER NOT NULL DEFAULT 0, config_version TEXT NOT NULL DEFAULT '',
 created_at_ns INTEGER NOT NULL, updated_at_ns INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS daemon_commands (
 command_id TEXT PRIMARY KEY, repo_id TEXT NOT NULL, repo_name TEXT NOT NULL,
 config_version TEXT NOT NULL, action TEXT NOT NULL, state TEXT NOT NULL,
 result TEXT NOT NULL DEFAULT '', created_at_ns INTEGER NOT NULL,
 expires_at_ns INTEGER NOT NULL, lease_until_ns INTEGER NOT NULL DEFAULT 0,
 claimed_by TEXT NOT NULL DEFAULT '', completed_at_ns INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS daemon_commands_state_created
 ON daemon_commands(state, created_at_ns);
CREATE TABLE IF NOT EXISTS repo_mount_intents (
 repo_id TEXT PRIMARY KEY, config_version TEXT NOT NULL,
 mounted INTEGER NOT NULL, updated_at_ns INTEGER NOT NULL);";
const SELECT: &str = "SELECT repo_id,name,mount_root,mount_path,remote_url,remote_url_redacted,branch,refresh_interval_seconds,refresh_interval_ns,git_dir,overlay_dir,blob_cache_dir,meta_db_path,overlay_db_path,enabled,prepared_gitdir,fetch_ref,prepare_state,prepare_error,required_commit,history_depth,refresh_disabled,acquired_ref,acquired_commit,acquired_at_ns,config_version FROM repos";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LifecycleAction {
    Unmount,
    Remount,
}

impl LifecycleAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Unmount => "unmount",
            Self::Remount => "remount",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LifecycleCommand {
    pub command_id: String,
    pub repo_id: RepoId,
    pub repo_name: String,
    pub config_version: String,
    pub action: LifecycleAction,
    pub state: String,
    pub result: String,
    pub expires_at_ns: i64,
    pub claimed_by: String,
}

#[derive(Clone)]
pub struct Store {
    db: DbPool,
}

impl Store {
    pub fn open(ctx: &OpContext, path: &Path) -> Result<Self, Error> {
        meta::check(ctx)?;
        let db = meta::open_db(path)?;
        let result = (|| {
            let mut c = db.get().map_err(meta::sql_error)?;
            meta::exec_migrations(&mut c, &[SCHEMA])?;
            ensure_repo_columns(&c)?;
            Ok(())
        })();
        if let Err(error) = result {
            drop(db);
            return Err(error);
        }
        Ok(Self { db })
    }

    pub fn enqueue_lifecycle(
        &self,
        ctx: &OpContext,
        command_id: &str,
        cfg: &RepoConfig,
        action: LifecycleAction,
        expires_at_ns: i64,
    ) -> Result<(), Error> {
        meta::check(ctx)?;
        let mut connection = self.db.get().map_err(meta::sql_error)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(meta::sql_error)?;
        let existing: Option<(String, String, String, String)> = transaction
            .query_row(
                "SELECT repo_id,repo_name,config_version,action FROM daemon_commands WHERE command_id=?1",
                [command_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(meta::sql_error)?;
        if let Some((repo_id, repo_name, version, existing_action)) = existing {
            if repo_id == cfg.id.0
                && repo_name == cfg.name
                && version == cfg.config_version
                && existing_action == action.as_str()
            {
                transaction.commit().map_err(meta::sql_error)?;
                return Ok(());
            }
            return Err(Error::new(
                ErrorKind::Other,
                "lifecycle command id was reused for a different request",
            ));
        }
        let exists: bool = transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM repos WHERE repo_id=?1 AND name=?2 AND config_version=?3)",
                params![cfg.id.0, cfg.name, cfg.config_version],
                |row| row.get(0),
            )
            .map_err(meta::sql_error)?;
        if !exists {
            return Err(Error::repo_changed("repo config changed"));
        }
        transaction
            .execute(
                "INSERT INTO daemon_commands(command_id,repo_id,repo_name,config_version,action,state,result,created_at_ns,expires_at_ns) VALUES(?1,?2,?3,?4,?5,'queued','',?6,?7)",
                params![command_id,cfg.id.0,cfg.name,cfg.config_version,action.as_str(),now_ns(),expires_at_ns],
            )
            .map_err(meta::sql_error)?;
        transaction.commit().map_err(meta::sql_error)
    }

    pub fn get_lifecycle(
        &self,
        ctx: &OpContext,
        command_id: &str,
    ) -> Result<Option<LifecycleCommand>, Error> {
        meta::check(ctx)?;
        self.db
            .get()
            .map_err(meta::sql_error)?
            .query_row(
                "SELECT command_id,repo_id,repo_name,config_version,action,state,result,expires_at_ns,claimed_by FROM daemon_commands WHERE command_id=?1",
                [command_id],
                decode_lifecycle,
            )
            .optional()
            .map_err(meta::sql_error)
    }

    pub fn claim_lifecycle(
        &self,
        ctx: &OpContext,
        daemon_id: &str,
        lease_until_ns: i64,
    ) -> Result<Option<LifecycleCommand>, Error> {
        meta::check(ctx)?;
        let mut connection = self.db.get().map_err(meta::sql_error)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(meta::sql_error)?;
        transaction
            .execute(
                "UPDATE daemon_commands SET state='failed',result='daemon did not process lifecycle request before it expired',completed_at_ns=?1 WHERE state='queued' AND expires_at_ns<=?1",
                [now_ns()],
            )
            .map_err(meta::sql_error)?;
        let candidate: Option<String> = transaction
            .query_row(
                "SELECT command_id FROM daemon_commands WHERE state='queued' AND expires_at_ns>?1 ORDER BY created_at_ns,command_id LIMIT 1",
                [now_ns()],
                |row| row.get(0),
            )
            .optional()
            .map_err(meta::sql_error)?;
        let Some(command_id) = candidate else {
            transaction.commit().map_err(meta::sql_error)?;
            return Ok(None);
        };
        let claimed = transaction
            .execute(
                "UPDATE daemon_commands SET state='claimed',claimed_by=?1,lease_until_ns=?2 WHERE command_id=?3 AND state='queued'",
                params![daemon_id,lease_until_ns,command_id],
            )
            .map_err(meta::sql_error)?;
        let result = if claimed == 0 {
            None
        } else {
            Some(
                transaction
                    .query_row(
                        "SELECT command_id,repo_id,repo_name,config_version,action,state,result,expires_at_ns,claimed_by FROM daemon_commands WHERE command_id=?1",
                        [command_id],
                        decode_lifecycle,
                    )
                    .map_err(meta::sql_error)?,
            )
        };
        transaction.commit().map_err(meta::sql_error)?;
        Ok(result)
    }

    pub fn finish_lifecycle(
        &self,
        ctx: &OpContext,
        command_id: &str,
        daemon_id: &str,
        result: Option<&str>,
    ) -> Result<bool, Error> {
        meta::check(ctx)?;
        let (state, message) = match result {
            Some(message) => ("failed", message),
            None => ("succeeded", ""),
        };
        let changed = self
            .db
            .get()
            .map_err(meta::sql_error)?
            .execute(
                "UPDATE daemon_commands SET state=?1,result=?2,completed_at_ns=?3,lease_until_ns=0 WHERE command_id=?4 AND state='claimed' AND claimed_by=?5",
                params![state,message,now_ns(),command_id,daemon_id],
            )
            .map_err(meta::sql_error)?;
        Ok(changed != 0)
    }

    pub fn fail_lifecycle_timeout(
        &self,
        ctx: &OpContext,
        command_id: &str,
        message: &str,
    ) -> Result<(), Error> {
        meta::check(ctx)?;
        self.db
            .get()
            .map_err(meta::sql_error)?
            .execute(
                "UPDATE daemon_commands SET state='failed',result=?1,completed_at_ns=?2,lease_until_ns=0 WHERE command_id=?3 AND state='queued'",
                params![message,now_ns(),command_id],
            )
            .map_err(meta::sql_error)?;
        Ok(())
    }

    pub fn recover_lifecycle(&self, ctx: &OpContext, now: i64) -> Result<(), Error> {
        meta::check(ctx)?;
        self.db
            .get()
            .map_err(meta::sql_error)?
            .execute(
                "UPDATE daemon_commands SET state=CASE WHEN expires_at_ns<=?1 THEN 'failed' ELSE 'queued' END,result=CASE WHEN expires_at_ns<=?1 THEN 'daemon did not process lifecycle request before it expired' ELSE '' END,claimed_by='',lease_until_ns=0,completed_at_ns=CASE WHEN expires_at_ns<=?1 THEN ?1 ELSE 0 END WHERE state='claimed'",
                [now],
            )
            .map_err(meta::sql_error)?;
        Ok(())
    }

    pub fn fail_daemon_lifecycle(
        &self,
        ctx: &OpContext,
        daemon_id: &str,
        message: &str,
    ) -> Result<(), Error> {
        meta::check(ctx)?;
        self.db
            .get()
            .map_err(meta::sql_error)?
            .execute(
                "UPDATE daemon_commands SET state='failed',result=?1,completed_at_ns=?2,lease_until_ns=0 WHERE state='queued' OR (state='claimed' AND claimed_by=?3)",
                params![message,now_ns(),daemon_id],
            )
            .map_err(meta::sql_error)?;
        Ok(())
    }

    pub fn set_mount_intent(
        &self,
        ctx: &OpContext,
        cfg: &RepoConfig,
        mounted: bool,
    ) -> Result<(), Error> {
        meta::check(ctx)?;
        let mut connection = self.db.get().map_err(meta::sql_error)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(meta::sql_error)?;
        let exists: bool = transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM repos WHERE repo_id=?1 AND name=?2 AND config_version=?3)",
                params![cfg.id.0,cfg.name,cfg.config_version],
                |row| row.get(0),
            )
            .map_err(meta::sql_error)?;
        if !exists {
            return Err(Error::repo_changed("repo config changed"));
        }
        transaction
            .execute(
                "INSERT INTO repo_mount_intents(repo_id,config_version,mounted,updated_at_ns) VALUES(?1,?2,?3,?4) ON CONFLICT(repo_id) DO UPDATE SET config_version=excluded.config_version,mounted=excluded.mounted,updated_at_ns=excluded.updated_at_ns",
                params![cfg.id.0,cfg.config_version,i64::from(mounted),now_ns()],
            )
            .map_err(meta::sql_error)?;
        transaction.commit().map_err(meta::sql_error)
    }

    pub fn mount_intent(
        &self,
        ctx: &OpContext,
        id: &RepoId,
        config_version: &str,
    ) -> Result<Option<bool>, Error> {
        meta::check(ctx)?;
        let row: Option<(String, bool)> = self
            .db
            .get()
            .map_err(meta::sql_error)?
            .query_row(
                "SELECT config_version,mounted FROM repo_mount_intents WHERE repo_id=?1",
                [&id.0],
                |row| Ok((row.get(0)?, row.get::<_, i64>(1)? != 0)),
            )
            .optional()
            .map_err(meta::sql_error)?;
        Ok(row.and_then(|(version, mounted)| (version == config_version).then_some(mounted)))
    }
    pub fn close(&self) -> Result<(), Error> {
        Ok(())
    }

    pub fn update_refresh(
        &self,
        ctx: &OpContext,
        id: &RepoId,
        interval: Duration,
        disabled: bool,
    ) -> Result<(), Error> {
        meta::check(ctx)?;
        if interval.is_zero() && !disabled {
            return Err(Error::new(
                ErrorKind::Other,
                "refresh interval must be positive",
            ));
        }
        let c = self.db.get().map_err(meta::sql_error)?;
        let ns = duration_ns(interval);
        let changed = c.execute("UPDATE repos SET refresh_interval_seconds=?1,refresh_interval_ns=?2,refresh_disabled=?3,updated_at_ns=?4 WHERE repo_id=?5", params![ns / 1_000_000_000, ns, i64::from(disabled), now_ns(), id.0]).map_err(meta::sql_error)?;
        if changed == 0 {
            return Err(Error::new(ErrorKind::Other, "repo not found"));
        }
        Ok(())
    }
    pub fn update_prepare_state(
        &self,
        ctx: &OpContext,
        id: &RepoId,
        state: &str,
        error: &str,
    ) -> Result<(), Error> {
        meta::check(ctx)?;
        self.db.get().map_err(meta::sql_error)?.execute("UPDATE repos SET prepare_state=?1,prepare_error=?2,updated_at_ns=?3 WHERE repo_id=?4", params![state,error,now_ns(),id.0]).map_err(meta::sql_error)?;
        Ok(())
    }
    pub fn begin_prepare(
        &self,
        ctx: &OpContext,
        cfg: &RepoConfig,
        state: &str,
        next_version: &str,
    ) -> Result<(), Error> {
        meta::check(ctx)?;
        let n = self.db.get().map_err(meta::sql_error)?.execute("UPDATE repos SET prepare_state=?1,prepare_error='',config_version=?2,updated_at_ns=?3 WHERE repo_id=?4 AND config_version=?5", params![state,next_version,now_ns(),cfg.id.0,cfg.config_version]).map_err(meta::sql_error)?;
        if n == 0 {
            return Err(Error::repo_changed("repo config changed"));
        }
        Ok(())
    }
    pub fn update_prepare_state_for_config(
        &self,
        ctx: &OpContext,
        cfg: &RepoConfig,
        state: &str,
        error: &str,
    ) -> Result<(), Error> {
        meta::check(ctx)?;
        let q = "UPDATE repos SET prepare_state=?1,prepare_error=?2,updated_at_ns=?3 WHERE repo_id=?4 AND branch=?5 AND remote_url=?6 AND prepared_gitdir=?7 AND fetch_ref=?8 AND git_dir=?9 AND overlay_dir=?10 AND blob_cache_dir=?11 AND meta_db_path=?12 AND overlay_db_path=?13 AND mount_path=?14 AND required_commit=?15 AND history_depth=?16 AND refresh_disabled=?17 AND config_version=?18";
        let n = self
            .db
            .get()
            .map_err(meta::sql_error)?
            .execute(
                q,
                params![
                    state,
                    error,
                    now_ns(),
                    cfg.id.0,
                    cfg.branch,
                    cfg.remote_url,
                    i64::from(cfg.prepared_git_dir),
                    cfg.fetch_ref,
                    meta::path_text(&cfg.git_dir),
                    meta::path_text(&cfg.overlay_dir),
                    meta::path_text(&cfg.blob_cache_dir),
                    meta::path_text(&cfg.meta_db_path),
                    meta::path_text(&cfg.overlay_db_path),
                    meta::path_text(&cfg.mount_path),
                    cfg.required_commit,
                    cfg.history_depth as i64,
                    i64::from(cfg.remote_refresh_disabled),
                    cfg.config_version
                ],
            )
            .map_err(meta::sql_error)?;
        if n == 0 {
            return Err(Error::repo_changed("repo config changed"));
        }
        Ok(())
    }
    pub fn record_acquisition(
        &self,
        ctx: &OpContext,
        cfg: &RepoConfig,
        source: &PreparedSource,
    ) -> Result<(), Error> {
        meta::check(ctx)?;
        let q = "UPDATE repos SET acquired_ref=?1,acquired_commit=?2,acquired_at_ns=?3,updated_at_ns=?3 WHERE repo_id=?4 AND branch=?5 AND remote_url_redacted=?6 AND git_dir=?7 AND required_commit=?8 AND history_depth=?9 AND refresh_disabled=?10 AND config_version=?11";
        let n = self
            .db
            .get()
            .map_err(meta::sql_error)?
            .execute(
                q,
                params![
                    source.ref_name,
                    source.commit,
                    now_ns(),
                    cfg.id.0,
                    cfg.branch,
                    cfg.remote_url_redacted,
                    meta::path_text(&cfg.git_dir),
                    cfg.required_commit,
                    cfg.history_depth as i64,
                    i64::from(cfg.remote_refresh_disabled),
                    cfg.config_version
                ],
            )
            .map_err(meta::sql_error)?;
        if n == 0 {
            return Err(Error::repo_changed("repo config changed"));
        }
        Ok(())
    }
    fn get_by_name(&self, name: &str) -> Result<RepoConfig, Error> {
        let c = self.db.get().map_err(meta::sql_error)?;
        c.query_row(&format!("{SELECT} WHERE name=?1"), [name], decode_repo)
            .map_err(|e| {
                if e == rusqlite::Error::QueryReturnedNoRows {
                    Error::new(ErrorKind::Other, "repo not found")
                } else {
                    meta::sql_error(e)
                }
            })
    }
}

impl Registry for Store {
    fn add_repo(&self, ctx: &OpContext, mut cfg: RepoConfig) -> Result<(), Error> {
        meta::check(ctx)?;
        let now = now_ns();
        if cfg.config_version.is_empty() {
            cfg.config_version = now.to_string();
        }
        let acquired = cfg.acquired_at.map(system_ns).unwrap_or(0);
        let q = "INSERT INTO repos(repo_id,name,mount_root,mount_path,remote_url,remote_url_redacted,branch,refresh_interval_seconds,refresh_interval_ns,git_dir,overlay_dir,blob_cache_dir,meta_db_path,overlay_db_path,enabled,prepared_gitdir,fetch_ref,prepare_state,prepare_error,required_commit,history_depth,refresh_disabled,acquired_ref,acquired_commit,acquired_at_ns,config_version,created_at_ns,updated_at_ns) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?27) ON CONFLICT(repo_id) DO UPDATE SET name=excluded.name,mount_root=excluded.mount_root,mount_path=excluded.mount_path,remote_url=excluded.remote_url,remote_url_redacted=excluded.remote_url_redacted,branch=excluded.branch,refresh_interval_seconds=excluded.refresh_interval_seconds,refresh_interval_ns=excluded.refresh_interval_ns,git_dir=excluded.git_dir,overlay_dir=excluded.overlay_dir,blob_cache_dir=excluded.blob_cache_dir,meta_db_path=excluded.meta_db_path,overlay_db_path=excluded.overlay_db_path,enabled=excluded.enabled,prepared_gitdir=excluded.prepared_gitdir,fetch_ref=excluded.fetch_ref,prepare_state=excluded.prepare_state,prepare_error=excluded.prepare_error,required_commit=excluded.required_commit,history_depth=excluded.history_depth,refresh_disabled=excluded.refresh_disabled,acquired_ref=excluded.acquired_ref,acquired_commit=excluded.acquired_commit,acquired_at_ns=excluded.acquired_at_ns,config_version=excluded.config_version,updated_at_ns=excluded.updated_at_ns";
        self.db
            .get()
            .map_err(meta::sql_error)?
            .execute(
                q,
                params![
                    cfg.id.0,
                    cfg.name,
                    meta::path_text(&cfg.mount_root),
                    meta::path_text(&cfg.mount_path),
                    cfg.remote_url,
                    cfg.remote_url_redacted,
                    cfg.branch,
                    duration_ns(cfg.refresh_interval) / 1_000_000_000,
                    duration_ns(cfg.refresh_interval),
                    meta::path_text(&cfg.git_dir),
                    meta::path_text(&cfg.overlay_dir),
                    meta::path_text(&cfg.blob_cache_dir),
                    meta::path_text(&cfg.meta_db_path),
                    meta::path_text(&cfg.overlay_db_path),
                    i64::from(cfg.enabled),
                    i64::from(cfg.prepared_git_dir),
                    cfg.fetch_ref,
                    cfg.prepare_state,
                    cfg.prepare_error,
                    cfg.required_commit,
                    cfg.history_depth as i64,
                    i64::from(cfg.remote_refresh_disabled),
                    cfg.acquired_ref,
                    cfg.acquired_commit,
                    acquired,
                    cfg.config_version,
                    now
                ],
            )
            .map_err(meta::sql_error)?;
        Ok(())
    }
    fn remove_repo(&self, ctx: &OpContext, name: &str) -> Result<(), Error> {
        meta::check(ctx)?;
        let mut connection = self.db.get().map_err(meta::sql_error)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(meta::sql_error)?;
        let id: Option<String> = transaction
            .query_row("SELECT repo_id FROM repos WHERE name=?1", [name], |row| {
                row.get(0)
            })
            .optional()
            .map_err(meta::sql_error)?;
        if let Some(id) = id {
            transaction
                .execute(
                    "UPDATE daemon_commands SET state='failed',result='repository was removed',completed_at_ns=?1,lease_until_ns=0 WHERE repo_id=?2 AND state IN ('queued','claimed')",
                    params![now_ns(), id],
                )
                .map_err(meta::sql_error)?;
            transaction
                .execute("DELETE FROM repo_mount_intents WHERE repo_id=?1", [&id])
                .map_err(meta::sql_error)?;
            transaction
                .execute("DELETE FROM repos WHERE repo_id=?1", [&id])
                .map_err(meta::sql_error)?;
        }
        transaction.commit().map_err(meta::sql_error)
    }
    fn get_repo(&self, ctx: &OpContext, name: &str) -> Result<RepoConfig, Error> {
        meta::check(ctx)?;
        self.get_by_name(name)
    }
    fn list_repos(&self, ctx: &OpContext) -> Result<Vec<RepoConfig>, Error> {
        meta::check(ctx)?;
        let c = self.db.get().map_err(meta::sql_error)?;
        let mut st = c
            .prepare(&format!("{SELECT} ORDER BY name"))
            .map_err(meta::sql_error)?;
        let rows = st.query_map([], decode_repo).map_err(meta::sql_error)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(meta::sql_error)?);
        }
        Ok(out)
    }
}

fn ensure_repo_columns(c: &rusqlite::Connection) -> Result<(), Error> {
    let mut st = c
        .prepare("PRAGMA table_info(repos)")
        .map_err(meta::sql_error)?;
    let rows = st
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(meta::sql_error)?;
    let mut cols = std::collections::HashSet::new();
    for r in rows {
        cols.insert(r.map_err(meta::sql_error)?);
    }
    let defs = [
        ("remote_url", "TEXT NOT NULL DEFAULT ''"),
        ("prepared_gitdir", "INTEGER NOT NULL DEFAULT 0"),
        ("fetch_ref", "TEXT NOT NULL DEFAULT ''"),
        ("prepare_state", "TEXT NOT NULL DEFAULT ''"),
        ("prepare_error", "TEXT NOT NULL DEFAULT ''"),
        ("config_version", "TEXT NOT NULL DEFAULT ''"),
        ("refresh_interval_ns", "INTEGER NOT NULL DEFAULT 0"),
        ("required_commit", "TEXT NOT NULL DEFAULT ''"),
        ("history_depth", "INTEGER NOT NULL DEFAULT 0"),
        ("refresh_disabled", "INTEGER NOT NULL DEFAULT 0"),
        ("acquired_ref", "TEXT NOT NULL DEFAULT ''"),
        ("acquired_commit", "TEXT NOT NULL DEFAULT ''"),
        ("acquired_at_ns", "INTEGER NOT NULL DEFAULT 0"),
    ];
    for (name, ddl) in defs {
        if !cols.contains(name) {
            c.execute(&format!("ALTER TABLE repos ADD COLUMN {name} {ddl}"), [])
                .map_err(meta::sql_error)?;
        }
    }
    Ok(())
}
fn decode_repo(r: &rusqlite::Row<'_>) -> rusqlite::Result<RepoConfig> {
    let id: String = r.get(0)?;
    let refresh: i64 = r.get(7)?;
    let refresh_ns: i64 = r.get(8)?;
    let acquired: i64 = r.get(24)?;
    let duration = if refresh_ns > 0 {
        Duration::from_nanos(refresh_ns as u64)
    } else if refresh > 0 {
        Duration::from_secs(refresh as u64)
    } else {
        Duration::from_secs(30)
    };
    Ok(RepoConfig {
        id: RepoId(id),
        name: r.get(1)?,
        mount_root: meta::path_from_text(r.get_ref(2)?.as_bytes()?),
        mount_path: meta::path_from_text(r.get_ref(3)?.as_bytes()?),
        remote_url: r.get(4)?,
        remote_url_redacted: r.get(5)?,
        branch: r.get(6)?,
        refresh_interval: duration,
        git_dir: meta::path_from_text(r.get_ref(9)?.as_bytes()?),
        overlay_dir: meta::path_from_text(r.get_ref(10)?.as_bytes()?),
        blob_cache_dir: meta::path_from_text(r.get_ref(11)?.as_bytes()?),
        meta_db_path: meta::path_from_text(r.get_ref(12)?.as_bytes()?),
        overlay_db_path: meta::path_from_text(r.get_ref(13)?.as_bytes()?),
        enabled: r.get::<_, i64>(14)? == 1,
        prepared_git_dir: r.get::<_, i64>(15)? == 1,
        fetch_ref: r.get(16)?,
        prepare_state: r.get(17)?,
        prepare_error: r.get(18)?,
        required_commit: r.get(19)?,
        history_depth: r.get::<_, i64>(20)? as isize,
        remote_refresh_disabled: r.get::<_, i64>(21)? == 1,
        acquired_ref: r.get(22)?,
        acquired_commit: r.get(23)?,
        acquired_at: if acquired > 0 {
            Some(UNIX_EPOCH + Duration::from_nanos(acquired as u64))
        } else {
            None
        },
        config_version: r.get(25)?,
    })
}

fn decode_lifecycle(r: &rusqlite::Row<'_>) -> rusqlite::Result<LifecycleCommand> {
    let action: String = r.get(4)?;
    let action = match action.as_str() {
        "unmount" => LifecycleAction::Unmount,
        "remount" => LifecycleAction::Remount,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok(LifecycleCommand {
        command_id: r.get(0)?,
        repo_id: RepoId(r.get(1)?),
        repo_name: r.get(2)?,
        config_version: r.get(3)?,
        action,
        state: r.get(5)?,
        result: r.get(6)?,
        expires_at_ns: r.get(7)?,
        claimed_by: r.get(8)?,
    })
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
fn duration_ns(d: Duration) -> i64 {
    d.as_nanos().min(i64::MAX as u128) as i64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RepoConfig;
    use std::time::Duration;
    pub(super) fn cfg() -> RepoConfig {
        RepoConfig {
            id: RepoId("id1".into()),
            name: "repo".into(),
            mount_root: "/mnt".into(),
            mount_path: "/mnt/repo".into(),
            remote_url: "https://example/repo".into(),
            remote_url_redacted: "https://example/repo".into(),
            branch: "main".into(),
            refresh_interval: Duration::from_secs(30),
            git_dir: "/tmp/git".into(),
            overlay_dir: "/tmp/ov".into(),
            blob_cache_dir: "/tmp/cache".into(),
            meta_db_path: "/tmp/meta".into(),
            overlay_db_path: "/tmp/overlay".into(),
            enabled: true,
            prepared_git_dir: true,
            fetch_ref: "refs/heads/main".into(),
            prepare_state: "ready".into(),
            prepare_error: String::new(),
            required_commit: "abc".into(),
            history_depth: 5,
            remote_refresh_disabled: false,
            acquired_ref: String::new(),
            acquired_commit: String::new(),
            acquired_at: None,
            config_version: "v1".into(),
        }
    }
    #[test]
    fn lifecycle_enqueue_is_config_fenced_and_idempotent() {
        let d = tempfile::tempdir().unwrap();
        let ctx = OpContext::background();
        let s = Store::open(&ctx, &d.path().join("reg.db")).unwrap();
        let c = cfg();
        s.add_repo(&ctx, c.clone()).unwrap();
        let expires = now_ns() + 60_000_000_000;
        s.enqueue_lifecycle(&ctx, "cmd-1", &c, LifecycleAction::Unmount, expires)
            .unwrap();
        s.enqueue_lifecycle(&ctx, "cmd-1", &c, LifecycleAction::Unmount, expires)
            .unwrap();
        let mut changed = c.clone();
        changed.config_version = "v2".into();
        s.add_repo(&ctx, changed.clone()).unwrap();
        assert_eq!(
            s.enqueue_lifecycle(&ctx, "cmd-2", &c, LifecycleAction::Unmount, expires)
                .unwrap_err()
                .kind(),
            &ErrorKind::RepoChanged
        );
        assert_eq!(
            s.enqueue_lifecycle(&ctx, "cmd-1", &changed, LifecycleAction::Remount, expires)
                .unwrap_err()
                .kind(),
            &ErrorKind::Other
        );
    }

    #[test]
    fn concurrent_daemon_claims_return_a_request_only_once() {
        let d = tempfile::tempdir().unwrap();
        let ctx = OpContext::background();
        let s = Store::open(&ctx, &d.path().join("reg.db")).unwrap();
        let c = cfg();
        s.add_repo(&ctx, c.clone()).unwrap();
        s.enqueue_lifecycle(
            &ctx,
            "cmd-1",
            &c,
            LifecycleAction::Remount,
            now_ns() + 60_000_000_000,
        )
        .unwrap();
        let a = s.clone();
        let b = s.clone();
        let ca = ctx.clone();
        let cb = ctx.clone();
        let ta = std::thread::spawn(move || {
            a.claim_lifecycle(&ca, "daemon-a", now_ns() + 30_000_000_000)
                .unwrap()
        });
        let tb = std::thread::spawn(move || {
            b.claim_lifecycle(&cb, "daemon-b", now_ns() + 30_000_000_000)
                .unwrap()
        });
        let first = ta.join().unwrap();
        let second = tb.join().unwrap();
        assert_eq!(
            usize::from(first.is_some()) + usize::from(second.is_some()),
            1
        );
    }

    #[test]
    fn crashed_lifecycle_claims_requeue_or_expire() {
        let d = tempfile::tempdir().unwrap();
        let ctx = OpContext::background();
        let s = Store::open(&ctx, &d.path().join("reg.db")).unwrap();
        let c = cfg();
        s.add_repo(&ctx, c.clone()).unwrap();
        let now = now_ns();
        s.enqueue_lifecycle(
            &ctx,
            "retry",
            &c,
            LifecycleAction::Unmount,
            now + 60_000_000_000,
        )
        .unwrap();
        s.claim_lifecycle(&ctx, "old-daemon", now + 30_000_000_000)
            .unwrap()
            .unwrap();
        s.recover_lifecycle(&ctx, now + 1).unwrap();
        assert_eq!(
            s.get_lifecycle(&ctx, "retry").unwrap().unwrap().state,
            "queued"
        );
        s.claim_lifecycle(&ctx, "new-daemon", now + 60_000_000_000)
            .unwrap()
            .unwrap();
        s.recover_lifecycle(&ctx, now + 60_000_000_001).unwrap();
        assert_eq!(
            s.get_lifecycle(&ctx, "retry").unwrap().unwrap().state,
            "failed"
        );
    }

    #[test]
    fn mount_intents_are_config_versioned_and_removed_with_repo() {
        let d = tempfile::tempdir().unwrap();
        let ctx = OpContext::background();
        let s = Store::open(&ctx, &d.path().join("reg.db")).unwrap();
        let c = cfg();
        s.add_repo(&ctx, c.clone()).unwrap();
        s.set_mount_intent(&ctx, &c, false).unwrap();
        s.enqueue_lifecycle(
            &ctx,
            "remove-pending",
            &c,
            LifecycleAction::Unmount,
            now_ns() + 60_000_000_000,
        )
        .unwrap();
        assert_eq!(s.mount_intent(&ctx, &c.id, "v1").unwrap(), Some(false));
        let mut changed = c.clone();
        changed.config_version = "v2".into();
        s.add_repo(&ctx, changed.clone()).unwrap();
        assert_eq!(s.mount_intent(&ctx, &c.id, "v2").unwrap(), None);
        assert_eq!(
            s.set_mount_intent(&ctx, &c, true).unwrap_err().kind(),
            &ErrorKind::RepoChanged
        );
        s.remove_repo(&ctx, &changed.name).unwrap();
        assert_eq!(s.mount_intent(&ctx, &c.id, "v2").unwrap(), None);
        assert_eq!(
            s.get_lifecycle(&ctx, "remove-pending")
                .unwrap()
                .unwrap()
                .result,
            "repository was removed"
        );
    }

    #[test]
    fn caller_timeout_does_not_fail_a_command_already_claimed_by_daemon() {
        let d = tempfile::tempdir().unwrap();
        let ctx = OpContext::background();
        let s = Store::open(&ctx, &d.path().join("reg.db")).unwrap();
        let c = cfg();
        s.add_repo(&ctx, c.clone()).unwrap();
        s.enqueue_lifecycle(
            &ctx,
            "claimed-timeout",
            &c,
            LifecycleAction::Unmount,
            now_ns() + 60_000_000_000,
        )
        .unwrap();
        s.claim_lifecycle(&ctx, "daemon", now_ns() + 30_000_000_000)
            .unwrap()
            .unwrap();
        s.fail_lifecycle_timeout(&ctx, "claimed-timeout", "caller timed out")
            .unwrap();
        let request = s.get_lifecycle(&ctx, "claimed-timeout").unwrap().unwrap();
        assert_eq!(request.state, "claimed");
        assert_eq!(request.claimed_by, "daemon");
    }

    #[test]
    fn stale_config_updates_are_rejected_atomically() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(&OpContext::background(), &d.path().join("reg.db")).unwrap();
        let c = cfg();
        s.add_repo(&OpContext::background(), c.clone()).unwrap();
        let mut newer = c.clone();
        newer.config_version = "v2".into();
        newer.prepare_state = "preparing".into();
        s.add_repo(&OpContext::background(), newer).unwrap();
        let e = s
            .update_prepare_state_for_config(&OpContext::background(), &c, "failed", "old")
            .unwrap_err();
        assert_eq!(e.kind(), &ErrorKind::RepoChanged);
        assert_eq!(
            s.get_repo(&OpContext::background(), "repo")
                .unwrap()
                .prepare_state,
            "preparing"
        );
    }
    #[test]
    fn refresh_subseconds_and_config_fields_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(&OpContext::background(), &d.path().join("reg.db")).unwrap();
        let c = cfg();
        s.add_repo(&OpContext::background(), c.clone()).unwrap();
        s.update_refresh(
            &OpContext::background(),
            &c.id,
            Duration::from_millis(250),
            false,
        )
        .unwrap();
        assert_eq!(
            s.get_repo(&OpContext::background(), "repo")
                .unwrap()
                .refresh_interval,
            Duration::from_millis(250)
        );
    }
    #[test]
    fn acquisition_timestamp_survives_store_reopen() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("registry.db");
        let expected = UNIX_EPOCH + Duration::from_nanos(1_735_000_123_456_789_000);
        {
            let s = Store::open(&OpContext::background(), &path).unwrap();
            let mut stored = cfg();
            stored.refresh_interval = Duration::from_millis(375);
            stored.acquired_at = Some(expected);
            s.add_repo(&OpContext::background(), stored).unwrap();
        }
        let reopened = Store::open(&OpContext::background(), &path).unwrap();
        let got = reopened.get_repo(&OpContext::background(), "repo").unwrap();
        assert_eq!(got.refresh_interval, Duration::from_millis(375));
        assert_eq!(got.acquired_at, Some(expected));
    }
}

#[cfg(test)]
mod cas_migration_tests {
    use super::*;
    use rusqlite::Connection;
    use std::time::Duration;

    #[test]
    fn begin_prepare_and_acquisition_receipt_are_config_fenced() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::open(&OpContext::background(), &d.path().join("reg.db")).unwrap();
        let mut config = super::tests::cfg();
        store
            .add_repo(&OpContext::background(), config.clone())
            .unwrap();
        store
            .begin_prepare(&OpContext::background(), &config, "sync-preparing", "v2")
            .unwrap();
        assert_eq!(
            store
                .begin_prepare(&OpContext::background(), &config, "stale", "v3")
                .unwrap_err()
                .kind(),
            &ErrorKind::RepoChanged
        );
        config.config_version = "v2".into();
        let source = PreparedSource {
            ref_name: "refs/heads/main".into(),
            commit: "abc123".into(),
            verified: true,
            acquired: true,
        };
        store
            .record_acquisition(&OpContext::background(), &config, &source)
            .unwrap();
        let current = store.get_repo(&OpContext::background(), "repo").unwrap();
        assert_eq!(current.acquired_ref, source.ref_name);
        assert_eq!(current.acquired_commit, source.commit);
        assert!(current.acquired_at.is_some());
        config.config_version = "old".into();
        assert_eq!(
            store
                .record_acquisition(&OpContext::background(), &config, &source)
                .unwrap_err()
                .kind(),
            &ErrorKind::RepoChanged
        );
    }

    #[test]
    fn older_registry_schema_is_extended_and_duration_fallback_is_readable() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("legacy.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch("CREATE TABLE repos(repo_id TEXT PRIMARY KEY,name TEXT NOT NULL UNIQUE,mount_root TEXT NOT NULL,mount_path TEXT NOT NULL,remote_url_redacted TEXT NOT NULL,branch TEXT NOT NULL,refresh_interval_seconds INTEGER NOT NULL,git_dir TEXT NOT NULL,overlay_dir TEXT NOT NULL,blob_cache_dir TEXT NOT NULL,meta_db_path TEXT NOT NULL,overlay_db_path TEXT NOT NULL,enabled INTEGER NOT NULL,created_at_ns INTEGER NOT NULL,updated_at_ns INTEGER NOT NULL);").unwrap();
            c.execute("INSERT INTO repos(repo_id,name,mount_root,mount_path,remote_url_redacted,branch,refresh_interval_seconds,git_dir,overlay_dir,blob_cache_dir,meta_db_path,overlay_db_path,enabled,created_at_ns,updated_at_ns) VALUES('old','legacy','/m','/m/legacy','https://example/r','main',2,'/g','/o','/c','/s','/o.db',1,100,200)",[]).unwrap();
        }
        let store = Store::open(&OpContext::background(), &path).unwrap();
        let got = store.get_repo(&OpContext::background(), "legacy").unwrap();
        assert_eq!(got.refresh_interval, Duration::from_secs(2));
        assert_eq!(got.config_version, "");
        assert!(!got.prepared_git_dir);
    }
}

#[cfg(test)]
mod registry_roundtrip_tests {
    use super::*;
    #[test]
    fn repo_fields_round_trip_and_upsert_preserves_created_time() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::open(&OpContext::background(), &d.path().join("roundtrip.db")).unwrap();
        let mut config = super::tests::cfg();
        config.refresh_interval = Duration::from_millis(375);
        store
            .add_repo(&OpContext::background(), config.clone())
            .unwrap();
        let before: i64 = store
            .db
            .get()
            .unwrap()
            .query_row(
                "SELECT created_at_ns FROM repos WHERE repo_id='id1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            store.get_repo(&OpContext::background(), "repo").unwrap(),
            config
        );
        config.prepare_state = "preparing".into();
        config.config_version = "v2".into();
        store
            .add_repo(&OpContext::background(), config.clone())
            .unwrap();
        let (created, updated): (i64, i64) = store
            .db
            .get()
            .unwrap()
            .query_row(
                "SELECT created_at_ns,updated_at_ns FROM repos WHERE repo_id='id1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(created, before);
        assert!(updated >= created);
        assert_eq!(
            store.get_repo(&OpContext::background(), "repo").unwrap(),
            config
        );
    }

    #[cfg(unix)]
    #[test]
    fn filesystem_paths_round_trip_non_utf8_bytes() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};

        let d = tempfile::tempdir().unwrap();
        let store = Store::open(&OpContext::background(), &d.path().join("registry.db")).unwrap();
        let mut config = super::tests::cfg();
        let raw_path =
            std::path::PathBuf::from(std::ffi::OsString::from_vec(b"/tmp/repo-\xff".to_vec()));
        config.mount_root = raw_path.clone();
        config.git_dir = raw_path.clone();
        config.overlay_dir = raw_path.clone();
        store
            .add_repo(&OpContext::background(), config.clone())
            .unwrap();

        let got = store.get_repo(&OpContext::background(), "repo").unwrap();
        assert_eq!(got.mount_root.as_os_str().as_bytes(), b"/tmp/repo-\xff");
        assert_eq!(got.git_dir.as_os_str().as_bytes(), b"/tmp/repo-\xff");
        assert_eq!(got.overlay_dir.as_os_str().as_bytes(), b"/tmp/repo-\xff");
    }
}
