//! A command's own engine: what `ducklocal query`, `schema`, `check` and
//! `notebook run` run on. Never the window's connection, and never handed
//! out: a command asks it for results, so where they are computed can
//! change without the command changing.

use std::path::PathBuf;
use std::time::Instant;

use anyhow::Result;
use duckdb::{AccessMode, Connection};
use serde_json::Value;

use crate::args::CliError;
use crate::compute::execution::{Execution, Place, Target};
use crate::compute::provider::ExecutionProvider;
use crate::compute::query::{CliResult, QueryOutcome};
use crate::compute::restricted::{Policy, Watch};

pub(crate) struct Engine {
    backend: Backend,
}

/// What runs an engine's queries. A command never sees which.
enum Backend {
    /// The embedded DuckDB, on a connection of the engine's own.
    Local(Connection),
    /// Somewhere else: the `athena` feature's target, or a test's.
    #[cfg_attr(not(any(test, feature = "athena")), allow(dead_code))]
    Provider(Box<dyn ExecutionProvider>),
}

impl Engine {
    /// [`Self::open_on`] the default target, the embedded DuckDB.
    pub(crate) fn open(database: Option<PathBuf>, read_write: bool) -> Result<Self, CliError> {
        Self::open_on(&Place::Local, database, read_write)
    }

    /// Open the engine a command runs on, at `place`. The one place a
    /// command's target is reached: a new [`Place`] says here how. A
    /// database file is the embedded DuckDB's to open, so `database` and
    /// `read_write` mean nothing anywhere else and are refused there.
    pub(crate) fn open_on(
        place: &Place,
        database: Option<PathBuf>,
        read_write: bool,
    ) -> Result<Self, CliError> {
        if !place.is_local() && (database.is_some() || read_write) {
            return Err(CliError::argument(
                "--database and --read-write open a file on this machine; they do not go with --target",
            ));
        }
        let backend = match place {
            Place::Local => Backend::Local(open_local(database, read_write)?),
            #[cfg(feature = "athena")]
            Place::Athena(workgroup) => Backend::Provider(Box::new(
                crate::compute::athena::Athena::open(workgroup.clone())
                    .map_err(|e| CliError::failure("target", e))?,
            )),
            #[cfg(test)]
            Place::Mock => {
                Backend::Provider(Box::<crate::compute::provider::mock::Mock>::default())
            }
        };
        Ok(Self { backend })
    }

    /// An engine on `provider`.
    #[cfg(test)]
    fn on(provider: impl ExecutionProvider + 'static) -> Self {
        Self {
            backend: Backend::Provider(Box::new(provider)),
        }
    }

    /// How a query run on this engine is reported.
    pub(crate) fn execution(&self) -> Execution {
        match &self.backend {
            Backend::Local(_) => Target::Local.execution(),
            Backend::Provider(provider) => provider.execution(),
        }
    }

    /// The embedded connection, for what only it can answer: `what` names
    /// the ask in the refusal a provider's engine gives instead.
    fn local(&self, what: &str) -> Result<&Connection> {
        match &self.backend {
            Backend::Local(conn) => Ok(conn),
            Backend::Provider(_) => Err(anyhow::anyhow!(
                "{what} needs the embedded DuckDB; this engine runs on {}",
                self.execution().engine
            )),
        }
    }

    /// A restricted run stays on this machine: the limits are the embedded
    /// DuckDB's to keep, and SQL sent to a provider has left them.
    fn stays_here(&self) -> CliError {
        CliError::failure(
            "policy_denied",
            format!(
                "--restricted runs on this machine only, not on {}",
                self.execution().engine
            ),
        )
        .with_hint(
            "Sending a query elsewhere needs the person's approval to run without --restricted",
        )
    }

    /// Hold the engine to `policy`'s limits.
    pub(crate) fn enforce(&self, policy: &Policy) -> Result<(), CliError> {
        match &self.backend {
            Backend::Local(conn) => policy.enforce(conn),
            Backend::Provider(_) => Err(self.stays_here()),
        }
    }

    /// Whether `policy` lets `sql` run.
    pub(crate) fn admit(&self, policy: &Policy, sql: &str) -> Result<(), CliError> {
        match &self.backend {
            Backend::Local(conn) => policy.admit(conn, sql),
            Backend::Provider(_) => Err(self.stays_here()),
        }
    }

