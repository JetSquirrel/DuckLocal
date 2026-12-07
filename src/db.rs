//! DuckDB connection management.
//!
//! One global connection behind a mutex: `duckdb::Connection` is `Send` but
//! not `Sync`, so all access serializes through `with_connection`.
//! All functions here are blocking; UI code must call them via `smol::unblock`.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex};

use anyhow::{anyhow, Result};
use duckdb::{Connection, OptionalExt};

use crate::i18n::trf;

static CONNECTION: LazyLock<Arc<Mutex<Option<Connection>>>> =
    LazyLock::new(|| Arc::new(Mutex::new(None)));

/// The window connection's interrupt handle, kept apart from [`CONNECTION`]:
/// a running query holds that lock for as long as it runs, so a Stop button
/// that had to take it would wait for the very query it means to stop.
static INTERRUPT: LazyLock<Mutex<Option<Arc<duckdb::InterruptHandle>>>> =
    LazyLock::new(|| Mutex::new(None));

/// Interrupt whatever the window's connection is running. The query fails
/// with DuckDB's "Interrupted" error; with nothing running, nothing happens.
pub fn interrupt() {
    if let Ok(handle) = INTERRUPT.lock() {
        if let Some(handle) = handle.as_ref() {
            handle.interrupt();
        }
    }
}

/// Where every connection DuckLocal opens starts — the window's, the CLI's,
/// the history store's — before each adds its own settings. DuckDB installs
/// a known extension the first time a query needs one, which is a download
/// from extensions.duckdb.org nobody asked for; DuckLocal makes no request
/// nobody asked for, so that is off. An extension already installed (from
/// the Extensions tab, or an explicit `INSTALL`) still loads on its own.
///
/// Since DuckDB 2.0 an untyped NULL (`SELECT NULL`, `{'a': NULL}`) keeps its
/// own type and comes back as Arrow's Null, which duckdb-rs's `Row::get_ref`
/// and `Value::from` panic on; the legacy setting types it as before.
///
/// DuckDB 2.0 also writes a new database file in its own format, which no
/// 1.x release opens. A file DuckLocal creates is often opened elsewhere
/// (the duckdb CLI, Python, DBeaver), so it is written as 1.x wrote it.
pub(crate) fn config() -> duckdb::Result<duckdb::Config> {
    duckdb::Config::default()
        .with("autoinstall_known_extensions", "false")?
        .with("legacy_disable_null_type", "true")?
        .with("storage_compatibility_version", "v1.0.0")
}

/// How the current database was opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DatabaseTarget {
    File(String),
    Memory,
}

impl DatabaseTarget {
    /// The database's path, for the chrome to name — `None` in memory, where
    /// `:memory:` is jargon for the default and says nothing worth a glance.
    pub fn file_label(&self) -> Option<String> {
        match self {
            DatabaseTarget::File(path) => Some(compact_home(path)),
            DatabaseTarget::Memory => None,
        }
    }
}

/// `$HOME`, read once. `file_label` runs on every frame of both the title
/// bar and the status bar, so it should not go back to the environment each
/// time. Windows does not set `HOME` outside a Unix-style shell; its home is
/// `USERPROFILE`.
fn home() -> Option<&'static str> {
    static HOME: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .ok()
            .map(|home| home.trim_end_matches(std::path::is_separator).to_string())
            .filter(|home| !home.is_empty())
    })
    .as_deref()
}

/// Display `$HOME` as `~`.
pub(crate) fn compact_home(path: &str) -> String {
    match home() {
        Some(home) => compact_home_under(path, home),
        None => path.to_string(),
    }
}

/// `path` with a leading `home` shown as `~` — only at a path boundary, so a
/// home of `/Users/al` leaves `/Users/alice/x` alone.
fn compact_home_under(path: &str, home: &str) -> String {
    match path.strip_prefix(home) {
        Some(rest) if rest.is_empty() || rest.starts_with(std::path::is_separator) => {
            format!("~{rest}")
        }
        _ => path.to_string(),
    }
}

/// Replace a `~/` prefix (or `~\` on Windows) with `$HOME` expanded.
pub fn expand_tilde(path: &str) -> String {
    let mut chars = path.chars();
    if chars.next() == Some('~') && chars.next().is_some_and(std::path::is_separator) {
        if let Some(home) = home() {
            return format!("{home}{}", &path[1..]);
        }
    }
    path.to_string()
}

/// Open a file-backed database, replacing any current connection.
/// Parent directories are created when missing.
pub fn open_file(path: &str) -> Result<()> {
    let expanded = expand_tilde(path);
    if let Some(parent) = std::path::Path::new(&expanded).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let connection = open_without_a_second_instance(&expanded).map_err(|e| {
        anyhow!(crate::storage::explain_error(
            &expanded,
            e,
            crate::i18n::current()
        ))
    })?;
    replace(Some(connection))
}

