//! Query history & app-wide settings persistence (separate DuckDB file in app data dir).

use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};

use anyhow::{anyhow, Result};
use duckdb::{Connection, OptionalExt};

const SCHEMA_VERSION: i64 = 5;

static HISTORY_CONNECTION: LazyLock<Arc<Mutex<Option<Connection>>>> =
    LazyLock::new(|| Arc::new(Mutex::new(None)));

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
];

#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub id: i64,
    pub sql: String,
    pub started_at: String,
    pub duration_ms: i64,
    pub row_count: Option<i64>,
    pub ok: bool,
    pub error: Option<String>,
}

/// Data file registered in sidebar; workbooks register one row per sheet.
#[derive(Clone, Debug)]
pub struct AttachedFile {
    pub id: i64,
    pub path: String,
    pub view_name: String,
    pub sheet: Option<String>,
}

/// Database attached beside the open one, re-attached on every new connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachedDatabase {
    pub path: String,
    pub alias: String,
    pub read_only: bool,
}

pub(crate) fn resolve_data_dir(override_dir: Option<std::ffi::OsString>) -> Result<PathBuf> {
    if let Some(dir) = override_dir.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let dirs = directories::ProjectDirs::from("", "", "DuckLocal")
        .ok_or_else(|| anyhow!("Cannot resolve app data directory"))?;
    Ok(dirs.data_dir().to_path_buf())
}

pub(crate) fn data_dir() -> Result<PathBuf> {
    resolve_data_dir(std::env::var_os("DUCKLOCAL_DATA_DIR"))
}

fn history_path() -> Result<PathBuf> {
    let dir = data_dir()?;
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join("history.duckdb"))
}

/// Open and migrate the history database (idempotent so repeated startup calls reuse one instance).
pub fn init() -> Result<()> {
    let mut guard = HISTORY_CONNECTION
        .lock()
        .map_err(|e| anyhow!("History lock poisoned: {e}"))?;
    if guard.is_some() {
        return Ok(());
    }
    let path = history_path()?;
    let config = crate::db::config()?.threads(1)?.max_memory("64MB")?;
    let conn = Connection::open_with_flags(path, config)?;
    prepare_schema(&conn)?;
    *guard = Some(conn);
    Ok(())
}

#[cfg(test)]
pub(crate) fn with_test_history(f: impl FnOnce()) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            *HISTORY_CONNECTION.lock().unwrap() = None;
        }
    }
    let conn = Connection::open_in_memory().unwrap();
    prepare_schema(&conn).unwrap();
    *HISTORY_CONNECTION.lock().unwrap() = Some(conn);
    let _reset = Reset;
    f();
}

fn in_transaction<T>(conn: &Connection, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    conn.execute_batch("BEGIN TRANSACTION")?;
    match f(conn) {
        Ok(value) => {
            conn.execute_batch("COMMIT")?;
            Ok(value)
        }
        Err(error) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(error)
        }
    }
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

fn with_connection<T>(f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let guard = HISTORY_CONNECTION
        .lock()
        .map_err(|e| anyhow!("History lock poisoned: {e}"))?;
    let conn = guard
        .as_ref()
        .ok_or_else(|| anyhow!("History database not initialized"))?;
    f(conn)
}

pub fn record(entry: &HistoryEntry) -> Result<()> {
    with_connection(|conn| record_to(conn, entry))
}

pub fn record_to(conn: &Connection, entry: &HistoryEntry) -> Result<()> {
    conn.execute(
        "INSERT INTO query_history(id, sql, started_at, duration_ms, row_count, ok, error)
         VALUES (nextval('query_history_id'), ?1, ?2, ?3, ?4, ?5, ?6)",
        duckdb::params![
            entry.sql,
            entry.started_at,
            entry.duration_ms,
            entry.row_count,
            entry.ok,
            entry.error,
        ],
    )?;
    Ok(())
}

pub fn recent(limit: usize) -> Result<Vec<HistoryEntry>> {
    with_connection(|conn| recent_of(conn, limit))
}

pub fn recent_of(conn: &Connection, limit: usize) -> Result<Vec<HistoryEntry>> {
    let mut stmt = conn.prepare(
        "SELECT id, sql, started_at, duration_ms, row_count, ok, error
         FROM query_history ORDER BY id DESC LIMIT ?1",
    )?;
    Ok(stmt
        .query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |r| {
            Ok(HistoryEntry {
                id: r.get(0)?,
                sql: r.get(1)?,
                started_at: r.get(2)?,
                duration_ms: r.get(3)?,
                row_count: r.get(4)?,
                ok: r.get(5)?,
                error: r.get(6)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?)
}

pub fn now_timestamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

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

pub fn register_attached_sheets(
    path: &str,
    kind: &str,
    entries: &[(Option<String>, String)],
) -> Result<()> {
    with_connection(|conn| register_attached_sheets_to(conn, path, kind, entries))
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
            conn.execute(
                "INSERT INTO attached_files(id, path, view_name, kind, attached_at, sheet)
                 VALUES (nextval('attached_files_id'), ?1, ?2, ?3, ?4, ?5)",
                duckdb::params![path, view_name, kind, now, sheet],
            )?;
        }
        Ok(())
    })
}

pub fn attached_files() -> Result<Vec<AttachedFile>> {
    with_connection(attached_files_of)
}

