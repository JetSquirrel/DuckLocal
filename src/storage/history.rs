//! Query history persistence, stored in its own DuckDB file under the app
//! data directory so it survives which database the user connects to. Each
//! workspace ([`crate::storage::workspaces`]) has one; the open one is here.
//! Blocking functions; call via [`crate::storage::epoch::unblock`] from UI code.

use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use anyhow::{anyhow, Result};
use duckdb::{Connection, OptionalExt};

const SCHEMA_VERSION: i64 = 6;

static HISTORY_CONNECTION: LazyLock<Mutex<Option<Connection>>> = LazyLock::new(|| Mutex::new(None));

/// The tab a run came from: what ties the runs of one line of work together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thread {
    /// The tab's own, the same after a relaunch, unlike its number.
    pub id: String,
    /// What the tab was called when this ran.
    pub title: String,
}

/// An id for a new [`Thread`], unlike any other's in this history.
pub fn new_thread_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = chrono::Utc::now().timestamp_millis();
    format!("{now:x}-{:x}", NEXT.fetch_add(1, Ordering::Relaxed))
}

#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub id: i64,
    pub sql: String,
    pub started_at: String,
    pub duration_ms: i64,
    pub row_count: Option<i64>,
    pub ok: bool,
    pub error: Option<String>,
    /// `None` for a run recorded before runs were tied to their tab.
    pub thread: Option<Thread>,
}

/// A data file registered in the "本地文件" sidebar group. The file itself is
/// re-attached as a view into every new connection. A workbook registers one
/// row per sheet (`sheet` set); other files one row with `sheet` unset.
#[derive(Clone, Debug)]
pub struct AttachedFile {
    pub id: i64,
    pub path: String,
    pub view_name: String,
    pub sheet: Option<String>,
}

/// A database attached beside the open one, under `alias`. Like a
/// registered file, it is attached again into every new connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachedDatabase {
    pub path: String,
    pub alias: String,
    pub read_only: bool,
}

/// The app data directory, made if it is not there.
pub(crate) fn data_dir() -> Result<PathBuf> {
    #[cfg(test)]
    if let Some(dir) = TEST_DATA_DIR.lock().unwrap().clone() {
        return Ok(dir);
    }
    let dirs = directories::ProjectDirs::from("", "", "DuckLocal")
        .ok_or_else(|| anyhow!("Cannot resolve app data directory"))?;
    let data_dir = dirs.data_dir();
    std::fs::create_dir_all(data_dir)?;
    Ok(data_dir.to_path_buf())
}

/// An open history store, not yet the one in use.
pub(super) struct Store(Connection);

/// Open (and migrate) the store at `path`, making it if it is not there.
pub(super) fn open_store(path: &Path) -> Result<Store> {
    // A few small tables: one thread and a small memory limit, not the
    // defaults sized for analytical work on the main connection.
    let config = crate::storage::duckdb_file::config()?
        .threads(1)?
        .max_memory("64MB")?;
    let conn = Connection::open_with_flags(path, config)?;
    prepare_schema(&conn)?;
    Ok(Store(conn))
}

/// Put `store` in use in place of the open one, which is closed. A task
/// started before this is refused from here on: see [`crate::storage::epoch`].
pub(super) fn replace(store: Store) -> Result<()> {
    let mut guard = HISTORY_CONNECTION
        .lock()
        .map_err(|e| anyhow!("History lock poisoned: {e}"))?;
    crate::storage::epoch::advance();
    *guard = Some(store.0);
    Ok(())
}

/// Open the history database of the workspace to launch into. Called at startup, before the
/// first frame, and again from the window's open task; the second call finds
/// the store already open and does nothing. Opening it twice would put two
/// DuckDB instances on one file, each with its own thread pool, and the
/// dropped one would checkpoint on the way out.
pub fn init() -> Result<()> {
    let lock = || {
        HISTORY_CONNECTION
            .lock()
            .map_err(|e| anyhow!("History lock poisoned: {e}"))
    };
    if lock()?.is_some() {
        return Ok(());
    }
    // Which workspace that is, is a setting. Read without the lock held: the
    // settings take it, to bring over what this store holds.
    crate::storage::settings::load().ok();
    let path = crate::storage::workspaces::launch_into()?;
    let mut guard = lock()?;
    if guard.is_none() {
        *guard = Some(open_store(&path)?.0);
    }
    Ok(())
}

