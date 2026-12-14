//! A place other than the embedded DuckDB that runs a query: what an
//! [`crate::compute::engine::Engine`] holds when its target is not this
//! machine (`docs/adr/0001-separate-workspace-resources-from-execution-targets.md`,
//! phase B).
//!
//! A provider is sent SQL as written and returns Arrow. Its result is read
//! back through an in-memory DuckDB, so the rows a command prints and the
//! window shows are encoded by the code that encodes a local result
//! ([`crate::compute::query`]): there is no second encoder for a big integer
//! to become a float in.
//!
//! The one shipped provider is experimental and behind the `athena` feature
//! ([`crate::compute::athena`]). The one in `mock` answers from memory, so
//! the engine's side of this is tested without an account anywhere.

use std::sync::Arc;

use anyhow::Result;
use duckdb::arrow::datatypes::{Schema, SchemaRef};
use duckdb::arrow::record_batch::RecordBatch;
use duckdb::vtab::arrow::{ArrowBatchRegistration, ArrowVTab};
use duckdb::Connection;
use serde_json::Value;

use crate::compute::execution::Execution;
use crate::compute::query::{CliResult, QueryOutcome};

/// What a provider can do, asked before anything is sent to it: a query it
/// cannot run is refused here, never rewritten into one it can.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Capabilities {
    /// Whether one request may hold more than one statement.
    pub multiple_statements: bool,
    /// Whether a running statement can be stopped.
    pub cancellation: bool,
}

/// One statement's result, as the provider returned it.
#[derive(Debug)]
pub(crate) struct Ran {
    /// The result's columns; none when the statement returns no rows.
    pub schema: SchemaRef,
    pub batches: Vec<RecordBatch>,
    /// The provider's name for this run.
    pub execution_id: Option<String>,
    /// What the run used, in the provider's own figures, when it says.
    pub usage: Option<Value>,
}

pub(crate) trait ExecutionProvider: Send {
    /// How a query this provider runs is reported, before what one run adds
    /// ([`Ran::execution`]).
    fn execution(&self) -> Execution;

    fn capabilities(&self) -> Capabilities;

    /// Run `sql` to its end and return all of its result.
    fn run(&self, sql: &str) -> Result<Ran>;

    /// Stop what is running. Asked only of a provider whose
    /// [`Capabilities::cancellation`] says it can.
    fn cancel(&self) -> Result<()>;
}

impl Ran {
    /// How this run is reported: `execution`, the target's, with what the
    /// provider said of this run.
    pub(crate) fn execution(&self, execution: Execution) -> Execution {
        let mut provided = execution.provided.unwrap_or_default();
        provided.execution_id = self.execution_id.clone();
        provided.usage = self.usage.clone();
        Execution {
            provided: Some(provided),
            ..execution
        }
    }

    fn returns_rows(&self) -> bool {
        !self.schema.fields().is_empty()
    }

    /// The result as a table, `result`, of an in-memory DuckDB of its own.
    /// Its columns are `c0`, `c1`, …: a result may name two columns alike,
    /// which a table may not, so the readers below put the names back.
    ///
    /// The whole result is held twice while this runs, once as Arrow and
    /// once as the table.
    fn landed(&self) -> Result<Connection> {
        let fields: Vec<_> = self
            .schema
            .fields()
            .iter()
            .enumerate()
            .map(|(ix, field)| field.as_ref().clone().with_name(format!("c{ix}")))
            .collect();
        let schema = Arc::new(Schema::new(fields));
        let conn = Connection::open_in_memory_with_flags(crate::storage::duckdb_file::config()?)?;
        conn.register_table_function::<ArrowVTab>("arrow")?;
        // An empty batch first: a result with no rows still has its columns.
        let empty = ArrowBatchRegistration::new(RecordBatch::new_empty(schema.clone()));
        conn.execute("CREATE TABLE result AS SELECT * FROM arrow(?)", [&empty])?;
        for batch in &self.batches {
            let batch = RecordBatch::try_new(schema.clone(), batch.columns().to_vec())?;
            let batch = ArrowBatchRegistration::new(batch);
            conn.execute("INSERT INTO result SELECT * FROM arrow(?)", [&batch])?;
        }
        Ok(conn)
    }