    /// What `policy` needs to tell its own refusals from other errors.
    pub(crate) fn watch(&self, policy: &Policy) -> Watch {
        match &self.backend {
            Backend::Local(conn) => policy.watch(conn),
            // Nothing to stop: `enforce` and `admit` let nothing run here.
            Backend::Provider(_) => policy.watch_with(|| {}),
        }
    }

    /// Send `sql` to `provider`, unless it is more than the provider takes.
    fn send(
        &self,
        provider: &dyn ExecutionProvider,
        sql: &str,
    ) -> Result<crate::compute::provider::Ran> {
        let statements = crate::compute::script::split(sql).len();
        if statements > 1 && !provider.capabilities().multiple_statements {
            anyhow::bail!(
                "{} runs one statement at a time; this is {statements}",
                self.execution().engine
            );
        }
        provider.run(sql)
    }

    /// `sql`, its rows capped at `limit`, as the CLI prints them.
    pub(crate) fn run_cli(&self, sql: &str, limit: usize) -> Result<CliResult> {
        match &self.backend {
            Backend::Local(conn) => {
                let mut result = crate::compute::query::run_cli_of(conn, sql, limit)?;
                result.execution = self.execution();
                Ok(result)
            }
            Backend::Provider(provider) => {
                let started = Instant::now();
                let ran = self.send(provider.as_ref(), sql)?;
                let mut result = ran.cli_result(limit, self.execution())?;
                result.elapsed_ms = started.elapsed().as_millis();
                Ok(result)
            }
        }
    }

    /// `sql`, as the window's results show it.
    pub(crate) fn run(&self, sql: &str) -> Result<QueryOutcome> {
        match &self.backend {
            Backend::Local(conn) => crate::compute::query::run_of(conn, sql),
            Backend::Provider(provider) => {
                let started = Instant::now();
                let mut outcome = self.send(provider.as_ref(), sql)?.outcome()?;
                let elapsed = started.elapsed().as_millis();
                match &mut outcome {
                    QueryOutcome::Rows(result) => result.elapsed_ms = elapsed,
                    QueryOutcome::Affected { elapsed_ms, .. } => *elapsed_ms = elapsed,
                }
                Ok(outcome)
            }
        }
    }

    /// [`Self::run`], with how this run is reported: a provider's names its
    /// execution and what the run used, which the window shows beside the
    /// result.
    pub(crate) fn run_reported(&self, sql: &str) -> Result<(QueryOutcome, Execution)> {
        match &self.backend {
            Backend::Local(conn) => {
                Ok((crate::compute::query::run_of(conn, sql)?, self.execution()))
            }
            Backend::Provider(provider) => {
                let started = Instant::now();
                let ran = self.send(provider.as_ref(), sql)?;
                let mut outcome = ran.outcome()?;
                let elapsed = started.elapsed().as_millis();
                match &mut outcome {
                    QueryOutcome::Rows(result) => result.elapsed_ms = elapsed,
                    QueryOutcome::Affected { elapsed_ms, .. } => *elapsed_ms = elapsed,
                }
                Ok((outcome, ran.execution(self.execution())))
            }
        }
    }

    /// Run `sql`, which returns nothing.
    pub(crate) fn execute(&self, sql: &str) -> Result<()> {
        match &self.backend {
            Backend::Local(conn) => Ok(conn.execute_batch(sql)?),
            Backend::Provider(provider) => self.send(provider.as_ref(), sql).map(drop),
        }
    }

