//! A look at what a query returns while it is still being typed: its first
//! rows, read in passing and never at a cost the person did not ask for.
//!
//! Nobody pressed Run, so a preview is held to more than a run is:
//!
//! - It is one SELECT, by DuckDB's parser, in a read-only transaction, so a
//!   function that writes (`nextval`) is refused too.
//! - Everything it reads is known to be on this machine, through the views
//!   and macros it names. What cannot be told is not previewed: a half-typed
//!   query must not send a request or run up a bill.
//! - It leaves a transaction the person has open alone. An error inside one,
//!   or a second `BEGIN`, would abort it and lose what it wrote.
//! - It keeps [`MAX_ROWS`] rows, and its caller stops it with a [`Cancel`]
//!   after [`TIME_LIMIT`] or when a run needs the connection.
//!
//! Blocking; call via `smol::unblock` from UI code.

use std::collections::HashSet;
use std::time::Duration;

use anyhow::Result;
use duckdb::Connection;
use serde_json::Value;

use crate::compute::overview::Cancel;
use crate::compute::query::{QueryOutcome, QueryResult};

/// The rows a preview reads. A screenful many times over, and little enough
/// that a plain scan stops at once.
pub(crate) const MAX_ROWS: usize = 1_000;

/// How long a preview may hold the window's connection.
pub(crate) const TIME_LIMIT: Duration = Duration::from_secs(2);

/// What came of a preview that did not fail.
#[derive(Debug)]
pub(crate) enum Preview {
    Rows(QueryResult),
    Skipped(Skipped),
}

/// Why a query was not previewed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Skipped {
    /// Not one SELECT: a write, a script, or SQL not finished yet.
    NotAQuery,
    /// It reads, or may read, something that is not on this machine, or a
    /// whole tree of folders.
    MayReachFar,
    /// The person has a transaction open.
    InTransaction,
}

/// `sql`'s first rows on the window's connection. Fails as the query does, or
/// with [`crate::compute::overview::Cancelled`] once `cancel` is cancelled.
pub(crate) fn preview(sql: &str, cancel: &Cancel) -> Result<Preview> {
    // Before the lock as well as under it: one replaced while it waited has
    // nothing to wait for.
    if cancel.is_cancelled() {
        return Err(crate::compute::overview::Cancelled.into());
    }
    crate::compute::db::with_connection(|conn| preview_of(conn, sql, cancel))
}

pub(crate) fn preview_of(conn: &Connection, sql: &str, cancel: &Cancel) -> Result<Preview> {
    let Ok(sql) = crate::compute::query::single_statement(sql) else {
        return Ok(Preview::Skipped(Skipped::NotAQuery));
    };
    let Some(tree) = tree_of(sql) else {
        return Ok(Preview::Skipped(Skipped::NotAQuery));
    };
    if in_transaction(conn)? {
        return Ok(Preview::Skipped(Skipped::InTransaction));
    }
    if !stays_here(conn, tree)? {
        return Ok(Preview::Skipped(Skipped::MayReachFar));
    }
    // The transaction is opened and ended outside `Cancel::run`, so a cancel
    // can only interrupt the query and never the ROLLBACK.
    let transaction = ReadOnly::begin(conn)?;
    let outcome = cancel.run(conn, || {
        crate::compute::query::run_capped(conn, sql, MAX_ROWS)
    });
    drop(transaction);
    Ok(match outcome? {
        QueryOutcome::Rows(rows) => Preview::Rows(rows),
        QueryOutcome::Affected { .. } => Preview::Skipped(Skipped::NotAQuery),
    })
}

/// A read-only transaction, rolled back when dropped so that no failure or
/// panic leaves the shared connection inside it.
struct ReadOnly<'a>(&'a Connection);

impl<'a> ReadOnly<'a> {
    fn begin(conn: &'a Connection) -> Result<Self> {
        conn.execute_batch("BEGIN TRANSACTION READ ONLY")?;
        Ok(Self(conn))
    }
}