    /// The result as the CLI prints it, its rows capped at `limit`.
    pub(crate) fn cli_result(&self, limit: usize, execution: Execution) -> Result<CliResult> {
        let execution = self.execution(execution);
        if !self.returns_rows() {
            return Ok(CliResult {
                columns: Vec::new(),
                rows: Vec::new(),
                row_count: 0,
                truncated: false,
                total_rows: 0,
                total_rows_exact: true,
                elapsed_ms: 0,
                execution,
            });
        }
        let mut result =
            crate::compute::query::run_cli_of(&self.landed()?, "SELECT * FROM result", limit)?;
        for (column, field) in result.columns.iter_mut().zip(self.schema.fields()) {
            column.name = field.name().clone();
        }
        result.execution = execution;
        Ok(result)
    }

    /// The result as the window's results show it.
    pub(crate) fn outcome(&self) -> Result<QueryOutcome> {
        if !self.returns_rows() {
            return Ok(QueryOutcome::Affected {
                count: 0,
                elapsed_ms: 0,
            });
        }
        let mut outcome = crate::compute::query::run_of(&self.landed()?, "SELECT * FROM result")?;
        if let QueryOutcome::Rows(result) = &mut outcome {
            for (column, field) in result.columns.iter_mut().zip(self.schema.fields()) {
                column.name = field.name().clone();
            }
        }
        Ok(outcome)
    }
}

/// A provider that answers from memory, for tests.
#[cfg(test)]
pub(crate) mod mock {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use duckdb::arrow::array::{ArrayRef, Int64Array, StringArray};
    use duckdb::arrow::datatypes::{DataType, Field, Schema};
    use duckdb::arrow::record_batch::RecordBatch;
    use serde_json::json;

    use super::{Capabilities, ExecutionProvider, Ran};

    /// Whatever it is sent, it returns two people, `(1, 'Ada')` and
    /// `(2, NULL)`, as `id BIGINT, name VARCHAR`, one batch each; except
    /// SQL that says `twins` (both columns named `id`), `nobody` (the
    /// columns, no rows), `CREATE` (no result) or `fail` (an error).
    #[derive(Clone)]
    pub(crate) struct Mock {
        pub capabilities: Capabilities,
        /// Every statement it was sent.
        pub sent: Arc<Mutex<Vec<String>>>,
        pub cancelled: Arc<AtomicBool>,
    }

    impl Default for Mock {
        fn default() -> Self {
            Self {
                capabilities: Capabilities {
                    multiple_statements: false,
                    cancellation: true,
                },
                sent: Arc::default(),
                cancelled: Arc::default(),
            }
        }
    }

    impl ExecutionProvider for Mock {
        fn execution(&self) -> crate::compute::execution::Execution {
            crate::compute::execution::Target::Mock.execution()
        }

        fn capabilities(&self) -> Capabilities {
            self.capabilities
        }

        fn run(&self, sql: &str) -> anyhow::Result<Ran> {
            self.sent.lock().unwrap().push(sql.to_string());
            if sql.contains("fail") {
                anyhow::bail!("the mock was asked to fail");
            }
            let second = if sql.contains("twins") { "id" } else { "name" };
            let schema = Arc::new(if sql.contains("CREATE") {
                Schema::empty()
            } else {
                Schema::new(vec![
                    Field::new("id", DataType::Int64, false),
                    Field::new(second, DataType::Utf8, true),
                ])
            });
            let person = |id: i64, name: Option<&str>| {
                RecordBatch::try_new(
                    schema.clone(),
                    vec![
                        Arc::new(Int64Array::from(vec![id])) as ArrayRef,
                        Arc::new(StringArray::from(vec![name])) as ArrayRef,
                    ],
                )
            };
            let batches = if sql.contains("CREATE") || sql.contains("nobody") {
                Vec::new()
            } else {
                vec![person(1, Some("Ada"))?, person(2, None)?]
            };
            let count = self.sent.lock().unwrap().len();
            Ok(Ran {
                schema,
                batches,
                execution_id: Some(format!("mock-{count}")),
                usage: Some(json!({"statements": count})),
            })
        }

        fn cancel(&self) -> anyhow::Result<()> {
            self.cancelled.store(true, Ordering::SeqCst);
            Ok(())
        }
    }
}