/// Whether there is a store to read: not when the workspace would not open.
pub(crate) fn is_open() -> bool {
    HISTORY_CONNECTION
        .lock()
        .is_ok_and(|connection| connection.is_some())
}

/// Release the history database connection so another process (such as a
/// freshly relaunched update) can open `history.duckdb` without lock conflicts.
pub fn close() -> Result<()> {
    let mut guard = HISTORY_CONNECTION
        .lock()
        .map_err(|e| anyhow!("History lock poisoned: {e}"))?;
    *guard = None;
    Ok(())
}

/// Serializes tests that use what the process has one of: the history store,
/// the app settings, the workspace, and the query connection a layer up.
#[cfg(test)]
pub(crate) fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Run `f` on an empty history store and empty app settings, both in memory.
#[cfg(test)]
pub(crate) fn with_test_history(f: impl FnOnce()) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            crate::storage::settings::keep_in_memory(false);
            *HISTORY_CONNECTION.lock().unwrap() = None;
        }
    }
    let conn = Connection::open_in_memory().unwrap();
    prepare_schema(&conn).unwrap();
    *HISTORY_CONNECTION.lock().unwrap() = Some(conn);
    crate::storage::settings::keep_in_memory(true);
    let _reset = Reset;
    f();
}

#[cfg(test)]
static TEST_DATA_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Run `f` launched on an app data directory of its own, with real files in
/// it. `f` is given a way to launch again.
#[cfg(test)]
pub(crate) fn with_test_data_dir(f: impl FnOnce(&dyn Fn())) {
    fn shut_down() {
        *HISTORY_CONNECTION.lock().unwrap() = None;
        crate::storage::settings::keep_in_memory(false);
        crate::storage::workspaces::forget_current();
    }
    struct Reset(PathBuf);
    impl Drop for Reset {
        fn drop(&mut self) {
            shut_down();
            *TEST_DATA_DIR.lock().unwrap() = None;
            std::fs::remove_dir_all(&self.0).ok();
        }
    }
    let dir = std::env::temp_dir().join(format!("ducklocal_data_{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    *TEST_DATA_DIR.lock().unwrap() = Some(dir.clone());
    let _reset = Reset(dir);
    let launch = || {
        shut_down();
        init().unwrap();
        crate::storage::settings::init().unwrap();
    };
    launch();
    f(&launch);
}

const MIGRATIONS: &[(i64, &str)] = &[
    (
        1,
        "CREATE TABLE IF NOT EXISTS query_history(
            id BIGINT PRIMARY KEY, sql VARCHAR NOT NULL, started_at VARCHAR NOT NULL,
            duration_ms BIGINT NOT NULL, row_count BIGINT, ok BOOLEAN NOT NULL, error VARCHAR
        );
        CREATE SEQUENCE IF NOT EXISTS query_history_id START 1;",
    ),
    (
        2,
        "CREATE TABLE IF NOT EXISTS attached_files(
            id BIGINT PRIMARY KEY, path VARCHAR NOT NULL, view_name VARCHAR NOT NULL,
            kind VARCHAR NOT NULL, attached_at VARCHAR NOT NULL
        );
        CREATE SEQUENCE IF NOT EXISTS attached_files_id START 1;",
    ),
    (
        3,
        "CREATE TABLE IF NOT EXISTS settings(key VARCHAR PRIMARY KEY, value VARCHAR);",
    ),
    (
        4,
        "ALTER TABLE attached_files ADD COLUMN IF NOT EXISTS sheet VARCHAR;",
    ),
    (
        5,
        "CREATE TABLE IF NOT EXISTS attached_databases(
            id BIGINT PRIMARY KEY, path VARCHAR NOT NULL, alias VARCHAR NOT NULL UNIQUE,
            read_only BOOLEAN NOT NULL, attached_at VARCHAR NOT NULL
        );
        CREATE SEQUENCE IF NOT EXISTS attached_databases_id START 1;",
    ),
    (
        6,
        "ALTER TABLE query_history ADD COLUMN IF NOT EXISTS thread VARCHAR;
        ALTER TABLE query_history ADD COLUMN IF NOT EXISTS title VARCHAR;",
    ),
];