/// Open `path` without a second DuckDB instance on a file our own database
/// already holds: reuse the primary instance, or release a matching
/// attachment before opening the file as primary. Keep the old primary alive
/// until the open succeeds.
///
/// Windows refuses the second instance outright. macOS and Linux let it
/// open, and that is worse: file locks there belong to the process, so
/// dropping the old instance afterwards released the lock the new one relied
/// on, and a read-write attachment could be checkpointed by both.
fn open_without_a_second_instance(path: &str) -> Result<Connection> {
    let guard = lock()?;
    let Some(conn) = guard.as_ref() else {
        return Ok(Connection::open_with_flags(path, config()?)?);
    };
    let canonical = crate::sources::canonical_file_path(path).ok();
    let databases = {
        let mut stmt = conn.prepare(
            "SELECT database_name, path, readonly FROM duckdb_databases() \
             WHERE NOT internal ORDER BY database_oid",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(DatabaseAttachment {
                alias: r.get(0)?,
                path: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                read_only: r.get(2)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()?
    };
    let existing = databases.iter().position(|database| {
        canonical.is_some() && crate::sources::canonical_file_path(&database.path).ok() == canonical
    });
    match existing {
        Some(0) => Ok(conn.try_clone()?),
        Some(ix) => {
            let attachment = &databases[ix];
            let current: String = conn.query_row("SELECT current_database()", [], |r| r.get(0))?;
            detach_database_of(conn, &attachment.alias)?;
            match Connection::open_with_flags(path, config()?) {
                Ok(opened) => Ok(opened),
                Err(error) => {
                    // A failed switch must not leave the old workspace with
                    // a missing attachment or a different default database.
                    attach_database_of(conn, attachment)?;
                    conn.execute_batch(&format!("USE {}", crate::sql::ident(&current)))?;
                    Err(error.into())
                }
            }
        }
        None => Ok(Connection::open_with_flags(path, config()?)?),
    }
}

/// Open an in-memory database, replacing any current connection.
pub fn open_memory() -> Result<()> {
    replace(Some(Connection::open_in_memory_with_flags(config()?)?))
}

pub fn close() -> Result<()> {
    replace(None)
}

/// The open database (the one the connection was opened on, whatever `USE`
/// says now): its name, and its file when it has one.
pub(crate) fn open_database_of(conn: &Connection) -> Result<(String, Option<String>)> {
    let (name, file): (String, Option<String>) = conn.query_row(
        "SELECT database_name, path FROM duckdb_databases() \
         WHERE NOT internal ORDER BY database_oid LIMIT 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((name, file.filter(|file| !file.is_empty())))
}

/// How many tables and views end with this connection: the ones made in the
/// in-memory database, apart from the views DuckLocal makes from attached
/// files, which the next connection gets again. Nothing when the open
/// database is a file. Temporary ones are not counted: they were asked to
/// end.
pub fn unsaved_objects_of(conn: &Connection) -> Result<usize> {
    let (name, file) = open_database_of(conn)?;
    if file.is_some() {
        return Ok(0);
    }
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM (
             SELECT comment FROM duckdb_tables()
             WHERE database_name = ?1 AND NOT internal AND NOT temporary
             UNION ALL
             SELECT comment FROM duckdb_views()
             WHERE database_name = ?1 AND NOT internal AND NOT temporary
         ) WHERE comment IS DISTINCT FROM ?2",
        duckdb::params![name, OWNED_COMMENT],
        |r| r.get(0),
    )?;
    Ok(count as usize)
}

/// The alias the file being written is attached under while
/// [`copy_memory_database_of`] fills it.
const SAVE_ALIAS: &str = "__ducklocal_save";

/// Copy everything the in-memory database holds (schemas, tables with their
/// rows, views, macros, sequences, comments) into a new database file at
/// `path`. The connection stays on the in-memory database; the caller opens
/// the file afterwards.
///
/// Refused when the open database is a file already, where there is nothing
/// to save. A copy that fails leaves no file behind.
pub fn copy_memory_database_of(conn: &Connection, path: &str) -> Result<()> {
    let (name, file) = open_database_of(conn)?;
    if let Some(file) = file {
        return Err(anyhow!(trf("error.save_database.not_memory", &[&file])));
    }
    attach_database_of(
        conn,
        &DatabaseAttachment {
            path: path.to_string(),
            alias: SAVE_ALIAS.to_string(),
            read_only: false,
        },
    )?;
    let copied = conn.execute_batch(&format!(
        "COPY FROM DATABASE {} TO \"{SAVE_ALIAS}\"",
        crate::sql::ident(&name)
    ));
    // Detached either way: the file must not stay open under this instance
    // when it is opened as the main database next, or removed after a failure.
    let detached = conn.execute_batch(&format!("DETACH \"{SAVE_ALIAS}\""));
    if copied.is_err() || detached.is_err() {
        std::fs::remove_file(path).ok();
        std::fs::remove_file(format!("{path}.wal")).ok();
    }
    copied?;
    detached?;
    Ok(())
}

/// Load ICU up front, when it is installed. DuckDB otherwise autoloads it
/// in the middle of binding the first statement that needs it (`AT TIME
/// ZONE`, a TIMESTAMPTZ), and the rest of that statement then finds none of
/// the functions ICU overloads: `strftime(ts AT TIME ZONE 'Asia/Shanghai',
/// '%m-%d')` fails with "No function matches" and no candidates, and works
/// when run again. Not installed, the LOAD fails without a download
/// (`config` turns autoinstall off) and nothing changes.
pub(crate) fn preload_extensions(conn: &Connection) {
    let _ = conn.execute_batch("LOAD icu");
}

/// Put the process on `connection`, releasing whatever it was on.
fn replace(connection: Option<Connection>) -> Result<()> {
    crate::overview_cache::data_changed();
    if let Some(conn) = &connection {
        preload_extensions(conn);
    }
    let handle = connection.as_ref().map(Connection::interrupt_handle);
    let mut guard = lock()?;
    *guard = connection;
    if let Ok(mut interrupt) = INTERRUPT.lock() {
        *interrupt = handle;
    }
    Ok(())
}

#[cfg(test)]
pub fn is_connected() -> bool {
    lock().map(|g| g.is_some()).unwrap_or(false)
}

/// Run `f` with the current connection. All blocking DB work goes through here.
pub fn with_connection<T>(f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    let guard = lock()?;
    let conn = guard
        .as_ref()
        .ok_or_else(|| anyhow!("No database connected"))?;
    f(conn)
}

/// `with_connection`, unless something holds the connection: `None` then, for
/// a caller on the window's thread that must not wait for a running query.
pub fn try_with_connection<T>(f: impl FnOnce(&Connection) -> Result<T>) -> Option<Result<T>> {
    let guard = CONNECTION.try_lock().ok()?;
    guard.as_ref().map(f)
}

fn lock() -> Result<std::sync::MutexGuard<'static, Option<Connection>>> {
    CONNECTION
        .lock()
        .map_err(|e| anyhow!("Database lock poisoned: {e}"))
}

/// Serializes tests that use the process-global connection: `open_memory` and
/// `close` swap it out from under whoever else is running.
#[cfg(test)]
pub(crate) fn connection_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Server metadata for the status bar.
#[derive(Clone, Debug)]
pub struct ServerInfo {
    /// For a file database: the oldest DuckDB that reads it (`v1.0.0+`).
    pub storage: Option<String>,
    /// For a file database: the DuckDB that created it, where its header
    /// says.
    pub created_by: Option<String>,
}

pub fn server_info_of(conn: &Connection) -> Result<ServerInfo> {
    let (path, storage): (Option<String>, Option<String>) = conn
        .query_row(
            "SELECT path, tags['storage_version'] FROM duckdb_databases() \
             WHERE database_name = current_database()",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or_default();
    let created_by = path
        .and_then(|path| crate::storage::file_kind(&path))
        .and_then(|kind| match kind {
            crate::storage::FileKind::Duckdb { created_by, .. } => created_by,
            _ => None,
        });
    Ok(ServerInfo {
        storage,
        created_by,
    })
}

pub fn server_info() -> Result<ServerInfo> {
    with_connection(server_info_of)
}

/// The extension that says what a data file holds. DuckDB reads gzipped text
/// as it reads plain text, and logs such as CloudTrail's arrive as `.json.gz`,
/// so `.gz` says nothing by itself. A gzipped Parquet file is not one DuckDB
/// can read.
fn data_extension(path: &str) -> Option<String> {
    let path = std::path::Path::new(path);
    let ext = path.extension()?.to_string_lossy().to_lowercase();
    if ext != "gz" {
        return Some(ext);
    }
    let inner = std::path::Path::new(path.file_stem()?)
        .extension()?
        .to_string_lossy()
        .to_lowercase();
    (inner != "parquet").then_some(inner)
}

/// DuckDB table-function reader for a data file extension, if supported.
pub(crate) fn data_file_reader(path: &str) -> Option<&'static str> {
    let ext = data_extension(path)?;
    match ext.as_str() {
        "csv" | "tsv" | "txt" => Some("read_csv_auto"),
        "parquet" => Some("read_parquet"),
        "json" | "ndjson" | "jsonl" => Some("read_json_auto"),
        _ => None,
    }
}

/// Whether `path` is an Excel/ODS workbook, which calamine imports as tables.
pub fn is_excel_file(path: &str) -> bool {
    let ext = std::path::Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase());
    matches!(ext.as_deref(), Some("xlsx" | "xls" | "xlsb" | "ods"))
}

/// Whether `path` is a data file that can be attached.
pub fn is_data_file(path: &str) -> bool {
    data_file_reader(path).is_some() || is_excel_file(path)
}

/// Coarse kind label for a data file extension, stored in the registry.
pub fn data_file_kind(path: &str) -> Option<&'static str> {
    if is_excel_file(path) {
        return Some("excel");
    }
    let ext = data_extension(path)?;
    match ext.as_str() {
        "csv" | "tsv" | "txt" => Some("csv"),
        "parquet" => Some("parquet"),
        "json" | "ndjson" | "jsonl" => Some("json"),
        _ => None,
    }
}