pub fn attached_files_of(conn: &Connection) -> Result<Vec<AttachedFile>> {
    let mut stmt =
        conn.prepare("SELECT id, path, view_name, sheet FROM attached_files ORDER BY id")?;
    Ok(stmt
        .query_map([], |r| {
            Ok(AttachedFile {
                id: r.get(0)?,
                path: r.get(1)?,
                view_name: r.get(2)?,
                sheet: r.get(3)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?)
}

pub fn remove_attached_file(id: i64) -> Result<()> {
    with_connection(|conn| remove_attached_file_of(conn, id))
}

pub fn remove_attached_file_of(conn: &Connection, id: i64) -> Result<()> {
    conn.execute("DELETE FROM attached_files WHERE id = ?1", [id])?;
    Ok(())
}

/// Register a database to re-attach on every connection (replaces by path; UNIQUE alias protects unmounted paths).
pub fn register_attached_database(database: &AttachedDatabase) -> Result<()> {
    with_connection(|conn| register_attached_database_to(conn, database))
}

pub fn register_attached_database_to(conn: &Connection, database: &AttachedDatabase) -> Result<()> {
    in_transaction(conn, |conn| {
        conn.execute(
            "DELETE FROM attached_databases WHERE path = ?1",
            [&database.path],
        )?;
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

pub fn attached_databases() -> Result<Vec<AttachedDatabase>> {
    with_connection(attached_databases_of)
}

pub fn attached_databases_of(conn: &Connection) -> Result<Vec<AttachedDatabase>> {
    let mut stmt =
        conn.prepare("SELECT path, alias, read_only FROM attached_databases ORDER BY id")?;
    Ok(stmt
        .query_map([], |r| {
            Ok(AttachedDatabase {
                path: r.get(0)?,
                alias: r.get(1)?,
                read_only: r.get(2)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?)
}

pub fn remove_attached_database(alias: &str) -> Result<()> {
    with_connection(|conn| remove_attached_database_of(conn, alias))
}

pub fn remove_attached_database_of(conn: &Connection, alias: &str) -> Result<()> {
    conn.execute("DELETE FROM attached_databases WHERE alias = ?1", [alias])?;
    Ok(())
}

pub fn get_setting(key: &str) -> Result<Option<String>> {
    with_connection(|conn| get_setting_of(conn, key))
}

pub fn get_setting_of(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get::<_, String>(0)
        })
        .optional()?)
}

pub fn set_setting(key: &str, value: &str) -> Result<()> {
    with_connection(|conn| set_setting_of(conn, key, value))
}

pub fn set_setting_of(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO settings(key, value) VALUES (?1, ?2)",
        duckdb::params![key, value],
    )?;
    Ok(())
}

pub(crate) fn get_json_setting<T: serde::de::DeserializeOwned + Default>(
    key: &str,
    label: &str,
) -> T {
    match get_setting(key) {
        Ok(Some(json)) => serde_json::from_str(&json).unwrap_or_default(),
        Ok(None) => T::default(),
        Err(error) => {
            tracing::warn!("Could not read {label}: {error}");
            T::default()
        }
    }
}

pub(crate) fn set_json_setting<T: serde::Serialize + ?Sized>(key: &str, value: &T, label: &str) {
    let json = serde_json::to_string(value).unwrap_or_else(|_| "[]".to_string());
    if let Err(error) = set_setting(key, &json) {
        tracing::warn!("Could not remember {label}: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            },
        )
        .unwrap();
        record_to(
            &conn,
            &HistoryEntry {
                id: 0,
                sql: "SELECT broken".into(),
                started_at: "2026-09-10 09:42:00".into(),
                duration_ms: 3,
                row_count: None,
                ok: false,
                error: Some("parser error".into()),
            },
        )
        .unwrap();
        let entries = recent_of(&conn, 10).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].sql, "SELECT broken");
        assert!(!entries[0].ok);
        assert_eq!(entries[1].row_count, Some(1));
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
        prepare_schema(&conn).unwrap();
        assert!(attached_databases_of(&conn).unwrap().is_empty());
    }

    #[test]
    fn a_v3_registry_migrates_to_v4() {
        let conn = Connection::open_in_memory().unwrap();
        // The v3 schema, as a database that predates the sheet column holds it.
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
        assert_eq!(versions, vec![1, 2, 3, 4, 5]);

        // Simulate a v2 store where step 4 fails (`attached_files` missing).
        // Step 3 must stamp version 3 (not 5) so step 4 & 5 still run later.
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_version(version BIGINT NOT NULL);
             INSERT INTO schema_version(version) VALUES (1), (2);",
        )
        .unwrap();
        assert!(prepare_schema(&conn).is_err());
        let max_version: i64 = conn
            .query_row("SELECT max(version) FROM schema_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(max_version, 3);

        // Once the v2 table is present, re-running completes v4 and v5.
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
    fn data_dir_override_uses_non_empty_env_value() {
        let custom = PathBuf::from("/tmp/ducklocal-isolated-history");
        assert_eq!(
            resolve_data_dir(Some(custom.as_os_str().to_os_string())).unwrap(),
            custom
        );
        let fallback = resolve_data_dir(Some(std::ffi::OsString::new())).unwrap();
        assert_eq!(fallback, resolve_data_dir(None).unwrap());
    }
}