    /// Stop what the engine is running. No command asks yet: the window
    /// interrupts its own connection, and a restricted run's timer its own.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn cancel(&self) -> Result<()> {
        match &self.backend {
            Backend::Local(conn) => {
                conn.interrupt_handle().interrupt();
                Ok(())
            }
            Backend::Provider(provider) if provider.capabilities().cancellation => {
                provider.cancel()
            }
            Backend::Provider(_) => Err(anyhow::anyhow!(
                "{} cannot stop a running statement",
                self.execution().engine
            )),
        }
    }

    /// The columns a query returns, per DuckDB's own description of it.
    pub(crate) fn describe(&self, sql: &str) -> Result<Vec<(String, String)>, String> {
        let conn = self
            .local("Describing a query")
            .map_err(|e| e.to_string())?;
        let mut statement = conn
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
        self.local("Reading Parquet footers")
            .ok()?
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
        Ok(self.local("The current database")?.query_row(
            "SELECT current_database()",
            [],
            |row| row.get(0),
        )?)
    }

    /// Every database, table, view and column the connection holds.
    pub(crate) fn catalog(&self) -> Result<Vec<crate::compute::catalog::DatabaseInfo>> {
        crate::compute::catalog::load_catalog_of(self.local("The catalog")?)
    }

    /// [`crate::compute::profile::relation_of`] on this connection.
    pub(crate) fn relation_of(&self, target: &str) -> Result<String> {
        crate::compute::profile::relation_of(self.local("A profile")?, target)
    }

    /// [`crate::compute::profile::describe`] on this connection.
    pub(crate) fn describe_relation(&self, relation: &str) -> Result<Vec<(String, String)>> {
        crate::compute::profile::describe(self.local("A profile")?, relation)
    }

    /// [`crate::compute::profile::run`] on this connection.
    pub(crate) fn profile(
        &self,
        target: &str,
        relation: &str,
        columns: &[(String, String)],
        of: Option<usize>,
    ) -> Result<Value> {
        crate::compute::profile::run(self.local("A profile")?, target, relation, columns, of)
    }

    /// [`crate::compute::profile::correlations`] on this connection.
    pub(crate) fn correlations(&self, relation: &str, names: &[&str]) -> Result<Value> {
        crate::compute::profile::correlations(self.local("A profile")?, relation, names)
    }

    /// How many files `pattern` matches, as DuckDB's readers expand it.
    pub(crate) fn glob_count(&self, pattern: &str) -> Result<i64> {
        Ok(self.local("Matching files")?.query_row(
            "SELECT count(*) FROM glob(?)",
            [pattern],
            |row| row.get(0),
        )?)
    }

    /// DuckDB's version, and each extension's name, whether it is installed
    /// and whether it is loaded. Nothing of either on a provider's engine.
    pub(crate) fn engine_report(&self) -> (Option<String>, Vec<(String, bool, bool)>) {
        let Ok(conn) = self.local("The engine report") else {
            return (None, Vec::new());
        };
        let version = conn
            .query_row("SELECT library_version FROM pragma_version()", [], |row| {
                row.get(0)
            })
            .ok();
        let extensions = conn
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::compute::provider::mock::Mock;

    fn mock() -> Engine {
        Engine::open_on(&Place::Mock, None, false).unwrap()
    }

    #[test]
    fn a_provider_result_reads_as_the_local_one_does() {
        let local = Engine::open(None, false).unwrap();
        let here = local
            .run_cli(
                "SELECT * FROM (VALUES (1::BIGINT, 'Ada'), (2, NULL)) t(id, name)",
                100,
            )
            .unwrap();
        let there = mock().run_cli("SELECT * FROM people", 100).unwrap();
        assert_eq!(
            serde_json::to_value(&there.columns).unwrap(),
            serde_json::to_value(&here.columns).unwrap()
        );
        assert_eq!(there.rows, here.rows);
        assert_eq!(there.row_count, 2);
        assert!(!there.truncated);
    }

    #[test]
    fn a_provider_run_says_where_it_ran_and_what_the_provider_said() {
        let result = mock().run_cli("SELECT * FROM people", 100).unwrap();
        let described = result.execution.describe();
        assert_eq!(described["target"], "mock");
        assert_eq!(described["engine"], "mock");
        assert_eq!(described["execution_id"], "mock-1");
        assert_eq!(described["usage"]["statements"], 1);
    }

    #[test]
    fn a_provider_result_keeps_the_row_limit() {
        let result = mock().run_cli("SELECT * FROM people", 1).unwrap();
        assert_eq!(result.row_count, 1);
        assert!(result.truncated);
        assert_eq!(result.total_rows, 2);
        assert!(result.total_rows_exact);
    }

    #[test]
    fn a_provider_result_keeps_two_columns_named_alike() {
        let result = mock().run_cli("SELECT twins", 100).unwrap();
        let names: Vec<&str> = result.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["id", "id"]);
        assert_eq!(result.row_count, 2);
    }

    #[test]
    fn a_provider_result_with_no_rows_keeps_its_columns() {
        let result = mock().run_cli("SELECT nobody", 100).unwrap();
        assert_eq!(result.columns.len(), 2);
        assert_eq!(result.row_count, 0);
        assert_eq!(result.total_rows, 0);
    }

    #[test]
    fn a_provider_shows_the_window_rows_and_statements_without_any() {
        let engine = mock();
        match engine.run("SELECT * FROM people").unwrap() {
            QueryOutcome::Rows(result) => {
                assert_eq!(result.columns[1].name, "name");
                assert_eq!(result.rows, [["1", "Ada"], ["2", "NULL"]]);
                assert!(result.is_sql_null(1, 1));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            engine.run("CREATE TABLE t (a INT)").unwrap(),
            QueryOutcome::Affected { count: 0, .. }
        ));
        engine.execute("CREATE TABLE u (a INT)").unwrap();
    }

    #[test]
    fn a_provider_is_sent_no_more_statements_than_it_takes() {
        let provider = Mock::default();
        let engine = Engine::on(provider.clone());
        let error = engine.run_cli("SELECT 1; SELECT 2", 100).unwrap_err();
        assert_eq!(
            error.to_string(),
            "mock runs one statement at a time; this is 2"
        );
        assert!(provider.sent.lock().unwrap().is_empty());

        let mut provider = Mock::default();
        provider.capabilities.multiple_statements = true;
        let engine = Engine::on(provider.clone());
        engine.run_cli("SELECT 1; SELECT 2", 100).unwrap();
        assert_eq!(*provider.sent.lock().unwrap(), ["SELECT 1; SELECT 2"]);
    }

    #[test]
    fn a_provider_error_is_the_runs_error() {
        let error = mock().run_cli("SELECT fail", 100).unwrap_err();
        assert_eq!(error.to_string(), "the mock was asked to fail");
    }

    #[test]
    fn a_restricted_run_is_not_sent_to_a_provider() {
        let provider = Mock::default();
        let engine = Engine::on(provider.clone());
        let policy = Policy::new(&[], None, None).unwrap();
        let error = engine.enforce(&policy).unwrap_err();
        assert_eq!(error.kind, "policy_denied");
        assert_eq!(
            error.message(),
            "--restricted runs on this machine only, not on mock"
        );
        assert_eq!(
            engine.admit(&policy, "SELECT 1").unwrap_err().kind,
            "policy_denied"
        );
        assert!(provider.sent.lock().unwrap().is_empty());
    }

    #[test]
    fn what_only_the_embedded_duckdb_answers_is_refused_by_name() {
        let engine = mock();
        assert_eq!(
            engine.catalog().unwrap_err().to_string(),
            "The catalog needs the embedded DuckDB; this engine runs on mock"
        );
        assert!(engine.describe("SELECT 1").is_err());
        assert!(engine.glob_count("*.csv").is_err());
        assert_eq!(engine.parquet_rows("'x.parquet'"), None);
        assert_eq!(engine.engine_report(), (None, Vec::new()));
    }

    #[test]
    fn a_database_file_does_not_go_with_another_target() {
        let error = Engine::open_on(&Place::Mock, Some("x.duckdb".into()), false)
            .err()
            .unwrap();
        assert_eq!(error.kind, "argument");
        assert!(Engine::open_on(&Place::Mock, None, true).is_err());
    }

    #[test]
    fn cancel_reaches_a_provider_that_can_stop() {
        let provider = Mock::default();
        Engine::on(provider.clone()).cancel().unwrap();
        assert!(provider.cancelled.load(Ordering::SeqCst));

        let mut provider = Mock::default();
        provider.capabilities.cancellation = false;
        let error = Engine::on(provider.clone()).cancel().unwrap_err();
        assert_eq!(error.to_string(), "mock cannot stop a running statement");
        assert!(!provider.cancelled.load(Ordering::SeqCst));

        Engine::open(None, false).unwrap().cancel().unwrap();
    }
}
