//! A command's own engine: what `ducklocal query`, `schema`, `check` and
//! `notebook run` run on. Never the window's connection, and never handed
//! out: a command asks it for results, so where they are computed can
//! change without the command changing.

use std::path::PathBuf;

use anyhow::Result;
use duckdb::{AccessMode, Connection};
use serde_json::Value;

use crate::args::CliError;
use crate::compute::execution::{Execution, Target};
use crate::compute::query::{CliResult, QueryOutcome};
use crate::compute::restricted::{Policy, Watch};

pub(crate) struct Engine {
    conn: Connection,
    target: Target,
}

impl Engine {
    /// [`Self::open_on`] the default target, the embedded DuckDB.
    pub(crate) fn open(database: Option<PathBuf>, read_write: bool) -> Result<Self, CliError> {
        Self::open_on(Target::default(), database, read_write)
    }

    /// Open the engine a command runs on, on `target`. The one place a
    /// command's target is reached: a new [`Target`] says here how.
    pub(crate) fn open_on(
        target: Target,
        database: Option<PathBuf>,
        read_write: bool,
    ) -> Result<Self, CliError> {
        let conn = match target {
            Target::Local => open_local(database, read_write)?,
        };
        Ok(Self { conn, target })
    }

    /// How a query run on this engine is reported.
    pub(crate) fn execution(&self) -> Execution {
        self.target.execution()
    }

    /// Hold the connection to `policy`'s limits.
    pub(crate) fn enforce(&self, policy: &Policy) -> Result<(), CliError> {
        policy.enforce(&self.conn)
    }

    /// Whether `policy` lets `sql` run.
    pub(crate) fn admit(&self, policy: &Policy, sql: &str) -> Result<(), CliError> {
        policy.admit(&self.conn, sql)
    }

    /// What `policy` needs to tell its own refusals from other errors.
    pub(crate) fn watch(&self, policy: &Policy) -> Watch {
        policy.watch(&self.conn)
    }

    /// `sql`, its rows capped at `limit`, as the CLI prints them.
    pub(crate) fn run_cli(&self, sql: &str, limit: usize) -> Result<CliResult> {
        let mut result = crate::compute::query::run_cli_of(&self.conn, sql, limit)?;
        result.execution = self.execution();
        Ok(result)
    }

    /// `sql`, as the window's results show it.
    pub(crate) fn run(&self, sql: &str) -> Result<QueryOutcome> {
        crate::compute::query::run_of(&self.conn, sql)
    }

    /// Run `sql`, which returns nothing.
    pub(crate) fn execute(&self, sql: &str) -> Result<()> {
        Ok(self.conn.execute_batch(sql)?)
    }

    /// The columns a query returns, per DuckDB's own description of it.
    pub(crate) fn describe(&self, sql: &str) -> Result<Vec<(String, String)>, String> {
        let mut statement = self
            .conn
            .prepare(&format!("DESCRIBE {sql}"))
            .map_err(|e| e.to_string())?;
        let mut rows = statement.query([]).map_err(|e| e.to_string())?;
        let mut columns = Vec::new();
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            columns.push((
                row.get::<_, String>(0).map_err(|e| e.to_string())?,
                row.get::<_, String>(1).map_err(|e| e.to_string())?,
            ));
        }
        Ok(columns)
    }

    /// The rows the Parquet files `read` (a SQL literal: a path or a glob)
    /// say they hold, from their footers; `None` when they cannot say.
    pub(crate) fn parquet_rows(&self, read: &str) -> Option<i64> {
        self.conn
            .query_row(
                &format!("SELECT sum(num_rows)::BIGINT FROM parquet_file_metadata({read})"),
                [],
                |row| row.get::<_, Option<i64>>(0),
            )
            .ok()
            .flatten()
    }

    /// The database unqualified names resolve in.
    pub(crate) fn current_database(&self) -> Result<String> {
        Ok(self
            .conn
            .query_row("SELECT current_database()", [], |row| row.get(0))?)
    }

    /// Every database, table, view and column the connection holds.
    pub(crate) fn catalog(&self) -> Result<Vec<crate::compute::catalog::DatabaseInfo>> {
        crate::compute::catalog::load_catalog_of(&self.conn)
    }

    /// [`crate::compute::profile::relation_of`] on this connection.
    pub(crate) fn relation_of(&self, target: &str) -> Result<String> {
        crate::compute::profile::relation_of(&self.conn, target)
    }

    /// [`crate::compute::profile::describe`] on this connection.
    pub(crate) fn describe_relation(&self, relation: &str) -> Result<Vec<(String, String)>> {
        crate::compute::profile::describe(&self.conn, relation)
    }

    /// [`crate::compute::profile::run`] on this connection.
    pub(crate) fn profile(
        &self,
        target: &str,
        relation: &str,
        columns: &[(String, String)],
        of: Option<usize>,
    ) -> Result<Value> {
        crate::compute::profile::run(&self.conn, target, relation, columns, of)
    }

    /// How many files `pattern` matches, as DuckDB's readers expand it.
    pub(crate) fn glob_count(&self, pattern: &str) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT count(*) FROM glob(?)", [pattern], |row| row.get(0))?)
    }

    /// DuckDB's version, and each extension's name, whether it is installed
    /// and whether it is loaded.
    pub(crate) fn engine_report(&self) -> (Option<String>, Vec<(String, bool, bool)>) {
        let version = self
            .conn
            .query_row("SELECT library_version FROM pragma_version()", [], |row| {
                row.get(0)
            })
            .ok();
        let extensions = self
            .conn
            .prepare("SELECT extension_name, installed, loaded FROM duckdb_extensions()")
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect()
            })
            .unwrap_or_default();
        (version, extensions)
    }
}

/// The embedded DuckDB's connection for a command: its own, never the GUI's, from
/// the shared [`crate::storage::duckdb_file::config`] (no extension auto-installation), with a
/// file database read-only unless the caller asked for writes.
#[hotpath::measure]
fn open_local(database: Option<PathBuf>, read_write: bool) -> Result<Connection, CliError> {
    let config =
        crate::storage::duckdb_file::config().map_err(|e| CliError::failure("database", e))?;
    if let Some(path) = database {
        if !read_write {
            let metadata = std::fs::metadata(&path).map_err(|e| {
                // The OS's own wording names neither the file nor the way
                // out, and on Windows it is in the system's language.
                if e.kind() == std::io::ErrorKind::NotFound {
                    CliError::failure(
                        "database",
                        format!("No database file at {}", path.display()),
                    )
                    .with_hint("--database opens an existing file; add --read-write to create it")
                } else {
                    CliError::failure("database", format!("{}: {e}", path.display()))
                }
            })?;
            if !metadata.is_file() {
                return Err(CliError::failure(
                    "database",
                    "--database must name an existing file",
                ));
            }
        }
        let mode = if read_write {
            AccessMode::ReadWrite
        } else {
            AccessMode::ReadOnly
        };
        let config = config
            .access_mode(mode)
            .map_err(|e| CliError::failure("database", e))?;
        let conn = Connection::open_with_flags(&path, config).map_err(|e| {
            CliError::failure(
                "database",
                crate::storage::duckdb_file::explain_error(
                    &path.to_string_lossy(),
                    e,
                    crate::i18n::Language::En,
                ),
            )
        })?;
        crate::compute::db::preload_extensions(&conn);
        return Ok(conn);
    }
    let conn = Connection::open_in_memory_with_flags(config)
        .map_err(|e| CliError::failure("database", e))?;
    crate::compute::db::preload_extensions(&conn);
    Ok(conn)
}
