//! Query execution and result serialization.
//!
//! Blocking functions; call via `smol::unblock` from UI code.

mod explain;
mod export;
mod format;
mod parquet_cache;
mod wkt;

use std::ops::Range;
use std::time::Instant;

use anyhow::Result;
use duckdb::arrow::datatypes::DataType;
use duckdb::types::ValueRef;
use duckdb::Connection;

#[cfg(test)]
pub use explain::profile_of;
pub use explain::{explain, format_seconds, profile, Explained, PlanNode, QueryProfile};
pub use export::{export, ExportFormat};
pub use format::{format_markdown, plain_text, value_ref_to_string, value_to_string};
pub(crate) use format::{is_numeric_arrow, markdown_cell};
pub(crate) use parquet_cache::{load_text_parquet, save_text_parquet};

/// Stop materializing rows after this many; the UI shows a truncation notice.
pub const MAX_ROWS: usize = 100_000;

/// ...and after this many cells, whichever limit binds first.
///
/// A row cap alone does not bound the work: `PIVOT` over a high-cardinality
/// column returns a column per distinct value, so a result can be hundreds of
/// columns wide. At 100k rows that is tens of millions of cells to format,
/// hold, and hand to the table on its first frame — enough to look like a
/// hang. Budgeting cells keeps wide results as responsive as tall ones.
pub const MAX_CELLS: usize = 2_000_000;

/// Field visibility is crate-wide because the structured encoding below is
/// what any second reader of a result must reuse: a second encoder is how a
/// big integer quietly becomes a float.
#[derive(serde::Serialize, Clone, Debug)]
pub struct CliColumn {
    pub name: String,
    #[serde(rename = "type")]
    pub arrow_type: String,
}

/// How many rows past the returned ones a truncated CLI result goes on
/// counting, unread, before it stops and reports the total as a lower bound.
/// Enough to answer "how many?" for most results without a second query,
/// small enough that a billion-row scan still stops in moments.
pub const COUNT_AHEAD: usize = 100_000;

#[derive(serde::Serialize, Clone, Debug)]
pub struct CliResult {
    pub columns: Vec<CliColumn>,
    pub rows: Vec<Vec<serde_json::Value>>,
    pub row_count: usize,
    pub truncated: bool,
    /// Every row the statement produced, returned or not — or, when
    /// `total_rows_exact` is false, as many as were counted before giving up.
    pub total_rows: usize,
    pub total_rows_exact: bool,
    pub elapsed_ms: u128,
    /// Where it ran.
    pub execution: crate::compute::execution::Execution,
}

