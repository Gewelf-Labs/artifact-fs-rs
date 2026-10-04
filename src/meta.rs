//! Shared SQLite configuration and migration helpers.
use crate::model::{Error, OpContext};
use r2d2::{Pool, PooledConnection};
use r2d2_sqlite::SqliteConnectionManager;
use rusqlite::{
    Connection, ToSql,
    types::{ToSqlOutput, ValueRef},
};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// A filesystem path stored in a SQLite TEXT column without changing its bytes.
/// Unix paths are arbitrary byte strings; Windows keeps the existing UTF-8
/// conversion behavior because SQLite TEXT is UTF-8 and Windows paths are
/// represented as UTF-16.
pub(crate) struct PathText(Vec<u8>);
impl ToSql for PathText {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(ValueRef::Text(&self.0)))
    }
}

pub type DbPool = Pool<SqliteConnectionManager>;
pub type DbConnection = PooledConnection<SqliteConnectionManager>;

/// Bind repository path and symlink bytes using SQLite's existing TEXT storage class.
pub struct SqlTextBytes<'a>(pub &'a [u8]);
impl ToSql for SqlTextBytes<'_> {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(ValueRef::Text(self.0)))
    }
}

pub fn open_db(path: &Path) -> Result<DbPool, Error> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            Error::with_source(
                crate::model::ErrorKind::Other,
                "create SQLite parent directory",
                e,
            )
        })?;
    }
    let manager = SqliteConnectionManager::file(path).with_init(|conn| {
        conn.busy_timeout(std::time::Duration::from_millis(5000))?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        Ok(())
    });
    let pool = Pool::builder()
        .max_size(8)
        .build(manager)
        .map_err(|e| Error::with_source(crate::model::ErrorKind::Sqlite, "open SQLite pool", e))?;
    {
        let conn = pool.get().map_err(sql_error)?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(sql_error)?;
    }
    Ok(pool)
}

pub fn exec_migrations(conn: &mut Connection, statements: &[&str]) -> Result<(), Error> {
    let tx = conn.transaction().map_err(sql_error)?;
    for statement in statements {
        tx.execute_batch(statement).map_err(sql_error)?;
    }
    tx.commit().map_err(sql_error)
}

pub(crate) fn check(ctx: &OpContext) -> Result<(), Error> {
    ctx.check()
}
pub(crate) fn sql_error<E>(error: E) -> Error
where
    E: std::error::Error + Send + Sync + 'static,
{
    Error::with_source(crate::model::ErrorKind::Sqlite, error.to_string(), error)
}
pub(crate) fn text_bytes(value: &[u8]) -> SqlTextBytes<'_> {
    SqlTextBytes(value)
}
pub(crate) fn path_text(path: &Path) -> PathText {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathText(path.as_os_str().as_bytes().to_vec())
    }
    #[cfg(windows)]
    {
        PathText(path.to_string_lossy().into_owned().into_bytes())
    }
    #[cfg(not(any(unix, windows)))]
    {
        PathText(path.to_string_lossy().into_owned().into_bytes())
    }
}

pub(crate) fn path_from_text(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec()))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn two_connections_have_required_pragmas_and_text_bytes_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let pool = open_db(&dir.path().join("db.sqlite")).unwrap();
        let first = pool.get().unwrap();
        let second = pool.get().unwrap();
        for conn in [&*first, &*second] {
            let timeout: i64 = conn
                .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
                .unwrap();
            let foreign: i64 = conn
                .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
                .unwrap();
            assert_eq!(timeout, 5000);
            assert_eq!(foreign, 1);
        }
        let bytes = b"x\xff\0_y";
        first.execute("CREATE TABLE t(v TEXT)", []).unwrap();
        first
            .execute("INSERT INTO t VALUES(?)", [text_bytes(bytes)])
            .unwrap();
        let (kind, got): (String, Vec<u8>) = first
            .query_row("SELECT typeof(v), CAST(v AS BLOB) FROM t", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(kind, "text");
        assert_eq!(got, bytes);
    }
    #[test]
    fn migration_batch_rolls_back_on_failure() {
        let mut conn = Connection::open_in_memory().unwrap();
        let err = exec_migrations(
            &mut conn,
            &["CREATE TABLE x(v)", "INSERT INTO missing VALUES(1)"],
        )
        .unwrap_err();
        assert_eq!(err.kind(), &crate::model::ErrorKind::Sqlite);
        assert!(conn.prepare("SELECT * FROM x").is_err());
    }
}