impl Drop for ReadOnly<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.0.execute_batch("ROLLBACK") {
            tracing::warn!("A preview's transaction did not end: {error}");
        }
    }
}

/// Whether a transaction is open on `conn`. Each statement outside one has a
/// transaction, and so an id, of its own; asking with a `BEGIN` instead would
/// abort the one that is open.
fn in_transaction(conn: &Connection) -> Result<bool> {
    let id = || -> Result<i64> {
        Ok(conn.query_row("SELECT txid_current()::BIGINT", [], |row| {
            row.get::<_, i64>(0)
        })?)
    };
    match (id(), id()) {
        (Ok(first), Ok(second)) => Ok(first == second),
        // One that has failed refuses every statement until its ROLLBACK.
        _ => Ok(true),
    }
}

/// The parse tree of a SELECT; `None` for anything else.
fn tree_of(sql: &str) -> Option<Value> {
    let text = crate::compute::parse::tree_of(sql).ok()?;
    let tree: Value = serde_json::from_str(&text).ok()?;
    (tree["error"] == Value::Bool(false)).then_some(tree)
}

/// Table functions that read the files they are given.
const READERS: &[&str] = &[
    "read_csv",
    "read_csv_auto",
    "read_parquet",
    "parquet_scan",
    "read_json",
    "read_json_auto",
    "read_json_objects",
    "read_json_objects_auto",
    "read_ndjson",
    "read_ndjson_auto",
    "read_ndjson_objects",
    "read_text",
    "read_blob",
    "read_xlsx",
];

/// Table functions that read nothing.
const MAKERS: &[&str] = &[
    "range",
    "generate_series",
    "unnest",
    "json_each",
    "json_tree",
];

/// Whether everything the query reads is sure to be on this machine.
fn stays_here(conn: &Connection, tree: Value) -> Result<bool> {
    let remote = remote_databases(conn)?;
    // With one of them the default, a bare name may be a table in it.
    let bare_is_remote = !remote.is_empty() && {
        let place: String = conn.query_row(
            "SELECT lower(current_database() || ',' || current_setting('search_path'))",
            [],
            |row| row.get(0),
        )?;
        remote.iter().any(|name| place.contains(name.as_str()))
    };

    let mut seen = HashSet::new();
    let mut trees = vec![tree];
    while let Some(tree) = trees.pop() {
        let mut names = Names::default();
        names.visit(&tree);
        if names.unsure
            || (names.lists_the_catalog && !remote.is_empty())
            || (bare_is_remote && !names.relations.is_empty())
            || names
                .qualifiers
                .iter()
                .any(|name| remote.contains(&name.to_lowercase()))
        {
            return Ok(false);
        }
        // A view or a macro reads what its own SQL does.
        for name in names.relations.into_iter().chain(names.functions) {
            if !seen.insert(name.to_lowercase()) {
                continue;
            }
            for body in definitions(conn, &name)? {
                match tree_of(&body) {
                    Some(tree) => trees.push(tree),
                    None => return Ok(false),
                }
            }
        }
    }
    Ok(true)
}

/// The attached databases that are not a DuckDB or SQLite file on this
/// machine, lowercased. A kind this does not know is taken as remote.
fn remote_databases(conn: &Connection) -> Result<HashSet<String>> {
    Ok(crate::compute::catalog::databases_of(conn)?
        .into_iter()
        .filter(|database| {
            let path = database.path.as_deref().unwrap_or("");
            !matches!(
                database.kind.to_ascii_lowercase().as_str(),
                "" | "duckdb" | "sqlite" | "sqlite_scanner"
            ) || leaves(path)
                || path.starts_with("md:")
        })
        .map(|database| database.name.to_lowercase())
        .collect())
}