fn in_transaction<T>(conn: &Connection, write: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let tx = conn.unchecked_transaction()?;
    let value = write(&tx)?;
    tx.commit()?;
    Ok(value)
}

pub(crate) fn prepare_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS schema_version(version BIGINT NOT NULL);")?;
    let version = conn
        .query_row("SELECT max(version) FROM schema_version", [], |r| {
            r.get::<_, Option<i64>>(0)
        })?
        .unwrap_or(0);
    if version > SCHEMA_VERSION {
        return Err(anyhow!(
            "History schema {version} is newer than supported version {SCHEMA_VERSION}"
        ));
    }
    // Older builds stamped step 3 or 4 as v5. Finish either interrupted run
    // before the final marker can hide its missing column or registry table.
    if version == 5
        && !conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_version WHERE version = 4)",
            [],
            |r| r.get::<_, bool>(0),
        )?
    {
        in_transaction(conn, |conn| {
            for &(_, sql) in MIGRATIONS.iter().filter(|(v, _)| (4..=5).contains(v)) {
                conn.execute_batch(sql)?;
            }
            conn.execute("INSERT INTO schema_version(version) VALUES (4)", [])?;
            Ok(())
        })?;
    }
    for &(target, sql) in MIGRATIONS {
        if version < target {
            in_transaction(conn, |conn| {
                conn.execute_batch(sql)?;
                conn.execute("INSERT INTO schema_version(version) VALUES (?1)", [target])?;
                Ok(())
            })?;
        }
    }
    Ok(())
}

pub(crate) fn with_connection<T>(f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let guard = HISTORY_CONNECTION
        .lock()
        .map_err(|e| anyhow!("History lock poisoned: {e}"))?;
    crate::storage::epoch::check()?;
    let conn = guard
        .as_ref()
        .ok_or_else(|| anyhow!("History database not initialized"))?;
    f(conn)
}

/// Write `entry` down, and answer the id it was given: its own is not read.
pub fn record(entry: &HistoryEntry) -> Result<i64> {
    with_connection(|conn| record_to(conn, entry))
}

pub fn record_to(conn: &Connection, entry: &HistoryEntry) -> Result<i64> {
    let id = conn.query_row(
        "INSERT INTO query_history(id, sql, started_at, duration_ms, row_count, ok, error,
                                   thread, title)
         VALUES (nextval('query_history_id'), ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         RETURNING id",
        duckdb::params![
            entry.sql,
            entry.started_at,
            entry.duration_ms,
            entry.row_count,
            entry.ok,
            entry.error,
            entry.thread.as_ref().map(|thread| &thread.id),
            entry.thread.as_ref().map(|thread| &thread.title),
        ],
        |row| row.get(0),
    )?;
    Ok(id)
}

/// Most recent first.
pub fn recent(limit: usize) -> Result<Vec<HistoryEntry>> {
    with_connection(|conn| recent_of(conn, limit))
}