/// Expose a data file in the current connection and answer the relations it
/// created as `(sheet, name)` pairs: a CSV/TSV/Parquet/JSON file becomes one
/// view (sheet `None`); a workbook becomes one table per non-empty sheet —
/// the first sheet takes the file stem, the others `{stem}_{sheet name}` —
/// each with a numeric suffix when another file already claimed that name.
pub fn attach_data_file(path: &str) -> Result<Vec<(Option<String>, String)>> {
    with_connection(|conn| attach_data_file_of(conn, path))
}

pub fn attach_data_file_of(conn: &Connection, path: &str) -> Result<Vec<(Option<String>, String)>> {
    let expanded = expand_tilde(path);
    if is_excel_file(&expanded) {
        if !std::path::Path::new(&expanded).exists() {
            return Err(anyhow!(trf("error.file_not_found", &[&expanded])));
        }
        let stem = view_name_for(&expanded)?;
        let mut created = Vec::new();
        for (ix, sheet) in crate::excel::sheets(&expanded)?.iter().enumerate() {
            let base = if ix == 0 {
                stem.clone()
            } else {
                format!("{stem}_{sheet}")
            };
            let name = available_view_name_of(conn, &base);
            if crate::excel::attach_sheet(conn, &expanded, sheet, &name)? {
                created.push((Some(sheet.clone()), name));
            }
        }
        if created.is_empty() {
            return Err(anyhow!(trf("error.excel_empty", &[&expanded])));
        }
        return Ok(created);
    }
    let name = available_view_name_of(conn, &view_name_for(&expanded)?);
    attach_data_file_as_of(conn, &expanded, &name)?;
    Ok(vec![(None, name)])
}

