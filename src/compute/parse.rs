//! Parsing SQL without running it: DuckDB's own parser, on a connection of
//! its own that never executes anything. And expanding a glob as DuckDB's
//! readers do, which reads no data either.

use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::{LazyLock, Mutex};

use duckdb::ffi;

/// Why SQL did not parse as one statement.
#[derive(Debug)]
pub(crate) enum ParseError {
    /// The SQL itself is not what was asked for: more than one statement,
    /// or a NUL byte.
    Argument(String),
    /// The parser refused it, or could not start: `kind` is `sql` or
    /// `database`.
    Failure { kind: &'static str, message: String },
}

impl ParseError {
    fn failure(kind: &'static str, message: impl std::fmt::Display) -> Self {
        Self::Failure {
            kind,
            message: message.to_string(),
        }
    }
}

/// One raw DuckDB pointer per guard: the moment a pointer exists it has an
/// owner, so no early return — present or future — can leak it. Wrapped
/// immediately after the call that produces the pointer, whether or not the
/// call succeeded, because a failed `duckdb_open`/`duckdb_connect` may still
/// leave something to destroy behind. Locals drop in reverse declaration
/// order, which is the required destroy order.
struct ParserConfig(ffi::duckdb_config);

impl Drop for ParserConfig {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_null() {
                ffi::duckdb_destroy_config(&mut self.0);
            }
        }
    }
}

/// Persistent single-threaded, parse-only in-memory DuckDB session.
/// Never executes user SQL — only feeds `duckdb_extract_statements`.
struct ParserSession {
    // Field order matters: `conn` drops before `_db`.
    conn: ParserConnection,
    _db: ParserDatabase,
}

// SAFETY: Access is serialized through `SQL_PARSER`'s `Mutex`; DuckDB
// connections are safe to use across threads under mutual exclusion.
unsafe impl Send for ParserSession {}

impl ParserSession {
    fn open() -> Result<Self, &'static str> {
        unsafe {
            let mut raw_cfg = ptr::null_mut();
            let cfg_ok = ffi::duckdb_create_config(&mut raw_cfg);
            let cfg = ParserConfig(raw_cfg);
            if cfg_ok == ffi::DuckDBSuccess && !cfg.0.is_null() {
                let _ = ffi::duckdb_set_config(cfg.0, c"threads".as_ptr(), c"1".as_ptr());
            }
            let mut raw_db = ptr::null_mut();
            let opened = if !cfg.0.is_null() {
                ffi::duckdb_open_ext(ptr::null(), &mut raw_db, cfg.0, ptr::null_mut())
            } else {
                ffi::duckdb_open(ptr::null(), &mut raw_db)
            };
            let db = ParserDatabase(raw_db);
            if opened != ffi::DuckDBSuccess {
                return Err("Cannot initialize SQL parser");
            }
            let mut raw_conn = ptr::null_mut();
            let connected = ffi::duckdb_connect(db.0, &mut raw_conn);
            let conn = ParserConnection(raw_conn);
            if connected != ffi::DuckDBSuccess {
                return Err("Cannot initialize SQL parser");
            }
            Ok(Self { conn, _db: db })
        }
    }
}

static SQL_PARSER: LazyLock<Mutex<Result<ParserSession, &'static str>>> =
    LazyLock::new(|| Mutex::new(ParserSession::open()));

struct ParserDatabase(ffi::duckdb_database);

impl Drop for ParserDatabase {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_null() {
                ffi::duckdb_close(&mut self.0);
            }
        }
    }
}

struct ParserConnection(ffi::duckdb_connection);

impl Drop for ParserConnection {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_null() {
                ffi::duckdb_disconnect(&mut self.0);
            }
        }
    }
}

struct ExtractedStatements(ffi::duckdb_extracted_statements);

impl Drop for ExtractedStatements {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_null() {
                ffi::duckdb_destroy_extracted(&mut self.0);
            }
        }
    }
}

/// Parse-only validation: this must never execute SQL. The real DuckDB parser
/// runs on a dedicated in-memory connection, so a multi-statement script
/// (say `COPY ... TO ...; SELECT 2`) is rejected before anything has a chance
/// to run it.
pub(crate) fn one_statement(sql: &str) -> Result<(), ParseError> {
    let sql = CString::new(sql)
        .map_err(|_| ParseError::Argument("SQL must not contain NUL bytes".into()))?;
    let guard = SQL_PARSER.lock().unwrap_or_else(|e| e.into_inner());
    let session = match guard.as_ref() {
        Ok(session) => session,
        Err(message) => return Err(ParseError::failure("database", *message)),
    };
    unsafe {
        let mut raw = ptr::null_mut();
        let count = ffi::duckdb_extract_statements(session.conn.0, sql.as_ptr(), &mut raw);
        let extracted = ExtractedStatements(raw);
        if extracted.0.is_null() {
            return Err(ParseError::failure("sql", "Cannot parse the SQL"));
        }
        let error = ffi::duckdb_extract_statements_error(extracted.0);
        if !error.is_null() && !CStr::from_ptr(error).to_bytes().is_empty() {
            return Err(ParseError::failure(
                "sql",
                CStr::from_ptr(error).to_string_lossy(),
            ));
        }
        if count != 1 {
            return Err(ParseError::Argument(format!(
                "Expected exactly one SQL statement; found {count}"
            )));
        }
    }
    Ok(())
}

/// DuckDB's parser and SQL writer as JSON trees (`json_serialize_sql`,
/// `json_deserialize_sql`), on an in-memory connection of its own that holds
/// no data and can reach no file, URL or extension: the semantic compiler's.
pub(crate) struct Trees {
    conn: duckdb::Connection,
}

