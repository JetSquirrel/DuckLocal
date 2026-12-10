//! Parsing SQL without running it: DuckDB's own parser, on a connection of
//! its own that never executes anything.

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