/// Expose the file under an explicit view name, replacing a view of that name.
/// Used where the name is already known — re-attaching a registered file must
/// keep the name the sidebar shows for it.
pub fn attach_data_file_as(path: &str, view_name: &str) -> Result<()> {
    with_connection(|conn| attach_data_file_as_of(conn, path, view_name))
}

pub fn attach_data_file_as_of(conn: &Connection, path: &str, view_name: &str) -> Result<()> {
    crate::overview_cache::data_changed();
    let expanded = expand_tilde(path);
    let file = std::path::Path::new(&expanded);
    if !file.exists() {
        return Err(anyhow!(trf("error.file_not_found", &[&expanded])));
    }
    let reader = data_file_reader(&expanded)
        .ok_or_else(|| anyhow!(trf("error.unsupported_file_type", &[&expanded])))?;
    ensure_replaceable_of(conn, &expanded, view_name)?;
    let database = open_database_of(conn)?.0;
    let view = format!(
        "{}.main.{}",
        crate::sql::ident(&database),
        crate::sql::ident(view_name)
    );
    let source = crate::sql::literal(&expanded);
    conn.execute_batch(&format!(
        "CREATE OR REPLACE VIEW {view} AS SELECT * FROM {reader}({source});
         COMMENT ON VIEW {view} IS '{OWNED_COMMENT}';"
    ))?;
    Ok(())
}

/// Find an owned relation in the original database regardless of the active search path.
pub(crate) fn registered_relation(
    conn: &Connection,
    name: &str,
) -> Result<Option<(String, String)>> {
    Ok(conn.query_row(
        "SELECT kind, database_name FROM (
            SELECT 'VIEW' AS kind, database_name, schema_name, view_name AS name, comment FROM duckdb_views()
            UNION ALL
            SELECT 'TABLE', database_name, schema_name, table_name, comment FROM duckdb_tables()
        ) WHERE lower(name) = lower(?1) AND comment = ?2 AND schema_name = 'main'
          AND database_name = (SELECT database_name FROM duckdb_databases()
                               WHERE NOT internal ORDER BY database_oid LIMIT 1)",
        [name, OWNED_COMMENT],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?)
}

pub(crate) fn drop_registered_relation(conn: &Connection, name: &str) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    if let Some((kind, database)) = registered_relation(&tx, name)? {
        let quote = crate::sql::ident;
        tx.execute_batch(&format!(
            "DROP {kind} {}.main.{}",
            quote(&database),
            quote(name)
        ))?;
    }
    tx.commit()?;
    Ok(())
}

/// The catalog comment on every table and view DuckLocal creates from a file.
/// It is how a later re-attach tells its own relation, which it may replace,
/// from one the user made under the same name, which it must not.
pub(crate) const OWNED_COMMENT: &str = "ducklocal: attached file";

/// Refuse when `name` is taken in the primary catalog by a relation DuckLocal
/// did not create. Registered files are re-attached into whatever database is
/// open, and a `CREATE OR REPLACE` there would drop the user's own `orders`
/// table for a workbook's sheet — and in a file database, save that.
pub(crate) fn ensure_replaceable_of(conn: &Connection, path: &str, name: &str) -> Result<()> {
    let database = open_database_of(conn)?.0;
    let foreign: Option<String> = conn
        .query_row(
            "SELECT name FROM (
                 SELECT table_name AS name, comment FROM duckdb_tables()
                 WHERE database_name = ?3 AND schema_name = 'main'
                 UNION ALL
                 SELECT view_name, comment FROM duckdb_views()
                 WHERE database_name = ?3 AND schema_name = 'main'
                   AND NOT internal
             )
             WHERE lower(name) = lower(?1) AND coalesce(comment, '') != ?2
             LIMIT 1",
            [name, OWNED_COMMENT, &database],
            |row| row.get(0),
        )
        .optional()?;
    match foreign {
        Some(existing) => Err(anyhow!(trf("error.relation_taken", &[path, &existing]))),
        None => Ok(()),
    }
}

/// Re-import one sheet of a workbook under an explicit relation name; `sheet`
/// of `None` means the first sheet. Used where the name is already known —
/// re-attaching a registered file must keep the name the sidebar shows for it.
pub fn attach_excel_sheet_as(path: &str, sheet: Option<&str>, view_name: &str) -> Result<()> {
    with_connection(|conn| attach_excel_sheet_as_of(conn, path, sheet, view_name))
}

pub fn attach_excel_sheet_as_of(
    conn: &Connection,
    path: &str,
    sheet: Option<&str>,
    view_name: &str,
) -> Result<()> {
    let expanded = expand_tilde(path);
    if !std::path::Path::new(&expanded).exists() {
        return Err(anyhow!(trf("error.file_not_found", &[&expanded])));
    }
    let sheet = match sheet {
        Some(sheet) => sheet.to_string(),
        None => crate::excel::sheets(&expanded)?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!(trf("error.excel_empty", &[&expanded])))?,
    };
    crate::excel::attach_sheet(conn, &expanded, &sheet, view_name)?;
    Ok(())
}