impl Trees {
    pub(crate) fn open() -> Result<Self, String> {
        let config = crate::storage::duckdb_file::config().map_err(|e| e.to_string())?;
        let conn =
            duckdb::Connection::open_in_memory_with_flags(config).map_err(|e| e.to_string())?;
        // The same functions the query will run with: ICU's time zone-aware
        // functions are loaded on every connection DuckLocal opens.
        crate::compute::db::preload_extensions(&conn);
        conn.execute_batch(
            "SET enable_external_access = false;
             SET autoload_known_extensions = false;
             SET lock_configuration = true;",
        )
        .map_err(|e| e.to_string())?;
        Ok(Self { conn })
    }

    /// Lower-case names of every aggregate function DuckDB has loaded.
    pub(crate) fn aggregates(&self) -> Result<std::collections::HashSet<String>, String> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT DISTINCT lower(function_name) FROM duckdb_functions() \
                 WHERE function_type = 'aggregate'",
            )
            .map_err(|e| e.to_string())?;
        let names = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        names.collect::<Result<_, _>>().map_err(|e| e.to_string())
    }

    /// `sql`'s parse tree, as the JSON text DuckDB writes it.
    pub(crate) fn serialize(&self, sql: &str) -> Result<String, String> {
        self.conn
            .query_row("SELECT json_serialize_sql(?::VARCHAR)", [sql], |row| {
                row.get(0)
            })
            .map_err(|e| e.to_string())
    }

    /// The SQL DuckDB writes for the parse tree `tree` (JSON text).
    pub(crate) fn deserialize(&self, tree: &str) -> Result<String, String> {
        self.conn
            .query_row("SELECT json_deserialize_sql(?::JSON)", [tree], |row| {
                row.get(0)
            })
            .map_err(|e| e.to_string())
    }

    /// DuckDB's version.
    pub(crate) fn version(&self) -> String {
        self.conn
            .query_row("SELECT version()", [], |row| row.get(0))
            .unwrap_or_default()
    }
}

/// Persistent single-threaded in-memory DuckDB connection for metadata,
/// `json_serialize_sql`, and `glob` lookups — avoids spawning a fresh DuckDB
/// instance and thread pool on every call.
static UTILITY_CONN: LazyLock<Mutex<Result<duckdb::Connection, String>>> = LazyLock::new(|| {
    // Do NOT pass `storage_compatibility_version` here: DuckDB's
    // `json_serialize_sql` uses the connection's serialization version, and
    // `tree_of` callers (`context::catalog::lineage`) read the current format.
    let conn = duckdb::Config::default()
        .with("autoinstall_known_extensions", "false")
        .and_then(|c| c.with("threads", "1"))
        .and_then(duckdb::Connection::open_in_memory_with_flags)
        .map_err(|e| e.to_string());
    Mutex::new(conn)
});

fn with_utility_conn<T>(
    f: impl FnOnce(&duckdb::Connection) -> Result<T, String>,
) -> Result<T, String> {
    let guard = UTILITY_CONN.lock().unwrap_or_else(|e| e.into_inner());
    let conn = guard.as_ref().map_err(Clone::clone)?;
    f(conn)
}

/// `sql`'s parse tree as the JSON text DuckDB writes it, on a bare in-memory
/// connection; it errors only when no connection opens. A statement DuckDB
/// will not serialize comes back as a tree whose `error` is true.
pub(crate) fn tree_of(sql: &str) -> Result<String, String> {
    with_utility_conn(|conn| {
        conn.query_row("SELECT json_serialize_sql(?::VARCHAR)", [sql], |row| {
            row.get(0)
        })
        .map_err(|e| e.to_string())
    })
}

/// The files `pattern` matches as DuckDB's readers would expand it, the
/// first `limit` by name; none when it cannot be read.
pub(crate) fn glob(pattern: &str, limit: usize) -> Vec<String> {
    with_utility_conn(|conn| {
        let mut statement = conn
            .prepare("SELECT file FROM glob(?) ORDER BY file LIMIT ?")
            .map_err(|e| e.to_string())?;
        let rows = statement
            .query_map(duckdb::params![pattern, limit as i64], |row| row.get(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<String>, _>>()
            .map_err(|e| e.to_string())?;
        Ok(rows)
    })
    .unwrap_or_default()
}

/// Every keyword DuckDB knows, by name, with its category (`reserved`,
/// `unreserved`, ...); none when they cannot be read.
pub(crate) fn keywords() -> std::collections::HashMap<String, String> {
    with_utility_conn(|conn| {
        let mut map = std::collections::HashMap::new();
        let mut stmt = conn
            .prepare("SELECT keyword_name, keyword_category FROM duckdb_keywords()")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| e.to_string())?;
        for (name, category) in rows.flatten() {
            map.insert(name, category);
        }
        Ok(map)
    })
    .unwrap_or_default()
}

/// Whether DuckDB's parser serializes `sql`: only a read-only statement
/// (SELECT, WITH, FROM, VALUES, SHOW, DESCRIBE, SUMMARIZE, a PIVOT that names
/// its values) does. It is parsed, never run.
pub(crate) fn serializes(sql: &str) -> Result<bool, String> {
    with_utility_conn(|conn| {
        let refused: bool = conn
            .query_row(
                "SELECT coalesce(json_serialize_sql(?1::VARCHAR)::JSON->>'error' = 'true', true)",
                [sql],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        Ok(!refused)
    })
}