/// The SELECTs behind every view and scalar macro called `name`, whichever
/// schema they are in.
fn definitions(conn: &Connection, name: &str) -> Result<Vec<String>> {
    let mut statement = conn.prepare(
        "SELECT sql, false FROM duckdb_views()
         WHERE NOT internal AND lower(view_name) = lower($1)
         UNION ALL
         SELECT macro_definition, true FROM duckdb_functions()
         WHERE NOT internal AND function_type = 'macro' AND lower(function_name) = lower($1)",
    )?;
    let rows = statement.query_map([name], |row| {
        Ok((row.get::<_, Option<String>>(0)?, row.get::<_, bool>(1)?))
    })?;
    let mut bodies = Vec::new();
    for row in rows {
        let (sql, is_macro) = row?;
        let sql = sql.unwrap_or_default();
        bodies.push(if is_macro {
            format!("SELECT {sql}")
        } else {
            // `CREATE VIEW v AS SELECT …`, as DuckDB writes it back. A name
            // that holds an AS of its own leaves something that does not
            // parse, which reads as not sure.
            sql.split_once(" AS ")
                .map(|(_, body)| body.trim_end().trim_end_matches(';').to_string())
                .unwrap_or_default()
        });
    }
    Ok(bodies)
}

/// Whether a path is an address rather than a file here.
fn leaves(path: &str) -> bool {
    path.contains("://")
}

/// Whether a path reads more, or for longer, than a file does: every folder
/// below one, or a device.
fn sprawls(path: &str) -> bool {
    path.contains("**") || path.starts_with("/dev/")
}

/// What one parse tree names.
#[derive(Default)]
struct Names {
    /// Tables, views and quoted files. A name a WITH defines is among them:
    /// taking it for a view as well only asks for more.
    relations: Vec<String>,
    /// The catalogs and schemas they were qualified with.
    qualifiers: Vec<String>,
    functions: Vec<String>,
    /// SHOW and its kin, which list every attached database's tables.
    lists_the_catalog: bool,
    /// It reads something that is not here, or that cannot be told.
    unsure: bool,
}

impl Names {
    fn visit(&mut self, node: &Value) {
        match node {
            Value::Object(map) => {
                match map.get("type").and_then(Value::as_str) {
                    Some("BASE_TABLE") => {
                        let name = map["table_name"].as_str().unwrap_or("");
                        self.unsure |= leaves(name) || sprawls(name);
                        self.relations.push(name.to_string());
                        self.qualifiers.extend(
                            ["catalog_name", "schema_name"]
                                .iter()
                                .filter_map(|field| map.get(*field)?.as_str())
                                .filter(|qualifier| !qualifier.is_empty())
                                .map(str::to_string),
                        );
                    }
                    Some("TABLE_FUNCTION") => {
                        let function = &map["function"];
                        let name = function["function_name"].as_str().unwrap_or("");
                        if READERS.contains(&name) {
                            self.unsure |= !reads_only_files_here(&function["arguments"]);
                        } else if !MAKERS.contains(&name) {
                            self.unsure = true;
                        }
                    }
                    Some("SHOW_REF") => self.lists_the_catalog = true,
                    _ => {}
                }
                if let Some(name) = map.get("function_name").and_then(Value::as_str) {
                    // Community extensions fetch from a scalar function.
                    self.unsure |= name.to_ascii_lowercase().starts_with("http");
                    self.functions.push(name.to_string());
                }
                map.values().for_each(|child| self.visit(child));
            }
            Value::Array(items) => items.iter().for_each(|item| self.visit(item)),
            _ => {}
        }
    }
}