/// The view name a file is known by: its stem.
pub fn view_name_for(path: &str) -> Result<String> {
    let expanded = expand_tilde(path);
    // `logs.json.gz` is a view called `logs`, as `logs.json` would be.
    let plain = match expanded.len().checked_sub(3) {
        Some(end)
            if expanded
                .get(end..)
                .is_some_and(|tail| tail.eq_ignore_ascii_case(".gz")) =>
        {
            &expanded[..end]
        }
        _ => expanded.as_str(),
    };
    std::path::Path::new(plain)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .filter(|stem| !stem.is_empty())
        .ok_or_else(|| anyhow!(trf("error.view_name_derivation", &[&expanded])))
}

/// `stem`, or `stem_2`, `stem_3`… when the connection already has a relation by
/// that name. Two directories can hold files with the same stem, and the second
/// one must not silently replace the first.
pub fn available_view_name_of(conn: &Connection, stem: &str) -> String {
    let taken = relation_names_of(conn).unwrap_or_default();
    if !taken.contains(&stem.to_lowercase()) {
        return stem.to_string();
    }
    (2..)
        .map(|n| format!("{stem}_{n}"))
        .find(|name| !taken.contains(&name.to_lowercase()))
        .unwrap_or_else(|| stem.to_string())
}

/// Lower-cased names of every table and view in the current database. DuckDB
/// resolves identifiers case-insensitively and keeps both in one namespace, so
/// a view cannot take a table's name either — and the views it reports as
/// `system` or under a catalog schema are not the user's to collide with.
fn relation_names_of(conn: &Connection) -> Result<HashSet<String>> {
    let mut names = HashSet::new();
    for (function, column) in [
        ("duckdb_tables()", "table_name"),
        ("duckdb_views()", "view_name"),
    ] {
        let mut stmt = conn.prepare(&format!(
            "SELECT {column} FROM {function}
             WHERE database_name != 'system'
               AND schema_name NOT IN ('information_schema', 'pg_catalog', 'system')"
        ))?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        for row in rows {
            names.insert(row?.to_lowercase());
        }
    }
    Ok(names)
}

/// A database attached beside the open one: its alias and how it was opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatabaseAttachment {
    pub path: String,
    pub alias: String,
    pub read_only: bool,
}

/// An alias for the database at `path`: its file stem as a plain identifier
/// (`2026-10 logs.duckdb` → `db_2026_10_logs`), with a numeric suffix when
/// the connection already has a database by that name, or `reserved` holds
/// it — the aliases registered for other files, which a file skipped at
/// launch (on a drive not mounted, say) still owns. Names compare without
/// case, as DuckDB's do.
pub fn database_alias_of(conn: &Connection, path: &str, reserved: &[String]) -> Result<String> {
    let stem = view_name_for(path)?;
    let mut alias: String = stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if !alias.starts_with(|c: char| c.is_ascii_alphabetic()) {
        alias = format!("db_{alias}");
    }
    let mut stmt = conn.prepare("SELECT lower(database_name) FROM duckdb_databases()")?;
    let mut taken: HashSet<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<_, _>>()?;
    taken.extend(reserved.iter().map(|alias| alias.to_lowercase()));
    // `main` is not a database but names the default schema; an alias by
    // that name would make `main.t` mean two things.
    let free =
        |name: &str| !taken.contains(&name.to_lowercase()) && !name.eq_ignore_ascii_case("main");
    if free(&alias) {
        return Ok(alias);
    }
    Ok((2..)
        .map(|n| format!("{alias}_{n}"))
        .find(|name| free(name))
        .expect("an unbounded range has a free name"))
}

/// `ATTACH` the database at `path` under `alias`. A SQLite file is attached
/// through the sqlite extension; anything else is taken for DuckDB, which
/// creates the file when it does not exist yet (and refuses to, read-only).
pub fn attach_database_of(conn: &Connection, attachment: &DatabaseAttachment) -> Result<()> {
    crate::overview_cache::data_changed();
    let expanded = expand_tilde(&attachment.path);
    let mut options = Vec::new();
    if crate::storage::file_kind(&expanded) == Some(crate::storage::FileKind::Sqlite) {
        options.push("TYPE sqlite");
    }
    if attachment.read_only {
        options.push("READ_ONLY");
    }
    let options = if options.is_empty() {
        String::new()
    } else {
        format!(" ({})", options.join(", "))
    };
    let sql = format!(
        "ATTACH {} AS {}{options}",
        crate::sql::literal(&expanded),
        crate::sql::ident(&attachment.alias),
    );
    conn.execute_batch(&sql).map_err(|e| {
        anyhow!(crate::storage::explain_error(
            &expanded,
            e,
            crate::i18n::current()
        ))
    })
}