pub fn recent_of(conn: &Connection, limit: usize) -> Result<Vec<HistoryEntry>> {
    let mut stmt = conn.prepare(
        "SELECT id, sql, started_at, duration_ms, row_count, ok, error, thread, title
         FROM query_history ORDER BY id DESC LIMIT ?1",
    )?;
    let entries = stmt
        .query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
            Ok(HistoryEntry {
                id: row.get(0)?,
                sql: row.get(1)?,
                started_at: row.get(2)?,
                duration_ms: row.get(3)?,
                row_count: row.get(4)?,
                ok: row.get(5)?,
                error: row.get(6)?,
                thread: row
                    .get::<_, Option<String>>(7)?
                    .map(|id| {
                        Ok::<_, duckdb::Error>(Thread {
                            id,
                            title: row.get::<_, Option<String>>(8)?.unwrap_or_default(),
                        })
                    })
                    .transpose()?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(entries)
}

pub fn now_timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Register a data file (replacing any previous registration of the same
/// path). Called by `state::attach_data_files` the first time a file is
/// attached; later opens reuse the registration, so the sidebar keeps its
/// order instead of moving the file to the end.
/// Single-relation convenience form of [`register_attached_sheets`], kept for
/// tests that register a plain file.
#[cfg(test)]
pub fn register_attached_file(path: &str, view_name: &str, kind: &str) -> Result<()> {
    register_attached_sheets(path, kind, &[(None, view_name.to_string())])
}

#[cfg(test)]
pub fn register_attached_file_to(
    conn: &Connection,
    path: &str,
    view_name: &str,
    kind: &str,
) -> Result<()> {
    register_attached_sheets_to(conn, path, kind, &[(None, view_name.to_string())])
}

/// Register the relations one file attached as, one row each — a workbook has
/// one `(Some(sheet), name)` per imported sheet, other files a single
/// `(None, name)`. Replaces any previous registration of the same path.
pub fn register_attached_sheets(
    path: &str,
    kind: &str,
    entries: &[(Option<String>, String)],
) -> Result<()> {
    with_connection(|conn| register_attached_sheets_to(conn, path, kind, entries))
}

pub(crate) fn append_attached_sheet(path: &str, sheet: &str, name: &str) -> Result<()> {
    with_connection(|conn| insert_sheet(conn, path, "excel", Some(sheet), name, &now_timestamp()))
}

fn insert_sheet(
    conn: &Connection,
    path: &str,
    kind: &str,
    sheet: Option<&str>,
    name: &str,
    now: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO attached_files(id, path, view_name, kind, attached_at, sheet)
         VALUES (nextval('attached_files_id'), ?1, ?2, ?3, ?4, ?5)",
        duckdb::params![path, name, kind, now, sheet],
    )?;
    Ok(())
}

pub fn register_attached_sheets_to(
    conn: &Connection,
    path: &str,
    kind: &str,
    entries: &[(Option<String>, String)],
) -> Result<()> {
    in_transaction(conn, |conn| {
        conn.execute("DELETE FROM attached_files WHERE path = ?1", [path])?;
        let now = now_timestamp();
        for (sheet, view_name) in entries {
            insert_sheet(conn, path, kind, sheet.as_deref(), view_name, &now)?;
        }
        Ok(())
    })
}

/// Registration order (oldest first), matching the sidebar display order.
pub fn attached_files() -> Result<Vec<AttachedFile>> {
    with_connection(attached_files_of)
}

pub fn attached_files_of(conn: &Connection) -> Result<Vec<AttachedFile>> {
    let mut stmt =
        conn.prepare("SELECT id, path, view_name, sheet FROM attached_files ORDER BY id")?;
    let files = stmt
        .query_map([], |row| {
            Ok(AttachedFile {
                id: row.get(0)?,
                path: row.get(1)?,
                view_name: row.get(2)?,
                sheet: row.get(3)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(files)
}

pub fn remove_attached_file(id: i64) -> Result<()> {
    with_connection(|conn| remove_attached_file_of(conn, id))
}

pub fn remove_attached_file_of(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM attached_files WHERE id = ?1", [id])?;
    Ok(())
}

/// Register a database to attach into every connection, replacing any
/// earlier registration of the same path. Another file's registration stays:
/// aliases are chosen clear of registered ones
/// ([`crate::compute::db::database_alias_of`]), so an alias that is still taken is
/// refused by the table's UNIQUE rather than deleted — deleting by alias
/// forgot a file that was only skipped because its drive was not mounted.
pub fn register_attached_database(database: &AttachedDatabase) -> Result<()> {
    with_connection(|conn| register_attached_database_to(conn, database))
}

pub fn register_attached_database_to(conn: &Connection, database: &AttachedDatabase) -> Result<()> {
    in_transaction(conn, |conn| {
        for previous in attached_databases_of(conn)? {
            if crate::storage::files::same_file(
                std::path::Path::new(&crate::storage::files::expand_tilde(&previous.path)),
                std::path::Path::new(&database.path),
            ) {
                conn.execute(
                    "DELETE FROM attached_databases WHERE path = ?1",
                    [&previous.path],
                )?;
            }
        }
        conn.execute(
            "INSERT INTO attached_databases(id, path, alias, read_only, attached_at)
             VALUES (nextval('attached_databases_id'), ?1, ?2, ?3, ?4)",
            duckdb::params![
                database.path,
                database.alias,
                database.read_only,
                now_timestamp()
            ],
        )?;
        Ok(())
    })
}

/// Registration order, oldest first: the order they are attached in.
pub fn attached_databases() -> Result<Vec<AttachedDatabase>> {
    with_connection(attached_databases_of)
}

pub fn attached_databases_of(conn: &Connection) -> Result<Vec<AttachedDatabase>> {
    let mut stmt =
        conn.prepare("SELECT path, alias, read_only FROM attached_databases ORDER BY id")?;
    let databases = stmt
        .query_map([], |row| {
            Ok(AttachedDatabase {
                path: row.get(0)?,
                alias: row.get(1)?,
                read_only: row.get(2)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(databases)
}

pub fn remove_attached_database_of(conn: &Connection, alias: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM attached_databases WHERE lower(alias) = lower(?1)",
        [alias],
    )?;
    Ok(())
}

/// Read a setting kept with this history (`None` when the key was never set):
/// its open tabs, its last database. What the app itself remembers is in
/// [`crate::storage::settings`].
pub fn get_setting(key: &str) -> Result<Option<String>> {
    with_connection(|conn| get_setting_of(conn, key))
}

pub fn get_setting_of(conn: &Connection, key: &str) -> Result<Option<String>> {
    let value = conn
        .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get::<_, String>(0)
        })
        .optional()?;
    Ok(value)
}

/// Persist a setting (replacing any previous value of the same key).
pub fn set_setting(key: &str, value: &str) -> Result<()> {
    with_connection(|conn| set_setting_of(conn, key, value))
}

pub fn set_setting_of(conn: &Connection, key: &str, value: &str) -> Result<()> {
    // One statement, so one commit: this runs on every tab open and close.
    conn.execute(
        "INSERT OR REPLACE INTO settings(key, value) VALUES (?1, ?2)",
        duckdb::params![key, value],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_migrations_and_unbounded_history_limit() {
        let conn = Connection::open_in_memory().unwrap();
        prepare_schema(&conn).unwrap();
        conn.execute("DELETE FROM schema_version WHERE version >= 4", [])
            .unwrap();
        prepare_schema(&conn).unwrap();
        assert!(recent_of(&conn, usize::MAX).unwrap().is_empty());
        conn.execute_batch("DELETE FROM schema_version WHERE version IN (4, 6); DROP TABLE attached_databases; ALTER TABLE attached_files DROP sheet").unwrap();
        prepare_schema(&conn).unwrap();
        assert!(attached_databases_of(&conn).unwrap().is_empty());
        assert!(attached_files_of(&conn).unwrap().is_empty());
        conn.execute("INSERT INTO schema_version VALUES (99)", [])
            .unwrap();
        assert!(prepare_schema(&conn).is_err());
    }

    #[test]
    fn failed_registration_rolls_back_and_preserves_prior_rows() {
        let conn = Connection::open_in_memory().unwrap();
        prepare_schema(&conn).unwrap();
        let logs = AttachedDatabase {
            path: "/a/logs.duckdb".into(),
            alias: "logs".into(),
            read_only: false,
        };
        let metrics = AttachedDatabase {
            path: "/a/metrics.duckdb".into(),
            alias: "metrics".into(),
            read_only: false,
        };
        register_attached_database_to(&conn, &logs).unwrap();
        register_attached_database_to(&conn, &metrics).unwrap();

        // Re-registering an existing path with a colliding alias must fail
        // atomically without deleting its previous registration.
        let colliding = AttachedDatabase {
            path: "/a/metrics.duckdb".into(),
            alias: "logs".into(),
            read_only: true,
        };
        assert!(register_attached_database_to(&conn, &colliding).is_err());
        assert_eq!(attached_databases_of(&conn).unwrap(), vec![logs, metrics]);

        // Mid-loop failure in `register_attached_sheets_to` must also roll back
        // the preceding DELETE so prior sheet rows are preserved.
        let constrained = Connection::open_in_memory().unwrap();
        constrained
            .execute_batch(
                "CREATE TABLE attached_files(
                    id BIGINT PRIMARY KEY,
                    path VARCHAR NOT NULL,
                    view_name VARCHAR NOT NULL CHECK (view_name <> 'bad'),
                    kind VARCHAR NOT NULL,
                    attached_at VARCHAR NOT NULL,
                    sheet VARCHAR
                );
                CREATE SEQUENCE attached_files_id START 1;",
            )
            .unwrap();
        register_attached_sheets_to(
            &constrained,
            "/data/book.xlsx",
            "excel",
            &[(Some("Initial".into()), "initial_view".into())],
        )
        .unwrap();
        let err = register_attached_sheets_to(
            &constrained,
            "/data/book.xlsx",
            "excel",
            &[
                (Some("First".into()), "ok_view".into()),
                (Some("Second".into()), "bad".into()),
            ],
        );
        assert!(err.is_err());
        let files = attached_files_of(&constrained).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].view_name, "initial_view");
        assert_eq!(files[0].sheet.as_deref(), Some("Initial"));
    }

    #[test]
    fn migrations_record_step_versions_and_recover_from_failed_step() {
        let fresh = Connection::open_in_memory().unwrap();
        prepare_schema(&fresh).unwrap();
        let mut stmt = fresh
            .prepare("SELECT version FROM schema_version ORDER BY version")
            .unwrap();
        let versions: Vec<i64> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(versions, vec![1, 2, 3, 4, 5, 6]);

        // Simulate a v2 store where step 4 fails (`attached_files` missing).
        // Step 3 must stamp version 3 (not 5) so step 4 & 5 still run later.
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version(version BIGINT NOT NULL);
             INSERT INTO schema_version(version) VALUES (1), (2);",
        )
        .unwrap();
        conn.execute_batch(MIGRATIONS[0].1).unwrap();
        assert!(prepare_schema(&conn).is_err());
        let max_version: i64 = conn
            .query_row("SELECT max(version) FROM schema_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(max_version, 3);

        // Once the v2 table is present, re-running completes the rest.
        conn.execute_batch(
            "CREATE TABLE attached_files(
                id BIGINT PRIMARY KEY,
                path VARCHAR NOT NULL,
                view_name VARCHAR NOT NULL,
                kind VARCHAR NOT NULL,
                attached_at VARCHAR NOT NULL
            );
            CREATE SEQUENCE attached_files_id START 1;",
        )
        .unwrap();
        prepare_schema(&conn).unwrap();
        let max_version: i64 = conn
            .query_row("SELECT max(version) FROM schema_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(max_version, SCHEMA_VERSION);
        assert!(attached_databases_of(&conn).unwrap().is_empty());
    }

    #[test]
    fn history_roundtrip() {
        let conn = Connection::open_in_memory().unwrap();
        prepare_schema(&conn).unwrap();
        record_to(
            &conn,
            &HistoryEntry {
                id: 0,
                sql: "SELECT 1".into(),
                started_at: "2026-09-10 09:41:22".into(),
                duration_ms: 12,
                row_count: Some(1),
                ok: true,
                error: None,
                thread: None,
            },
        )
        .unwrap();
        let broken = record_to(
            &conn,
            &HistoryEntry {
                id: 0,
                sql: "SELECT broken".into(),
                started_at: "2026-09-10 09:42:00".into(),
                duration_ms: 3,
                row_count: None,
                ok: false,
                error: Some("parser error".into()),
                thread: Some(Thread {
                    id: "t1".into(),
                    title: "Revenue".into(),
                }),
            },
        )
        .unwrap();
        let entries = recent_of(&conn, 10).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].sql, "SELECT broken");
        assert!(!entries[0].ok);
        assert_eq!(entries[1].row_count, Some(1));
        assert_eq!(entries[0].id, broken, "a run is told its own id");
        assert_eq!(entries[0].thread.as_ref().unwrap().title, "Revenue");
        assert_eq!(entries[1].thread, None);
    }

    #[test]
    fn runs_recorded_before_threads_are_kept_without_one() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE schema_version(version BIGINT NOT NULL);")
            .unwrap();
        for (version, sql) in MIGRATIONS.iter().filter(|(version, _)| *version <= 5) {
            conn.execute_batch(sql).unwrap();
            conn.execute("INSERT INTO schema_version VALUES (?1)", [version])
                .unwrap();
        }
        conn.execute_batch(
            "INSERT INTO query_history
             VALUES (nextval('query_history_id'), 'SELECT 1', '2026-12-01 10:00:00', 1, 1, true, NULL)",
        )
        .unwrap();
        prepare_schema(&conn).unwrap();
        let entries = recent_of(&conn, 10).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].sql, "SELECT 1");
        assert_eq!(entries[0].thread, None);
    }

    #[test]
    fn attached_files_roundtrip() {
        let conn = Connection::open_in_memory().unwrap();
        prepare_schema(&conn).unwrap();
        register_attached_file_to(&conn, "~/data/orders.parquet", "orders", "parquet").unwrap();
        register_attached_file_to(&conn, "~/data/customers.csv", "customers", "csv").unwrap();
        // Re-registering the same path replaces the old row.
        register_attached_file_to(&conn, "~/data/orders.parquet", "orders", "parquet").unwrap();

        let files = attached_files_of(&conn).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].view_name, "customers");
        assert_eq!(files[1].view_name, "orders");
        let (kind, attached_at): (String, String) = conn
            .query_row(
                "SELECT kind, attached_at FROM attached_files WHERE view_name = 'orders'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(kind, "parquet");
        assert!(!attached_at.is_empty());

        remove_attached_file_of(&conn, files[0].id).unwrap();
        let files = attached_files_of(&conn).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].view_name, "orders");
    }

    #[test]
    fn a_workbook_registers_one_row_per_sheet() {
        let conn = Connection::open_in_memory().unwrap();
        prepare_schema(&conn).unwrap();
        register_attached_sheets_to(
            &conn,
            "~/data/sales.xlsx",
            "excel",
            &[
                (Some("Orders".to_string()), "sales".to_string()),
                (Some("Extra".to_string()), "sales_Extra".to_string()),
            ],
        )
        .unwrap();

        let files = attached_files_of(&conn).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].sheet.as_deref(), Some("Orders"));
        assert_eq!(files[0].view_name, "sales");
        assert_eq!(files[1].sheet.as_deref(), Some("Extra"));

        // Re-registering the path replaces all of its rows, not one of them.
        register_attached_file_to(&conn, "~/data/sales.xlsx", "sales", "excel").unwrap();
        let files = attached_files_of(&conn).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].sheet, None);
    }

    #[test]
    fn attached_databases_register_by_alias_and_path() {
        let conn = Connection::open_in_memory().unwrap();
        prepare_schema(&conn).unwrap();
        let db = |path: &str, alias: &str| AttachedDatabase {
            path: path.into(),
            alias: alias.into(),
            read_only: false,
        };
        register_attached_database_to(&conn, &db("/a/logs.duckdb", "logs")).unwrap();
        register_attached_database_to(&conn, &db("/a/metrics.duckdb", "metrics")).unwrap();
        // The same path again, read-only now: replaced, not duplicated.
        register_attached_database_to(
            &conn,
            &AttachedDatabase {
                read_only: true,
                ..db("/a/logs.duckdb", "logs")
            },
        )
        .unwrap();
        let all = attached_databases_of(&conn).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].alias, "metrics");
        assert!(all[1].read_only);
        // Another file under an alias already registered is refused by the
        // store, and the registration it would have replaced stays.
        assert!(register_attached_database_to(&conn, &db("/b/logs.duckdb", "logs")).is_err());
        let all = attached_databases_of(&conn).unwrap();
        assert_eq!(all.len(), 2);
        assert!(all.iter().any(|d| d.path == "/a/logs.duckdb"));
        remove_attached_database_of(&conn, "metrics").unwrap();
        assert_eq!(attached_databases_of(&conn).unwrap().len(), 1);
    }

    #[test]
    fn a_v4_registry_migrates_to_v5() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version(version BIGINT NOT NULL);
             INSERT INTO schema_version(version) VALUES (1), (2), (3), (4);",
        )
        .unwrap();
        conn.execute_batch(MIGRATIONS[0].1).unwrap();
        prepare_schema(&conn).unwrap();
        assert!(attached_databases_of(&conn).unwrap().is_empty());
    }

    #[test]
    fn a_v3_registry_migrates_to_v4() {
        let conn = Connection::open_in_memory().unwrap();
        // The v3 schema, as a database that predates the sheet column holds it.
        conn.execute_batch(MIGRATIONS[0].1).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version(version BIGINT NOT NULL);
             INSERT INTO schema_version(version) VALUES (1), (2), (3);
             CREATE TABLE attached_files(
                id BIGINT PRIMARY KEY,
                path VARCHAR NOT NULL,
                view_name VARCHAR NOT NULL,
                kind VARCHAR NOT NULL,
                attached_at VARCHAR NOT NULL
            );
            CREATE SEQUENCE attached_files_id START 1;
            INSERT INTO attached_files(id, path, view_name, kind, attached_at)
             VALUES (nextval('attached_files_id'), '/tmp/a.csv', 'a', 'csv', '2026-09-01 00:00:00');",
        )
        .unwrap();

        prepare_schema(&conn).unwrap();

        let files = attached_files_of(&conn).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].view_name, "a");
        assert_eq!(files[0].sheet, None);
        // And the migrated table accepts sheet rows.
        register_attached_sheets_to(
            &conn,
            "/tmp/a.xlsx",
            "excel",
            &[(Some("S".to_string()), "a".to_string())],
        )
        .unwrap();
        assert_eq!(attached_files_of(&conn).unwrap().len(), 2);
    }

    #[test]
    fn prepare_schema_is_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        prepare_schema(&conn).unwrap();
        prepare_schema(&conn).unwrap();
        register_attached_file_to(&conn, "/tmp/a.csv", "a", "csv").unwrap();
        assert_eq!(attached_files_of(&conn).unwrap().len(), 1);
    }

    #[test]
    fn settings_roundtrip() {
        let conn = Connection::open_in_memory().unwrap();
        prepare_schema(&conn).unwrap();
        assert_eq!(get_setting_of(&conn, "language").unwrap(), None);
        set_setting_of(&conn, "language", "en").unwrap();
        assert_eq!(
            get_setting_of(&conn, "language").unwrap(),
            Some("en".into())
        );
        // Re-setting the same key replaces the old value.
        set_setting_of(&conn, "language", "zh").unwrap();
        assert_eq!(
            get_setting_of(&conn, "language").unwrap(),
            Some("zh".into())
        );
    }
}