#[hotpath::measure]
pub fn run_cli_of(conn: &Connection, sql: &str, limit: usize) -> Result<CliResult> {
    let started = Instant::now();
    let mut stmt = conn.prepare(sql)?;
    let mut rows = query_streaming(&mut stmt)?;
    let executed = rows
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Statement handle unavailable"))?;
    let column_count = executed.column_count();
    let mut columns = Vec::with_capacity(column_count);
    for ix in 0..column_count {
        let ty = executed.column_type(ix);
        columns.push(CliColumn {
            name: executed.column_name(ix)?.clone(),
            arrow_type: format!("{ty:?}"),
        });
    }
    // A zoned timestamp's value is a UTC instant; its `iso` says so.
    let zoned: Vec<bool> = columns
        .iter()
        .map(|c| c.arrow_type.starts_with("Timestamp(") && !c.arrow_type.ends_with("None)"))
        .collect();
    let untyped: Vec<bool> = columns.iter().map(|c| c.arrow_type == "Null").collect();
    let row_budget = limit.min(MAX_CELLS / column_count.max(1));
    let mut out = Vec::new();
    let mut truncated = false;
    while let Some(row) = rows.next()? {
        if out.len() >= row_budget {
            truncated = true;
            break;
        }
        let mut cells = Vec::with_capacity(column_count);
        for (ix, &zoned) in zoned.iter().enumerate() {
            let value = if untyped[ix] {
                ValueRef::Null
            } else {
                row.get_ref(ix)?
            };
            cells.push(format::cli_value(value, zoned)?);
        }
        out.push(cells);
    }
    // Past the cap, count without reading cells, so a truncated result still
    // says how big the answer is. The row that tripped the cap is one.
    let mut total_rows = out.len() + usize::from(truncated);
    let mut total_rows_exact = true;
    if truncated {
        let mut ahead = 1;
        while rows.next()?.is_some() {
            total_rows += 1;
            ahead += 1;
            if ahead >= COUNT_AHEAD {
                total_rows_exact = rows.next()?.is_none();
                total_rows += usize::from(!total_rows_exact);
                break;
            }
        }
    }
    Ok(CliResult {
        columns,
        row_count: out.len(),
        rows: out,
        truncated,
        total_rows,
        total_rows_exact,
        elapsed_ms: started.elapsed().as_millis(),
        execution: crate::compute::execution::Execution::local(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColumnKind {
    Numeric,
    Text,
    Boolean,
    Temporal,
    Other,
}

#[derive(Clone, Debug)]
pub struct ColumnMeta {
    pub name: String,
    pub duck_type: String,
    pub kind: ColumnKind,
}

#[derive(Clone, Debug)]
pub struct QueryResult {
    pub columns: Vec<ColumnMeta>,
    pub rows: Vec<Vec<String>>,
    pub elapsed_ms: u128,
    pub truncated: bool,
    /// The `(row, column)` of each cell holding the text `NULL`, which `rows`
    /// shows just as it shows a SQL NULL. Kept apart because they are rare and
    /// a filter has to tell them apart.
    pub text_nulls: std::collections::HashSet<(usize, usize)>,
}

impl QueryResult {
    /// Whether a cell is SQL NULL, rather than the text that reads the same.
    pub fn is_sql_null(&self, row: usize, column: usize) -> bool {
        self.rows
            .get(row)
            .and_then(|cells| cells.get(column))
            .is_some_and(|cell| cell == "NULL")
            && !self.text_nulls.contains(&(row, column))
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }
}

#[derive(Clone, Debug)]
pub enum QueryOutcome {
    Rows(QueryResult),
    /// DDL/DML that returned no result set; `0` when the count is unknown.
    Affected {
        count: u64,
        elapsed_ms: u128,
    },
}

/// Execute `stmt` and return its rows, fetched from DuckDB a chunk at a time.
///
/// `Statement::query` executes through `duckdb_execute_prepared`, which
/// builds the *whole* result before the first row comes back: a `SELECT *`
/// over a 10M-row file scans and holds all 10M rows even though the caller
/// keeps the first 100k. Streaming execution produces rows as they are
/// fetched, so stopping at the row budget stops the scan too.
///
/// duckdb-rs has no streaming `Rows` constructor, but `stream_arrow` runs
/// the streaming execution and leaves the result on the statement, where
/// `raw_query` reads it row by row (the Arrow iterator itself is unused).
fn query_streaming<'stmt>(stmt: &'stmt mut duckdb::Statement<'_>) -> Result<duckdb::Rows<'stmt>> {
    drop(stmt.stream_arrow([])?);
    Ok(stmt.raw_query())
}

/// `sql` on a fresh in-memory connection of its own, holding nothing but
/// what the SQL makes: the scroll benchmark's scenarios.
#[cfg(feature = "scroll-bench")]
pub fn run_alone(sql: &str) -> Result<QueryOutcome> {
    run_of(&Connection::open_in_memory()?, sql)
}

pub fn run(sql: &str) -> Result<QueryOutcome> {
    crate::compute::db::with_connection(|conn| run_of(conn, sql))
}

/// Temporarily sets DuckDB's `file_search_path` on a connection and restores
/// the previous setting when dropped, so errors and panics cannot leak a
/// folder onto the shared connection.
pub(crate) struct SearchPathGuard<'a> {
    conn: &'a Connection,
    previous: String,
    restored: bool,
}

impl<'a> SearchPathGuard<'a> {
    pub(crate) fn push(conn: &'a Connection, search_path: &str) -> Result<Self> {
        let previous: String =
            conn.query_row("SELECT current_setting('file_search_path')", [], |row| {
                row.get(0)
            })?;
        conn.execute_batch(&set_file_search_path(search_path))?;
        Ok(Self {
            conn,
            previous,
            restored: false,
        })
    }

    /// Restore `file_search_path` explicitly and propagate any DuckDB error.
    pub(crate) fn restore(mut self) -> Result<()> {
        self.restored = true;
        self.conn
            .execute_batch(&set_file_search_path(&self.previous))?;
        Ok(())
    }
}

impl Drop for SearchPathGuard<'_> {
    fn drop(&mut self) {
        if !self.restored {
            let _ = self
                .conn
                .execute_batch(&set_file_search_path(&self.previous));
        }
    }
}

/// `run`, with relative file paths looked up in `search_path` as well — a
/// dashboard's folder. The connection is the one every tab shares, so the
/// setting it had is put back before the lock is let go, whatever the query
/// did.
pub fn run_searching(search_path: Option<&str>, sql: &str) -> Result<QueryOutcome> {
    let Some(search_path) = search_path else {
        return run(sql);
    };
    crate::compute::db::with_connection(|conn| {
        let guard = SearchPathGuard::push(conn, search_path)?;
        let outcome = run_of(conn, sql);
        guard.restore()?;
        outcome
    })
}

/// The statement that sets `file_search_path` to `path`.
pub(crate) fn set_file_search_path(path: &str) -> String {
    format!("SET file_search_path = {}", crate::sql::literal(path))
}

pub fn run_of(conn: &Connection, sql: &str) -> Result<QueryOutcome> {
    run_capped(conn, sql, MAX_ROWS)
}

/// [`run_of`], keeping at most `max_rows` rows: the scan stops there too.
#[hotpath::measure]
pub(crate) fn run_capped(conn: &Connection, sql: &str, max_rows: usize) -> Result<QueryOutcome> {
    let started = Instant::now();
    // Before it runs, and whether or not it succeeds: a statement that fails
    // halfway may still have written. A read leaves profiles valid.
    if !is_read_only_fast(sql) {
        crate::compute::overview_cache::data_changed();
    }
    let mut stmt = conn.prepare(sql)?;

    if !returns_rows(sql) {
        let count = stmt.execute([])?;
        return Ok(QueryOutcome::Affected {
            count: count as u64,
            elapsed_ms: started.elapsed().as_millis(),
        });
    }

    // Column metadata is only available after execution, so execute first
    // and inspect afterwards.
    let mut rows = query_streaming(&mut stmt)?;
    let executed = rows
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Statement handle unavailable"))?;
    let column_count = executed.column_count();

    if column_count == 0 {
        return Ok(QueryOutcome::Affected {
            count: 0,
            elapsed_ms: started.elapsed().as_millis(),
        });
    }

    let mut columns = Vec::with_capacity(column_count);
    for ix in 0..column_count {
        let name = executed
            .column_name(ix)
            .cloned()
            .unwrap_or_else(|_| format!("col{ix}"));
        let column_type = executed.column_type(ix);
        let duck_type = format!("{column_type:?}");
        let kind = classify(&column_type);
        columns.push(ColumnMeta {
            name,
            duck_type,
            kind,
        });
    }

    // `duckdb_file::config` keeps DuckDB 2.0's NULL type out of results, but a script
    // can `RESET legacy_disable_null_type`; an untyped NULL column then comes
    // back as Arrow's Null, which `Row::get_ref` panics on. Every cell of one
    // is NULL. (Nested in a struct or list it still panics in duckdb-rs.)
    let untyped: Vec<bool> = columns.iter().map(|c| c.duck_type == "Null").collect();

    // Whichever of the two caps binds for this result's shape.
    let row_budget = max_rows.min(MAX_CELLS / column_count.max(1)).max(1);

    let mut out_rows = Vec::new();
    let mut text_nulls = std::collections::HashSet::new();
    let mut truncated = false;
    while let Some(row) = rows.next()? {
        if out_rows.len() >= row_budget {
            truncated = true;
            break;
        }
        let mut cells = Vec::with_capacity(column_count);
        for (ix, &untyped) in untyped.iter().enumerate() {
            // `get_ref` borrows out of the result vector; `get::<Value>` would
            // allocate an owned value per cell just to throw it away here.
            let value = if untyped {
                ValueRef::Null
            } else {
                row.get_ref(ix)?
            };
            if matches!(value, ValueRef::Text(b"NULL")) {
                text_nulls.insert((out_rows.len(), ix));
            }
            cells.push(value_ref_to_string(value));
        }
        out_rows.push(cells);
    }

    Ok(QueryOutcome::Rows(QueryResult {
        columns,
        rows: out_rows,
        elapsed_ms: started.elapsed().as_millis(),
        truncated,
        text_nulls,
    }))
}

/// The UTF-8 byte range in `sql` that an error `message` points at, if it
/// points at all.
///
/// Parser and binder errors render their position as a caret under the
/// offending line:
///
/// ```text
/// Catalog Error: Table with name t does not exist!
///
/// LINE 2: from t
///              ^
/// ```
///
/// The caret column counts *characters*, and the caret line is indented by
/// the whole `LINE n: ` label, so the label width comes off before the column
/// means anything. One caret marks where the token starts, so the range
/// extends over the token; a run of carets already spans it. Errors without a
/// position (runtime failures, a batch whose bind error carries none) return
/// `None`, and a rendered line that does not match the SQL — a DuckDB that
/// truncates long lines would produce one — yields `None` rather than a
/// squiggle in the wrong place.
pub fn error_byte_range(sql: &str, message: &str) -> Option<Range<usize>> {
    let mut rendered = message.lines();
    while let Some(header) = rendered.next() {
        let Some(rest) = header.strip_prefix("LINE ") else {
            continue;
        };
        let Some((digits, shown)) = rest.split_once(": ") else {
            continue;
        };
        let Ok(number) = digits.parse::<usize>() else {
            continue;
        };
        if number == 0 {
            continue;
        }
        let caret = rendered.next().unwrap_or("");
        let padding = caret.len() - caret.trim_start_matches(' ').len();
        let label = "LINE ".len() + digits.len() + ": ".len();
        let column = padding.checked_sub(label)?;
        let carets = caret
            .trim_start_matches(' ')
            .chars()
            .take_while(|&c| c == '^')
            .count();

        // The line the number refers to, in the SQL that was run.
        let mut line_start = 0;
        for _ in 1..number {
            line_start = sql[line_start..].find('\n').map(|ix| line_start + ix + 1)?;
        }
        let line_end = sql[line_start..]
            .find('\n')
            .map(|ix| line_start + ix)
            .unwrap_or(sql.len());
        let line = &sql[line_start..line_end];
        let line = line.strip_suffix('\r').unwrap_or(line);
        // Trust the position only while the rendered line is the SQL's own;
        // otherwise the column maps to text the user never wrote.
        if shown != line {
            continue;
        }

        let byte_of_char = |index: usize| {
            line.char_indices()
                .nth(index)
                .map(|(ix, _)| ix)
                .unwrap_or(line.len())
        };
        let start = line_start + byte_of_char(column);
        let end = if carets > 1 {
            line_start + byte_of_char(column + carets)
        } else {
            // One caret marks where the token starts; underline the token.
            let mut end = start;
            for ch in sql[start..line_end].chars() {
                if ch.is_whitespace() {
                    break;
                }
                end += ch.len_utf8();
            }
            end
        };
        if start < end {
            return Some(start..end);
        }
        // A caret at or past the line's end marks nothing on its own; fall
        // back to the last character, which is where the caret was read.
        let (ix, ch) = line.char_indices().next_back()?;
        return Some(line_start + ix..line_start + ix + ch.len_utf8());
    }
    None
}

/// The one statement `sql` holds, without its `;`, or why there is not
/// exactly one.
///
/// Explain and Profile wrap the editor's text in a prefix, and DuckDB runs
/// every statement of a prepared text but the last one: wrapping
/// `SELECT 1; DELETE FROM t` would delete before anything is explained.
pub(crate) fn single_statement(sql: &str) -> Result<&str> {
    match crate::compute::script::split(sql).as_slice() {
        [piece] if piece.kind == crate::compute::script::PieceKind::Sql => {
            Ok(&sql[piece.range.clone()])
        }
        _ => anyhow::bail!(crate::i18n::tr("query.single_statement")),
    }
}

/// Whether `sql` is one statement that only reads, by DuckDB's own parser:
/// `json_serialize_sql` serializes a single SELECT — `FROM`, `VALUES`,
/// `TABLE`, `SHOW`, `DESCRIBE` and `SUMMARIZE` all parse to one — and
/// refuses anything else, including a write behind a `WITH`. Nothing runs.
pub(crate) fn is_read_only_query(conn: &Connection, sql: &str) -> Result<bool> {
    let failed: Option<bool> = conn.query_row(
        "SELECT (json_serialize_sql(?::VARCHAR)::JSON ->> 'error')::BOOLEAN",
        [sql],
        |row| row.get(0),
    )?;
    Ok(failed == Some(false))
}

/// Heuristic: does this statement produce a result set worth displaying?
/// DuckDB returns a `Count` column for DDL/DML run through `query`, so we
/// decide by the leading keyword instead (leading line comments skipped).
fn returns_rows(sql: &str) -> bool {
    matches!(
        keyword_of(sql).as_str(),
        "select"
            | "with"
            | "show"
            | "describe"
            | "desc"
            | "explain"
            | "pragma"
            | "summarize"
            | "values"
            | "from"
            | "table"
            | "pivot"
            | "unpivot"
            | "call"
    )
}

/// Pure-Rust fast check for whether `sql` is a single read-only query that
/// cannot mutate data or session state. Avoids the two FFI DuckDB parses of
/// [`is_subquery`] on every read query; errs toward `false` (invalidating the
/// overview cache) whenever a mutating keyword or multiple statements appear.
fn is_read_only_fast(sql: &str) -> bool {
    matches!(
        keyword_of(sql).as_str(),
        "select" | "with" | "from" | "values" | "table" | "pivot" | "unpivot"
    ) && !may_change_catalog(sql)
        && single_statement(sql).is_ok()
}

/// Whether `sql` is a query that can sit in a `FROM ( … )` and be run again
/// to produce a column overview. This checks statement syntax only.
pub fn is_subquery(sql: &str) -> bool {
    matches!(
        keyword_of(sql).as_str(),
        "select" | "with" | "from" | "values" | "table" | "pivot" | "unpivot"
    ) && single_statement(sql).is_ok_and(|body| {
        crate::compute::parse::one_statement(body).is_ok()
            && crate::compute::parse::one_statement(&format!("SELECT * FROM (\n{body}\n)")).is_ok()
    })
}

/// The statement's leading keyword, lowercased, leading line comments skipped.
fn keyword_of(sql: &str) -> String {
    let mut rest = sql.trim_start_matches(crate::sql::sql_space);
    loop {
        if let Some(end) = crate::sql::comment_end(rest, 0) {
            rest = rest[end..].trim_start_matches(crate::sql::sql_space);
        } else if let Some(inner) = rest.strip_prefix('(') {
            rest = inner.trim_start_matches(crate::sql::sql_space);
        } else {
            let end = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
            return rest[..end].to_ascii_lowercase();
        }
    }
}

/// Keywords whose presence means the statement may have changed what the
/// schema sidebar shows — the table/view list, their columns, or the row
/// estimates that DML moves.
const MUTATING_KEYWORDS: &[&str] = &[
    "insert",
    "update",
    "delete",
    "create",
    "drop",
    "alter",
    "attach",
    "detach",
    "truncate",
    "replace",
    "copy",
    "install",
    "load",
    "set",
    "reset",
    "call",
    "pragma",
    "use",
    "comment",
    "grant",
    "revoke",
    "begin",
    "commit",
    "rollback",
    "vacuum",
    "checkpoint",
    "export",
    "import",
    "execute",
    "analyze",
];

/// Whether running `sql` warrants reloading the catalog.
///
/// Word-wise so it sees mutations wherever they sit — inside a CTE, or after a
/// `;` in pasted text — rather than trusting the leading keyword. It errs
/// toward `true`: a table or literal that happens to contain one of these
/// words costs one redundant catalog load, whereas a missed mutation would
/// leave a stale sidebar until the user hits refresh.
pub fn may_change_catalog(sql: &str) -> bool {
    sql.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .any(|word| {
            MUTATING_KEYWORDS
                .iter()
                .any(|keyword| word.eq_ignore_ascii_case(keyword))
        })
}

/// Classify a result column for right-alignment and chart axis selection.
///
/// Matches the Arrow type directly rather than going through
/// `duckdb::types::Type`, whose `From<&DataType>` conversion panics on types
/// it does not model (`INTERVAL` among them) — which would take down the query
/// thread for an otherwise valid query.
fn classify(ty: &DataType) -> ColumnKind {
    match ty {
        DataType::Int8
        | DataType::Int16
        | DataType::Int32
        | DataType::Int64
        | DataType::UInt8
        | DataType::UInt16
        | DataType::UInt32
        | DataType::UInt64
        | DataType::Float16
        | DataType::Float32
        | DataType::Float64
        | DataType::Decimal32(..)
        | DataType::Decimal64(..)
        | DataType::Decimal128(..)
        | DataType::Decimal256(..) => ColumnKind::Numeric,
        DataType::Boolean => ColumnKind::Boolean,
        DataType::Timestamp(..)
        | DataType::Date32
        | DataType::Date64
        | DataType::Time32(..)
        | DataType::Time64(..)
        | DataType::Duration(..)
        | DataType::Interval(..) => ColumnKind::Temporal,
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => ColumnKind::Text,
        _ => ColumnKind::Other,
    }
}

/// The text a failed query put in double quotes, meaning a string:
/// `WHERE level = "error"` makes DuckDB look for a column named `error`,
/// since double quotes name things and single quotes make strings. Read from
/// the error alone, whose `LINE` context shows the name still in its quotes.
pub(crate) fn double_quoted_string(message: &str) -> Option<String> {
    let column = message
        .split_once("Referenced column \"")?
        .1
        .split_once('"')?
        .0;
    let (_, context) = message.split_once("LINE ")?;
    context
        .contains(&format!("\"{column}\""))
        .then(|| column.to_string())
}

/// The setting a failed `SET` named, when DuckDB refused it because the
/// database is already open: `allow_unsigned_extensions`, `access_mode` and a
/// few more are read only as a database opens, and `enable_external_access`
/// or `allow_community_extensions`, once off, stay off until it closes. Read
/// from the error alone.
pub(crate) fn open_time_setting(message: &str) -> Option<&str> {
    let (before, _) = message.split_once(" while database is running")?;
    if before.ends_with("Cannot enable external access") {
        return Some("enable_external_access");
    }
    let (_, name) = before.strip_suffix(" setting")?.rsplit_once(' ')?;
    before
        .ends_with(&format!("Cannot change {name} setting"))
        .then_some(name)
}

/// The date part a failed query left unquoted, as SQL Server's dialect
/// writes it: `date_trunc(month, d)` makes DuckDB look for a column named
/// `month`. Read from the error alone, whose `LINE` context quotes the call.
pub(crate) fn unquoted_date_part(message: &str) -> Option<String> {
    const PARTS: &[&str] = &[
        "year",
        "quarter",
        "month",
        "week",
        "day",
        "hour",
        "minute",
        "second",
        "millisecond",
        "microsecond",
        "decade",
        "century",
        "millennium",
        "dow",
        "doy",
        "isodow",
        "dayofweek",
        "dayofyear",
        "epoch",
    ];
    const FUNCTIONS: &[&str] = &[
        "date_trunc",
        "datetrunc",
        "date_part",
        "datepart",
        "date_diff",
        "datediff",
        "date_sub",
        "datesub",
    ];
    let column = message
        .split_once("Referenced column \"")?
        .1
        .split_once('"')?
        .0;
    let part = column.to_ascii_lowercase();
    let singular = part.strip_suffix('s').unwrap_or(&part);
    if !PARTS.contains(&part.as_str()) && !PARTS.contains(&singular) {
        return None;
    }
    let lower = message.to_ascii_lowercase();
    let called = FUNCTIONS.iter().any(|function| {
        lower
            .match_indices(&format!("{function}("))
            .any(|(at, call)| {
                let args = lower[at + call.len()..].trim_start();
                args.strip_prefix(part.as_str()).is_some_and(|rest| {
                    !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                })
            })
    });
    called.then(|| column.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        Connection::open_in_memory_with_flags(crate::storage::duckdb_file::config().unwrap())
            .unwrap()
    }

    #[test]
    fn an_unquoted_date_part_is_named_from_the_error() {
        let conn = mem();
        conn.execute_batch("CREATE TABLE s(order_date DATE)")
            .unwrap();
        let error = conn
            .prepare("SELECT date_trunc(month,order_date) FROM s")
            .err()
            .unwrap()
            .to_string();
        assert_eq!(
            unquoted_date_part(&error).as_deref(),
            Some("month"),
            "{error}"
        );
        let error = conn
            .prepare("SELECT datediff( Day , order_date, order_date) FROM s")
            .err()
            .unwrap()
            .to_string();
        assert_eq!(
            unquoted_date_part(&error).as_deref(),
            Some("Day"),
            "{error}"
        );
        // A missing column that only looks like a part, outside such a call.
        let error = conn
            .prepare("SELECT month FROM s")
            .err()
            .unwrap()
            .to_string();
        assert_eq!(unquoted_date_part(&error), None, "{error}");
        let error = conn
            .prepare("SELECT monthly FROM s")
            .err()
            .unwrap()
            .to_string();
        assert_eq!(unquoted_date_part(&error), None, "{error}");
    }

    #[test]
    fn a_setting_read_only_at_open_is_named_from_the_error() {
        let conn = mem();
        for (sql, setting) in [
            (
                "SET allow_unsigned_extensions = true",
                "allow_unsigned_extensions",
            ),
            ("SET access_mode = 'read_only'", "access_mode"),
            (
                "SET allow_unredacted_secrets = true",
                "allow_unredacted_secrets",
            ),
        ] {
            let error = conn.execute_batch(sql).unwrap_err().to_string();
            assert_eq!(open_time_setting(&error), Some(setting), "{error}");
        }
        // Off is taken at once; it is turning them back on that is refused.
        for setting in ["allow_community_extensions", "enable_external_access"] {
            conn.execute_batch(&format!("SET {setting} = false"))
                .unwrap();
            let error = conn
                .execute_batch(&format!("SET {setting} = true"))
                .unwrap_err()
                .to_string();
            assert_eq!(open_time_setting(&error), Some(setting), "{error}");
        }
        // A setting refused for its value is not one of these.
        let error = mem()
            .execute_batch("SET threads = 0")
            .unwrap_err()
            .to_string();
        assert_eq!(open_time_setting(&error), None, "{error}");
    }

    #[test]
    fn a_double_quoted_string_is_named_from_the_error() {
        let conn = mem();
        conn.execute_batch("CREATE TABLE logs(\"Level\" VARCHAR)")
            .unwrap();
        let error = conn
            .prepare("SELECT * FROM logs WHERE Level=\"error\"")
            .err()
            .unwrap()
            .to_string();
        assert_eq!(
            double_quoted_string(&error).as_deref(),
            Some("error"),
            "{error}"
        );
        // A missing column written bare is a typo, not a string.
        let error = conn
            .prepare("SELECT * FROM logs WHERE Levle = 'error'")
            .err()
            .unwrap()
            .to_string();
        assert_eq!(double_quoted_string(&error), None, "{error}");
    }

    /// The message shapes here are real DuckDB renderings; the assertions are
    /// byte ranges into the SQL the editor holds.
    #[test]
    fn error_positions_map_to_sql_bytes() {
        assert_eq!(
            error_byte_range("abc\r\ndef", "LINE 1: abc\n          ^"),
            Some(2..3)
        );
        assert_eq!(error_byte_range("abc", "LINE 0: abc\n        ^"), None);
        // A binder error names the column; one caret underlines the token.
        assert_eq!(
            error_byte_range(
                "select frum t",
                "Binder Error: Referenced column \"frum\" was not found\n\nLINE 1: select frum t\n               ^",
            ),
            Some(7..11)
        );

        // A later line, and a label wider than one digit.
        assert_eq!(
            error_byte_range(
                "-- 1\n-- 2\n-- 3\n-- 4\n-- 5\n-- 6\n-- 7\n-- 8\n-- 9\nselect nope",
                "Binder Error: Referenced column \"nope\" was not found\n\nLINE 10: select nope\n                ^",
            ),
            Some(52..56)
        );

        // The caret counts characters, not bytes: `é` is two bytes, so the
        // byte range sits one past the character column.
        assert_eq!(
            error_byte_range(
                "select 'aé' as x, nope",
                "Binder Error: Referenced column \"nope\" was not found\n\nLINE 1: select 'aé' as x, nope\n                          ^",
            ),
            Some(19..23)
        );

        // A run of carets already spans the token, including its last byte.
        assert_eq!(
            error_byte_range(
                "select 1\nfrom missing",
                "Catalog Error: Table with name missing does not exist!\n\nLINE 2: from missing\n             ^^^^^^^",
            ),
            Some(14..21)
        );

        // A caret at the end of the line still marks the last character.
        assert_eq!(
            error_byte_range(
                "select 'aé' +",
                "Binder Error: No function matches ...\n\nLINE 1: select 'aé' +\n                    ^",
            ),
            Some(13..14)
        );
    }

    #[test]
    fn errors_without_a_position_mark_nothing() {
        assert_eq!(
            error_byte_range("select *", "Parser Error: syntax error at end of input"),
            None
        );
        // A rendered line that is not the SQL's own — as a truncation of a
        // long line would read — is refused rather than misplaced.
        assert_eq!(
            error_byte_range(
                "select frum t",
                "Parser Error: ...\n\nLINE 1: select …\n               ^",
            ),
            None
        );
        // The line number must exist in the SQL that was run.
        assert_eq!(
            error_byte_range(
                "select 1",
                "Parser Error: ...\n\nLINE 9: select 1\n               ^"
            ),
            None
        );
    }

    #[test]
    fn only_queries_count_as_subqueries() {
        assert!(returns_rows("/* note */ (SELECT 1)"));
        assert!(returns_rows("\u{feff}/* note */\u{200b}(\u{2060}SeLeCt 1)"));
        assert!(returns_rows("UNPIVOT t ON a, b"));
        assert!(!is_subquery("SELECT 1; SELECT 2"));
        assert!(!is_subquery("SELECT FROM"));
        assert!(is_subquery("(SELECT 1)"));
        for sql in [
            "SELECT 1",
            "-- c\nwith x as (select 1) from x",
            "FROM t",
            "VALUES (1)",
        ] {
            assert!(is_subquery(sql), "{sql}");
        }
        for sql in [
            "CALL pragma_version()",
            "PRAGMA version",
            "SHOW TABLES",
            "INSERT INTO t VALUES (1)",
        ] {
            assert!(!is_subquery(sql), "{sql}");
        }
    }

    #[test]
    fn an_untyped_null_column_reads_after_the_setting_is_reset() {
        let conn = mem();
        conn.execute_batch("RESET legacy_disable_null_type")
            .unwrap();
        let QueryOutcome::Rows(result) = run_of(&conn, "SELECT NULL AS a, 1 AS b").unwrap() else {
            panic!("expected rows");
        };
        assert_eq!(result.rows, vec![vec!["NULL", "1"]]);
        let cli = run_cli_of(&conn, "SELECT NULL AS a", 10).unwrap();
        assert_eq!(cli.rows, vec![vec![serde_json::Value::Null]]);
    }

    #[test]
    fn select_returns_typed_columns() {
        let conn = mem();
        conn.execute_batch(
            "CREATE TABLE t(a INTEGER, b VARCHAR, c DOUBLE); INSERT INTO t VALUES (1, 'x', 2.5);",
        )
        .unwrap();
        let outcome = run_of(&conn, "SELECT * FROM t").unwrap();
        let QueryOutcome::Rows(result) = outcome else {
            panic!("expected rows");
        };
        assert_eq!(result.columns.len(), 3);
        assert_eq!(result.columns[0].kind, ColumnKind::Numeric);
        assert_eq!(result.columns[1].kind, ColumnKind::Text);
        assert_eq!(result.rows, vec![vec!["1", "x", "2.5"]]);
    }

    #[test]
    fn dml_returns_affected_count() {
        let conn = mem();
        let outcome = run_of(&conn, "CREATE TABLE t(a INTEGER)").unwrap();
        assert!(matches!(outcome, QueryOutcome::Affected { .. }));
    }

    #[test]
    fn wide_results_are_bounded_by_cells_not_just_rows() {
        let conn = mem();
        // 400 columns: the row cap alone would allow 40M cells.
        let selects: Vec<String> = (0..400).map(|ix| format!("i + {ix} AS c{ix}")).collect();
        let sql = format!("SELECT {} FROM range(200000) t(i)", selects.join(", "));
        let QueryOutcome::Rows(result) = run_of(&conn, &sql).unwrap() else {
            panic!("expected rows");
        };
        assert_eq!(result.columns.len(), 400);
        assert!(result.truncated);
        let cells = result.rows.len() * result.columns.len();
        assert!(
            cells <= MAX_CELLS,
            "{cells} cells exceeds the budget of {MAX_CELLS}"
        );
        // The budget should be spent, not left mostly unused.
        assert!(cells > MAX_CELLS / 2, "only {cells} cells materialized");

        // A narrow result is still governed by the row cap.
        let QueryOutcome::Rows(narrow) = run_of(&conn, "SELECT i FROM range(150000) t(i)").unwrap()
        else {
            panic!("expected rows");
        };
        assert_eq!(narrow.rows.len(), MAX_ROWS);
        assert!(narrow.truncated);
    }

    #[test]
    fn row_budget_stops_the_scan_not_just_the_copy() {
        // A billion rows: materialized before the cap applied, this held 8 GB
        // and ran for minutes. Streamed, it stops once the budget is full.
        let conn = mem();
        let started = Instant::now();
        let QueryOutcome::Rows(result) =
            run_of(&conn, "SELECT i FROM range(1000000000) t(i)").unwrap()
        else {
            panic!("expected rows");
        };
        assert_eq!(result.rows.len(), MAX_ROWS);
        assert!(result.truncated);
        assert_eq!(result.rows[0], vec!["0".to_string()]);
        assert!(started.elapsed().as_secs() < 30, "the scan ran to the end");

        let cli = run_cli_of(&conn, "SELECT i FROM range(1000000000) t(i)", 10).unwrap();
        assert_eq!(cli.rows.len(), 10);
        assert!(cli.truncated);
        // Counting past the cap stops too, and says the total is a floor.
        assert_eq!(cli.total_rows, 10 + COUNT_AHEAD + 1);
        assert!(!cli.total_rows_exact);
        assert!(started.elapsed().as_secs() < 30, "the count ran to the end");
    }

    #[test]
    fn a_truncated_cli_result_says_how_many_rows_there_were() {
        let conn = mem();
        let cli = run_cli_of(&conn, "SELECT i FROM range(12345) t(i)", 10).unwrap();
        assert_eq!(cli.row_count, 10);
        assert!(cli.truncated);
        assert_eq!(cli.total_rows, 12345);
        assert!(cli.total_rows_exact);

        // Exactly at the counting limit is still exact.
        let edge = format!("SELECT i FROM range({}) t(i)", 10 + COUNT_AHEAD);
        let cli = run_cli_of(&conn, &edge, 10).unwrap();
        assert_eq!(cli.total_rows, 10 + COUNT_AHEAD);
        assert!(cli.total_rows_exact);

        let whole = run_cli_of(&conn, "SELECT i FROM range(5) t(i)", 10).unwrap();
        assert!(!whole.truncated);
        assert_eq!(whole.total_rows, 5);
        assert!(whole.total_rows_exact);

        // A failure past the cap is still a failure, not a preview.
        let late = "SELECT CASE WHEN i < 5000 THEN i ELSE error('late') END FROM range(10000) t(i)";
        assert!(run_cli_of(&conn, late, 10).is_err());
    }

    #[test]
    fn a_dashboard_query_finds_files_beside_its_spec_and_leaves_the_setting_be() {
        let _guard = crate::compute::db::connection_guard();
        crate::compute::db::open_memory().unwrap();
        let folder = std::env::temp_dir().join(format!("ducklocal_search_{}", std::process::id()));
        std::fs::create_dir_all(folder.join("data")).unwrap();
        std::fs::write(folder.join("data").join("m.csv"), "v\n7\n").unwrap();
        let folder_text = folder.to_string_lossy().into_owned();

        let setting = || {
            crate::compute::db::with_connection(|conn| {
                Ok(
                    conn.query_row("SELECT current_setting('file_search_path')", [], |row| {
                        row.get::<_, String>(0)
                    })?,
                )
            })
            .unwrap()
        };
        let before = setting();
        let QueryOutcome::Rows(result) =
            run_searching(Some(&folder_text), "SELECT v FROM 'data/m.csv'").unwrap()
        else {
            panic!("expected rows");
        };
        assert_eq!(result.rows[0][0], "7");
        assert_eq!(setting(), before);
        // A failing query puts the setting back too.
        assert!(run_searching(Some(&folder_text), "SELECT v FROM 'data/none.csv'").is_err());
        assert_eq!(setting(), before);
        // Without the folder, the path means the working directory, as in a tab.
        assert!(run("SELECT v FROM 'data/m.csv'").is_err());

        std::fs::remove_dir_all(&folder).unwrap();
        crate::compute::db::close().unwrap();
    }

    #[test]
    fn search_path_guard_restores_on_drop_and_panic() {
        let conn = mem();
        let setting = |conn: &Connection| -> String {
            conn.query_row("SELECT current_setting('file_search_path')", [], |row| {
                row.get(0)
            })
            .unwrap()
        };
        let before = setting(&conn);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = SearchPathGuard::push(&conn, "temp_search_dir").unwrap();
            assert_eq!(setting(&conn), "temp_search_dir");
            panic!("boom");
        }));
        assert!(result.is_err());
        assert_eq!(setting(&conn), before);
    }

    #[test]
    fn errors_while_fetching_still_surface() {
        let conn = mem();
        assert!(run_of(&conn, "SELECT error('boom') FROM range(3)").is_err());
        assert!(run_cli_of(&conn, "SELECT error('boom') FROM range(3)", 10).is_err());
        // A result shorter than one chunk is complete, not truncated.
        let QueryOutcome::Rows(small) = run_of(&conn, "SELECT i FROM range(5) t(i)").unwrap()
        else {
            panic!("expected rows");
        };
        assert_eq!(small.rows.len(), 5);
        assert!(!small.truncated);
    }

    #[test]
    fn catalog_reload_is_skipped_for_reads_only() {
        assert!(!may_change_catalog("SELECT * FROM orders WHERE id = 1"));
        assert!(!may_change_catalog(
            "WITH daily AS (SELECT d, sum(x) FROM t GROUP BY d) SELECT * FROM daily"
        ));
        assert!(!may_change_catalog("SUMMARIZE orders"));
        assert!(!may_change_catalog("DESCRIBE orders"));

        assert!(may_change_catalog("CREATE TABLE t(a INT)"));
        assert!(may_change_catalog("insert into t values (1)"));
        assert!(may_change_catalog("DELETE FROM t"));
        assert!(may_change_catalog("ALTER TABLE t ADD COLUMN b INT"));
        // Mutations that a leading-keyword check would miss.
        assert!(may_change_catalog("SELECT 1; DROP TABLE t"));
        assert!(may_change_catalog(
            "WITH x AS (SELECT 1) INSERT INTO t SELECT * FROM x"
        ));
    }

    /// The crafted messages above pin the parsing; this pins the parsing
    /// against the messages the bundled DuckDB actually renders.
    #[test]
    fn real_duckdb_errors_map_to_the_span_they_render() {
        let conn = mem();
        let sql = "select 1\nfrom missing";
        let error = run_of(&conn, sql).unwrap_err().to_string();
        assert_eq!(error_byte_range(sql, &error), Some(14..21), "{error}");

        // Multibyte text before the caret: the column counts characters.
        let sql = "select 'aé' as x, nope";
        let error = run_of(&conn, sql).unwrap_err().to_string();
        assert_eq!(error_byte_range(sql, &error), Some(19..23), "{error}");

        // A runtime error renders no position, so nothing is marked.
        let sql = "select error('boom')";
        let error = run_of(&conn, sql).unwrap_err().to_string();
        assert_eq!(error_byte_range(sql, &error), None, "{error}");
    }
}