/// Whether a reader's arguments are all written out, with no address among
/// them. A path worked out from a column or a variable could be anything.
fn reads_only_files_here(argument: &Value) -> bool {
    match argument {
        // `header = true`, the way DuckDB writes a named argument back in a
        // view: the left side is the argument's name, not a column.
        Value::Object(map)
            if map.get("type").and_then(Value::as_str) == Some("COMPARE_EQUAL")
                && map["left"]["class"] == "COLUMN_REF" =>
        {
            reads_only_files_here(&map["right"])
        }
        Value::Object(map) => {
            let written_out = match map.get("class").and_then(Value::as_str) {
                None => true,
                Some("CONSTANT") => !map["literal"]["text"]
                    .as_str()
                    .is_some_and(|text| leaves(text) || sprawls(text)),
                Some("FUNCTION") => matches!(
                    map["function_name"].as_str(),
                    Some("list_value" | "struct_pack")
                ),
                // `true` is a cast of 't'.
                Some("CAST") => true,
                Some(_) => false,
            };
            written_out && map.values().all(reads_only_files_here)
        }
        Value::Array(items) => items.iter().all(reads_only_files_here),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compute::overview::Cancelled;

    fn conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE t AS SELECT range AS n FROM range(5000)")
            .unwrap();
        conn
    }

    fn look(conn: &Connection, sql: &str) -> Preview {
        preview_of(conn, sql, &Cancel::default()).unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    fn rows(conn: &Connection, sql: &str) -> QueryResult {
        match look(conn, sql) {
            Preview::Rows(rows) => rows,
            other => panic!("{sql}: {other:?}"),
        }
    }

    fn skipped(conn: &Connection, sql: &str) -> Skipped {
        match look(conn, sql) {
            Preview::Skipped(why) => why,
            other => panic!("{sql}: {other:?}"),
        }
    }

    fn count(conn: &Connection) -> i64 {
        conn.query_row("SELECT count(*) FROM t", [], |row| row.get(0))
            .unwrap()
    }

    #[test]
    fn the_first_rows_of_a_query_show() {
        let conn = conn();
        let all = rows(&conn, "FROM t ORDER BY n DESC");
        assert_eq!(all.row_count(), MAX_ROWS);
        assert!(all.truncated);
        assert_eq!(all.rows[0][0], "4999");

        let few = rows(&conn, "WITH a AS (SELECT 1 AS x) SELECT * FROM a;");
        assert_eq!((few.row_count(), few.truncated), (1, false));
        assert!(!in_transaction(&conn).unwrap());
    }

    #[test]
    fn nothing_but_one_select_is_run() {
        let conn = conn();
        for sql in [
            "DELETE FROM t",
            "WITH a AS (SELECT 1) DELETE FROM t",
            "SELECT 1; DELETE FROM t",
            "CREATE TABLE u AS SELECT 1",
            "COPY t TO '/tmp/ducklocal-preview.csv'",
            "ATTACH ':memory:' AS m",
            "SET threads = 1",
            "SELECT * FRM t",
            "",
        ] {
            assert_eq!(skipped(&conn, sql), Skipped::NotAQuery, "{sql}");
        }
        assert_eq!(count(&conn), 5000);
    }

    #[test]
    fn a_function_that_writes_is_refused() {
        let conn = conn();
        conn.execute_batch("CREATE SEQUENCE s").unwrap();
        assert!(preview_of(&conn, "SELECT nextval('s')", &Cancel::default()).is_err());
        assert!(!in_transaction(&conn).unwrap());
        let next: i64 = conn
            .query_row("SELECT nextval('s')", [], |row| row.get(0))
            .unwrap();
        assert_eq!(next, 1);
    }

    /// The one that would lose someone's work.
    #[test]
    fn an_open_transaction_is_left_as_it_was() {
        let conn = conn();
        conn.execute_batch("BEGIN; INSERT INTO t VALUES (-1)")
            .unwrap();
        assert_eq!(skipped(&conn, "FROM t"), Skipped::InTransaction);
        assert_eq!(skipped(&conn, "FROM nowhere"), Skipped::InTransaction);
        conn.execute_batch("COMMIT").unwrap();
        assert_eq!(count(&conn), 5001);

        // One already aborted is the person's to roll back.
        conn.execute_batch("BEGIN").unwrap();
        conn.execute_batch("INSERT INTO t VALUES ('x')")
            .unwrap_err();
        assert_eq!(skipped(&conn, "FROM t"), Skipped::InTransaction);
        conn.execute_batch("ROLLBACK").unwrap();
        assert_eq!(rows(&conn, "FROM t LIMIT 1").row_count(), 1);
    }

    #[test]
    fn a_failed_preview_leaves_no_transaction() {
        let conn = conn();
        for sql in ["FROM nowhere", "SELECT 'x'::INT FROM t"] {
            assert!(preview_of(&conn, sql, &Cancel::default()).is_err(), "{sql}");
            assert!(!in_transaction(&conn).unwrap(), "{sql}");
        }
        conn.execute_batch("INSERT INTO t VALUES (1)").unwrap();
    }

    #[test]
    fn what_may_be_elsewhere_is_not_read() {
        let conn = conn();
        conn.execute_batch(
            "CREATE MACRO one() AS 1;
             CREATE MACRO peek() AS (SELECT count(*) FROM glob('none'));
             CREATE MACRO far() AS TABLE SELECT 1;",
        )
        .unwrap();
        // Refused by what the SQL says, before anything is bound: none of
        // these reaches the network from here.
        for sql in [
            "FROM 's3://bucket/a.parquet'",
            "SELECT * FROM t JOIN read_csv('https://example.com/a.csv') USING (n)",
            "FROM read_parquet(['a.parquet', 's3://bucket/b.parquet'])",
            "FROM read_csv(getvariable('path'))",
            "FROM read_csv((path = 's3://bucket/a.csv'))",
            "FROM postgres_scan('host=db', 'public', 't')",
            "SELECT (SELECT max(n) FROM 'gs://bucket/a.parquet')",
            "SELECT http_get('example.com')",
            "FROM checkpoint()",
            "FROM query('SELECT 1')",
            "FROM '/data/**/*.csv'",
            "FROM read_csv('/dev/stdin')",
            "SELECT peek()",
            "FROM far()",
        ] {
            assert_eq!(skipped(&conn, sql), Skipped::MayReachFar, "{sql}");
        }
        // An address that is only a value is not read.
        for sql in [
            "SELECT n FROM t WHERE n::VARCHAR LIKE 'https://%'",
            "SELECT one() FROM t",
            "FROM range(3)",
            "SUMMARIZE t",
            "DESCRIBE t",
            "SHOW TABLES",
        ] {
            rows(&conn, sql);
        }
    }

    #[test]
    fn a_view_is_as_far_as_what_it_reads() {
        let conn = conn();
        let dir = std::env::temp_dir().join(format!("ducklocal-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.csv");
        std::fs::write(&file, "a\n1\n2\n").unwrap();
        let csv = crate::sql::literal(&file.to_string_lossy());
        conn.execute_batch(&format!(
            "CREATE VIEW near AS SELECT * FROM read_csv({csv}, header = true, columns = {{'a': 'INT'}});
             CREATE TEMP VIEW nearer AS FROM near;
             CREATE VIEW away AS SELECT * FROM glob('none');
             CREATE VIEW further AS SELECT * FROM away;"
        ))
        .unwrap();
        assert_eq!(rows(&conn, "FROM nearer").row_count(), 2);
        assert_eq!(rows(&conn, &format!("FROM {csv}")).row_count(), 2);
        assert_eq!(skipped(&conn, "FROM further"), Skipped::MayReachFar);
        assert_eq!(
            skipped(&conn, "WITH x AS (FROM Further) FROM x"),
            Skipped::MayReachFar
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_cancelled_preview_stops_and_frees_the_connection() {
        let conn = conn();
        let cancel = std::sync::Arc::new(Cancel::default());
        let stop = cancel.clone();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            stop.cancel();
        });
        let error = preview_of(
            &conn,
            "SELECT count(*) FROM range(10000000) a, range(1000000) b WHERE a.range % 7 = b.range % 5",
            &cancel,
        )
        .unwrap_err();
        stopper.join().unwrap();
        assert!(error.is::<Cancelled>(), "{error}");
        assert!(!in_transaction(&conn).unwrap());
        assert_eq!(rows(&conn, "FROM t LIMIT 3").row_count(), 3);
    }
}