/// `DETACH` a database. If it is where unqualified names resolve, the session
/// moves back to the open database first: DuckDB will not detach the
/// database in use.
pub fn detach_database_of(conn: &Connection, alias: &str) -> Result<()> {
    crate::overview_cache::data_changed();
    let (current, default): (String, Option<String>) = conn.query_row(
        "SELECT current_database(),
                (SELECT database_name FROM duckdb_databases()
                 WHERE NOT internal AND lower(database_name) != lower(?1)
                 ORDER BY database_oid LIMIT 1)",
        [alias],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if current.eq_ignore_ascii_case(alias) {
        let default = default.ok_or_else(|| anyhow!("No other database to switch to"))?;
        conn.execute_batch(&format!("USE {}", crate::sql::ident(&default)))?;
    }
    conn.execute_batch(&format!("DETACH {}", crate::sql::ident(alias)))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn removing_registered_view_preserves_same_name_in_active_catalog() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&format!("CREATE VIEW orders AS SELECT 1; COMMENT ON VIEW orders IS '{OWNED_COMMENT}'; ATTACH ':memory:' AS other; USE other; CREATE VIEW orders AS SELECT 2 AS n; COMMENT ON VIEW orders IS '{OWNED_COMMENT}';")).unwrap();
        drop_registered_relation(&conn, "orders").unwrap();
        drop_registered_relation(&conn, "orders").unwrap();
        assert_eq!(
            conn.query_row("FROM orders", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert_eq!(
            conn.query_row(
                "SELECT count(*) FROM duckdb_views() WHERE view_name='orders'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn databases_attach_under_a_free_alias_and_detach() {
        let conn = Connection::open_in_memory().unwrap();
        let dir = std::env::temp_dir().join("ducklocal_attach_databases");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("2026-10 logs.duckdb");
        let path = path.to_str().unwrap();

        assert_eq!(
            database_alias_of(&conn, "MAIN.duckdb", &[]).unwrap(),
            "MAIN_2"
        );
        let alias = database_alias_of(&conn, path, &[]).unwrap();
        assert_eq!(alias, "db_2026_10_logs");
        // Registered for another file, in any case: not free either.
        assert_eq!(
            database_alias_of(&conn, path, &["DB_2026_10_logs".to_string()]).unwrap(),
            "db_2026_10_logs_2"
        );
        let attachment = DatabaseAttachment {
            path: path.to_string(),
            alias: alias.clone(),
            read_only: false,
        };
        attach_database_of(&conn, &attachment).unwrap();
        conn.execute_batch(&format!("CREATE TABLE {alias}.events AS SELECT 1 AS id"))
            .unwrap();
        // Taken now: the next one gets a suffix.
        assert_eq!(
            database_alias_of(&conn, path, &[]).unwrap(),
            "db_2026_10_logs_2"
        );

        // Detaching the database in use moves the session off it first.
        conn.execute_batch(&format!("USE {alias}")).unwrap();
        detach_database_of(&conn, &alias.to_ascii_uppercase()).unwrap();
        let current: String = conn
            .query_row("SELECT current_database()", [], |r| r.get(0))
            .unwrap();
        assert_eq!(current, "memory");

        // Read-only, it reads and refuses writes.
        attach_database_of(
            &conn,
            &DatabaseAttachment {
                read_only: true,
                ..attachment
            },
        )
        .unwrap();
        let n: i64 = conn
            .query_row(&format!("SELECT count(*) FROM {alias}.events"), [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(n, 1);
        assert!(conn
            .execute_batch(&format!("INSERT INTO {alias}.events VALUES (2)"))
            .is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::*;

    #[test]
    fn reopening_primary_database_reuses_its_instance() {
        let _guard = connection_guard();
        let path = std::env::temp_dir().join(format!(
            "ducklocal_primary_reopen_{}.duckdb",
            std::process::id()
        ));
        let path = path.to_str().unwrap();
        open_file(path).unwrap();
        with_connection(|conn| {
            conn.execute_batch("CREATE OR REPLACE TABLE retained AS SELECT 42 AS answer")?;
            Ok(())
        })
        .unwrap();
        open_file(path).unwrap();
        let answer: i64 = with_connection(|conn| {
            Ok(conn.query_row("SELECT answer FROM retained", [], |row| row.get(0))?)
        })
        .unwrap();
        assert_eq!(answer, 42);
        close().unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn failed_attachment_switch_restores_the_old_workspace() {
        let _guard = connection_guard();
        let path = std::env::temp_dir().join(format!(
            "ducklocal_readonly_switch_{}.duckdb",
            std::process::id()
        ));
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("CREATE OR REPLACE TABLE retained AS SELECT 42 AS answer")
                .unwrap();
        }
        let original = std::fs::metadata(&path).unwrap().permissions();
        let mut permissions = original.clone();
        permissions.set_readonly(true);
        std::fs::set_permissions(&path, permissions).unwrap();
        open_memory().unwrap();
        with_connection(|conn| {
            attach_database_of(
                conn,
                &DatabaseAttachment {
                    path: path.to_string_lossy().into_owned(),
                    alias: "logs".into(),
                    read_only: true,
                },
            )?;
            conn.execute_batch("USE logs")?;
            Ok(())
        })
        .unwrap();
        // The Windows read-only attribute prevents opening this as writable
        // primary, while the original read-only attachment can be restored.
        assert!(open_file(path.to_str().unwrap()).is_err());
        let (current, answer): (String, i64) = with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT current_database(), answer FROM retained",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .unwrap();
        assert_eq!(current, "logs");
        assert_eq!(answer, 42);
        close().unwrap();
        // Restored, not set_readonly(false): that would leave the file
        // world-writable on Unix.
        std::fs::set_permissions(&path, original).unwrap();
        std::fs::remove_file(&path).unwrap();
    }

    /// The window's connection, in memory or on a file, never installs an
    /// extension behind a query's back.
    #[test]
    fn the_window_never_installs_extensions_on_its_own() {
        let _guard = connection_guard();
        let autoinstall = || -> String {
            with_connection(|conn| {
                Ok(conn.query_row(
                    "SELECT current_setting('autoinstall_known_extensions')::VARCHAR",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap()
        };
        open_memory().unwrap();
        assert_eq!(autoinstall(), "false");
        let path = std::env::temp_dir().join(format!(
            "ducklocal_no_autoinstall_{}.duckdb",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        open_file(path.to_str().unwrap()).unwrap();
        assert_eq!(autoinstall(), "false");
        close().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn opening_an_attached_file_as_primary_detaches_it_first() {
        let _guard = connection_guard();
        let path = std::env::temp_dir().join(format!(
            "ducklocal_attached_to_primary_{}.duckdb",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        open_memory().unwrap();
        with_connection(|conn| {
            attach_database_of(
                conn,
                &DatabaseAttachment {
                    path: path.to_string_lossy().into_owned(),
                    alias: "logs".into(),
                    read_only: false,
                },
            )?;
            conn.execute_batch("CREATE TABLE logs.events AS SELECT 7 AS id")?;
            Ok(())
        })
        .unwrap();

        open_file(path.to_str().unwrap()).unwrap();
        // The file is the primary now, written by the attachment before it
        // let go, and the only database: the attachment is not left behind.
        let (current, id, copies): (String, i64, i64) = with_connection(|conn| {
            Ok(conn.query_row(
                "SELECT current_database(), (SELECT id FROM events), \
                 (SELECT count(*) FROM duckdb_databases() WHERE NOT internal)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?)
        })
        .unwrap();
        assert_eq!(current, path.file_stem().unwrap().to_string_lossy());
        assert_eq!(id, 7);
        assert_eq!(copies, 1);
        close().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn interrupt_stops_a_running_query_without_its_lock() {
        let _guard = connection_guard();
        open_memory().unwrap();
        let running = std::thread::spawn(|| {
            // A cross join that would run for a very long time.
            crate::query::run("SELECT count(*) FROM range(1000000000) a, range(1000000000) b")
        });
        // The query holds the connection lock the whole time; interrupting
        // must not need it.
        let started = std::time::Instant::now();
        while !running.is_finished() && started.elapsed().as_secs() < 20 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            interrupt();
        }
        let outcome = running.join().unwrap();
        let error = outcome.expect_err("the query should have been interrupted");
        assert!(error.to_string().contains("nterrupt"), "{error}");
        close().unwrap();
    }

    #[test]
    fn memory_connection_roundtrip() {
        let _guard = connection_guard();
        open_memory().unwrap();
        assert!(is_connected());
        let version = with_connection(|conn| {
            conn.query_row("SELECT 1 + 1", [], |r| r.get::<_, i64>(0))
                .map_err(Into::into)
        })
        .unwrap();
        assert_eq!(version, 2);
        close().unwrap();
        assert!(!is_connected());
    }

    #[test]
    fn home_is_compacted_only_at_a_path_boundary() {
        assert_eq!(
            compact_home_under("/Users/al/x.csv", "/Users/al"),
            "~/x.csv"
        );
        assert_eq!(compact_home_under("/Users/al", "/Users/al"), "~");
        assert_eq!(
            compact_home_under("/Users/alice/x", "/Users/al"),
            "/Users/alice/x"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_home_is_compacted_at_a_backslash() {
        assert_eq!(
            compact_home_under(r"C:\Users\al\x.csv", r"C:\Users\al"),
            r"~\x.csv"
        );
        assert_eq!(
            compact_home_under(r"C:\Users\alice\x", r"C:\Users\al"),
            r"C:\Users\alice\x"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_tilde_expansion_takes_a_backslash() {
        let expanded = expand_tilde(r"~\data\x.duckdb");
        assert!(!expanded.starts_with('~'));
        assert!(expanded.ends_with(r"\data\x.duckdb"));
    }

    #[test]
    fn tilde_expansion() {
        let expanded = expand_tilde("~/data/x.duckdb");
        assert!(!expanded.starts_with("~"));
        assert!(expanded.ends_with("/data/x.duckdb"));
    }

    #[test]
    fn attach_csv_creates_queryable_view() {
        let conn = Connection::open_in_memory().unwrap();
        let csv = std::env::temp_dir().join("ducklocal_attach_test.csv");
        std::fs::write(&csv, "city,amount\n北京,10\n上海,20\n").unwrap();
        let view = &attach_data_file_of(&conn, csv.to_str().unwrap()).unwrap()[0].1;
        assert_eq!(view, "ducklocal_attach_test");
        let total: i64 = conn
            .query_row("SELECT sum(amount) FROM ducklocal_attach_test", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(total, 30);
        std::fs::remove_file(&csv).ok();
    }

    #[test]
    fn a_workbook_attaches_a_table_per_non_empty_sheet() {
        let conn = Connection::open_in_memory().unwrap();
        let path = std::env::temp_dir().join("ducklocal_attach_test.xlsx");
        std::fs::remove_file(&path).ok();
        let mut book = rust_xlsxwriter::Workbook::new();
        let orders = book.add_worksheet().set_name("Orders").unwrap();
        orders.write_string(0, 0, "n").unwrap();
        orders.write_number(1, 0, 7).unwrap();
        book.add_worksheet().set_name("Empty").unwrap();
        let extra = book.add_worksheet().set_name("Extra Sheet").unwrap();
        extra.write_string(0, 0, "s").unwrap();
        extra.write_string(1, 0, "x").unwrap();
        book.save(&path).unwrap();

        let created = attach_data_file_of(&conn, path.to_str().unwrap()).unwrap();

        assert_eq!(
            created,
            [
                (
                    Some("Orders".to_string()),
                    "ducklocal_attach_test".to_string()
                ),
                (
                    Some("Extra Sheet".to_string()),
                    "ducklocal_attach_test_Extra Sheet".to_string()
                ),
            ]
        );
        let n: i64 = conn
            .query_row("SELECT n FROM ducklocal_attach_test", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 7);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn data_file_detection() {
        assert!(is_data_file("/tmp/a.csv"));
        assert!(is_data_file("/tmp/a.PARQUET".to_lowercase().as_str()));
        assert!(is_data_file("/tmp/a.ndjson"));
        assert!(is_data_file("/tmp/a.xlsx"));
        assert!(is_data_file("/tmp/a.XLS".to_lowercase().as_str()));
        assert!(is_data_file("/tmp/a.xlsb"));
        assert!(is_data_file("/tmp/a.ods"));
        assert!(!is_data_file("/tmp/a.duckdb"));
        assert!(!is_data_file("/tmp/a"));
        assert_eq!(data_file_kind("/tmp/a.xlsx"), Some("excel"));
        assert_eq!(data_file_kind("/tmp/a.csv"), Some("csv"));
    }

    #[test]
    fn gzipped_text_is_read_as_what_it_holds() {
        assert_eq!(data_file_reader("/tmp/a.json.gz"), Some("read_json_auto"));
        assert_eq!(data_file_reader("/tmp/a.CSV.GZ"), Some("read_csv_auto"));
        assert_eq!(data_file_kind("/tmp/a.jsonl.gz"), Some("json"));
        assert_eq!(data_file_reader("/tmp/a.parquet.gz"), None);
        assert_eq!(data_file_reader("/tmp/a.gz"), None);
        assert_eq!(data_file_reader("/tmp/a.tar.gz"), None);
        assert_eq!(view_name_for("/tmp/logs.json.gz").unwrap(), "logs");
        assert_eq!(view_name_for("/tmp/logs.json").unwrap(), "logs");
    }

    #[test]
    fn same_stem_in_two_directories_gets_two_view_names() {
        let conn = Connection::open_in_memory().unwrap();
        let root = std::env::temp_dir().join("ducklocal_view_name_test");
        std::fs::remove_dir_all(&root).ok();
        let first = root.join("data/events.csv");
        let second = root.join("logs/events.csv");
        for path in [&first, &second] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "n\n1\n").unwrap();
        }

        let first_view = attach_data_file_of(&conn, first.to_str().unwrap()).unwrap()[0]
            .1
            .clone();
        let second_view = attach_data_file_of(&conn, second.to_str().unwrap()).unwrap()[0]
            .1
            .clone();

        assert_eq!(first_view, "events");
        assert_eq!(second_view, "events_2");
        assert_eq!(user_view_count(&conn), 2);

        // Re-attaching by its registered name replaces that view instead of
        // claiming a third name.
        attach_data_file_as_of(&conn, second.to_str().unwrap(), "events_2").unwrap();
        assert_eq!(user_view_count(&conn), 2);

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_table_keeps_its_name_from_an_attached_file() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE events(n INTEGER)")
            .unwrap();
        let root = std::env::temp_dir().join("ducklocal_view_name_table_test");
        std::fs::remove_dir_all(&root).ok();
        let csv = root.join("events.csv");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&csv, "n\n1\n").unwrap();

        let view = &attach_data_file_of(&conn, csv.to_str().unwrap()).unwrap()[0].1;

        assert_eq!(view, "events_2");
        assert_eq!(user_view_count(&conn), 1);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn re_attaching_never_replaces_a_relation_the_user_made() {
        let conn = Connection::open_in_memory().unwrap();
        let root = std::env::temp_dir().join("ducklocal_reattach_foreign_test");
        std::fs::remove_dir_all(&root).ok();
        std::fs::create_dir_all(&root).unwrap();
        let csv = root.join("orders.csv");
        std::fs::write(&csv, "n\n1\n").unwrap();
        let xlsx = root.join("orders.xlsx");
        let mut book = rust_xlsxwriter::Workbook::new();
        let sheet = book.add_worksheet().set_name("Sheet1").unwrap();
        sheet.write_string(0, 0, "n").unwrap();
        sheet.write_number(1, 0, 1).unwrap();
        book.save(&xlsx).unwrap();

        // Registered earlier as `orders`; now the open database has its own.
        conn.execute_batch("CREATE TABLE orders(id INTEGER); INSERT INTO orders VALUES (42);")
            .unwrap();
        let csv_error = attach_data_file_as_of(&conn, csv.to_str().unwrap(), "orders")
            .unwrap_err()
            .to_string();
        let sheet_error =
            attach_excel_sheet_as_of(&conn, xlsx.to_str().unwrap(), Some("Sheet1"), "Orders")
                .unwrap_err()
                .to_string();
        assert!(csv_error.contains("orders"), "{csv_error}");
        assert!(sheet_error.contains("\"orders\""), "{sheet_error}");
        let kept: i64 = conn
            .query_row("SELECT id FROM orders", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kept, 42);

        // Its own relations DuckLocal still replaces on every re-attach.
        attach_data_file_as_of(&conn, csv.to_str().unwrap(), "events").unwrap();
        attach_data_file_as_of(&conn, csv.to_str().unwrap(), "events").unwrap();
        attach_excel_sheet_as_of(&conn, xlsx.to_str().unwrap(), Some("Sheet1"), "sheet").unwrap();
        attach_excel_sheet_as_of(&conn, xlsx.to_str().unwrap(), Some("Sheet1"), "sheet").unwrap();

        std::fs::remove_dir_all(&root).ok();
    }

    /// Non-system views only: `duckdb_views()` also lists the catalog's own.
    fn user_view_count(conn: &Connection) -> i64 {
        conn.query_row(
            "SELECT count(*) FROM duckdb_views()
             WHERE database_name != 'system'
               AND schema_name NOT IN ('information_schema', 'pg_catalog', 'system')",
            [],
            |r| r.get(0),
        )
        .unwrap()
    }
}
