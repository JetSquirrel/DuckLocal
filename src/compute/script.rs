//! What the editor's Run executes: a script of one or more statements, in
//! order, on the shared connection — the way the DuckDB shell reads its input.
//!
//! A script is split into pieces here rather than by DuckDB's parser for two
//! reasons. Dot commands (`.tables`, `.schema`) are shell syntax the parser
//! rejects, and each piece keeps its byte range in the editor text, so an
//! error in the third statement underlines the third statement.
//!
//! Execution stops at the first failure, as the shell's `-bail` does: running
//! `SELECT` after a failed `ATTACH` would only report a second, misleading
//! error. Pieces after it are reported as not run.
//!
//! The CLI's `query` command stays single-statement on purpose: its JSON
//! output is one result, and it validates before executing so a script cannot
//! slip a `COPY … TO` past it.

use std::ops::Range;

use anyhow::{anyhow, Result};
use duckdb::Connection;

use crate::compute::query::QueryOutcome;
use crate::i18n::{tr, trf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PieceKind {
    Sql,
    /// A shell command, `.name args` on one line.
    Dot,
}

/// One statement or dot command of a script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    pub kind: PieceKind,
    /// Byte range in the script, trimmed, without the terminating `;`.
    pub range: Range<usize>,
}

/// Split `script` into statements and dot commands.
///
/// Statements end at a `;` outside string literals, quoted identifiers,
/// dollar-quoted strings and comments; the last one needs none. A dot command
/// is a line starting with `.` where a statement would start, and ends at the
/// end of its line. A piece holding only comments is dropped.
pub fn split(script: &str) -> Vec<Piece> {
    let bytes = script.as_bytes();
    let mut pieces = Vec::new();
    let mut i = 0;
    while let Some(start) = skip_trivia(script, i) {
        let (kind, end) = if bytes[start] == b'.' {
            let end = script[start..]
                .find('\n')
                .map_or(script.len(), |ix| start + ix);
            (PieceKind::Dot, end)
        } else {
            let end = statement_end(script, start);
            (PieceKind::Sql, end)
        };
        let mut text = script[start..end].trim_end_matches(crate::sql::sql_space);
        if kind == PieceKind::Dot {
            text = text.strip_suffix(';').unwrap_or(text).trim_end();
        }
        pieces.push(Piece {
            kind,
            range: start..start + text.len(),
        });
        i = end;
    }
    pieces
}

/// The range of the statement or dot command a cursor at byte `at` is in: the
/// one it touches, its `;` and the rest of that line included; between two,
/// the one that follows, whose comments it may be in; after the last, the
/// last. `None` when `script` holds none.
pub fn statement_at(script: &str, at: usize) -> Option<Range<usize>> {
    let pieces = split(script);
    let mut ranges = pieces.iter().map(|piece| piece.range.clone()).peekable();
    while let Some(range) = ranges.next() {
        let line_end = script[range.end..]
            .find('\n')
            .map_or(script.len(), |ix| range.end + ix);
        let Some(next) = ranges.peek() else {
            return Some(range);
        };
        if at <= line_end.min(next.start.saturating_sub(1)).max(range.end) {
            return Some(range);
        }
    }
    None
}

/// The first byte at or after `from` that is not whitespace or a comment.
fn skip_trivia(sql: &str, mut i: usize) -> Option<usize> {
    while let Some(ch) = sql[i..].chars().next() {
        if ch == ';' || crate::sql::sql_space(ch) {
            i += ch.len_utf8();
        } else if let Some(end) = crate::sql::comment_end(sql, i) {
            i = end;
        } else {
            return Some(i);
        }
    }
    None
}

fn statement_end(sql: &str, mut i: usize) -> usize {
    while i < sql.len() && sql.as_bytes()[i] != b';' {
        i = crate::sql::quoted_or_comment_end(sql, i).unwrap_or(i + 1);
    }
    i
}

const DOT_COMMANDS: &[(&str, &str)] = &[
    (".tables ?PATTERN?", "script.dot.help.tables"),
    (".schema ?PATTERN?", "script.dot.help.schema"),
    (".databases", "script.dot.help.databases"),
    (".help", "script.dot.help.help"),
];

/// The SQL a dot command stands for. `PATTERN` is an `ILIKE` pattern, as in
/// the DuckDB shell: `%` and `_` are wildcards, and a pattern without them
/// matches a name exactly (ignoring case).
pub fn dot_command_sql(command: &str) -> Result<String> {
    let mut words = command.split_whitespace();
    let name = words.next().unwrap_or(".");
    let pattern = words.next();
    if words.next().is_some() {
        return Err(anyhow!(trf("script.dot.too_many_args", &[name])));
    }
    let filter = |column: &str| match pattern {
        Some(p) => format!("WHERE {column} ILIKE {}", crate::sql::literal(p)),
        None => String::new(),
    };
    let no_pattern = |sql: String| {
        if pattern.is_some() {
            Err(anyhow!(trf("script.dot.no_args", &[name])))
        } else {
            Ok(sql)
        }
    };
    match name {
        ".tables" => Ok(format!(
            "SELECT database, schema, name, column_names AS columns
             FROM (SHOW ALL TABLES)
             {}
             ORDER BY database, schema, name",
            filter("name")
        )),
        ".schema" => Ok(format!(
            "SELECT database, schema, name, sql FROM (
                 SELECT database_name AS database, schema_name AS schema,
                        table_name AS name, sql
                 FROM duckdb_tables()
                 UNION ALL
                 SELECT database_name, schema_name, view_name, sql
                 FROM duckdb_views() WHERE NOT internal
             )
             {}
             ORDER BY database, schema, name",
            filter("name")
        )),
        ".databases" => no_pattern(
            "SELECT database_name AS name, path, type, readonly
             FROM duckdb_databases()
             WHERE NOT internal
             ORDER BY database_name"
                .to_string(),
        ),
        ".help" => no_pattern(help_sql()),
        _ => Err(anyhow!(trf(
            "script.dot.unknown",
            &[name, &supported_commands()]
        ))),
    }
}

fn supported_commands() -> String {
    DOT_COMMANDS
        .iter()
        .map(|(usage, _)| usage.split_whitespace().next().unwrap_or(usage))
        .collect::<Vec<_>>()
        .join(" ")
}

fn help_sql() -> String {
    let rows: Vec<String> = DOT_COMMANDS
        .iter()
        .map(|(usage, key)| {
            format!(
                "({}, {})",
                crate::sql::literal(usage),
                crate::sql::literal(tr(key))
            )
        })
        .collect();
    format!(
        "SELECT * FROM (VALUES {}) AS t(command, description)",
        rows.join(", ")
    )
}

/// One piece of a run script, and what came of it: `None` when an earlier
/// piece failed and this one never ran.
pub struct Step {
    pub piece: Piece,
    pub outcome: Option<Result<QueryOutcome>>,
}

/// The database and schema unqualified names resolve against, as `USE` left
/// them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchPath {
    pub database: String,
    pub schema: String,
}

pub struct ScriptOutcome {
    pub steps: Vec<Step>,
    /// Read after the script ran, so a `USE` in it is reflected; `None` when
    /// the connection could not say.
    pub search_path: Option<SearchPath>,
    /// Where it ran, decided by whoever ran it, never filled in afterwards.
    pub execution: crate::compute::execution::Execution,
}

impl ScriptOutcome {
    /// The step a single-result caller reports: the first failure, else the
    /// last step that returned rows, else the last step.
    pub fn primary(&self) -> Option<usize> {
        primary_step(&self.steps)
    }
}

/// See [`ScriptOutcome::primary`].
pub fn primary_step(steps: &[Step]) -> Option<usize> {
    steps
        .iter()
        .position(|s| matches!(s.outcome, Some(Err(_))))
        .or_else(|| {
            steps
                .iter()
                .rposition(|s| matches!(s.outcome, Some(Ok(QueryOutcome::Rows(_)))))
        })
        .or_else(|| steps.len().checked_sub(1))
}

/// Run `script` on the shared connection.
pub fn run(script: &str) -> Result<ScriptOutcome> {
    crate::compute::db::with_connection(|conn| Ok(run_of(conn, script)))
}

/// Run `script` at `place`, on an engine of its own rather than the
/// window's connection: the window's own catalog, attached files and
/// search path stay on this machine and mean nothing there. The script goes
/// as one request, so a target that takes one statement refuses more than
/// one before anything is sent (`Engine::send`). A target that cannot be
/// reached fails the script as a statement that fails there does: as its
/// one step's error.
pub fn run_on(place: &crate::compute::execution::Place, script: &str) -> ScriptOutcome {
    let piece = Piece {
        kind: PieceKind::Sql,
        range: 0..script.len(),
    };
    let (outcome, execution) = match crate::compute::engine::Engine::open_on(place, None, false) {
        Ok(engine) => match engine.run_reported(script) {
            Ok((outcome, execution)) => (Ok(outcome), execution),
            Err(e) => (Err(e), engine.execution()),
        },
        Err(e) => (
            Err(anyhow::anyhow!(e.message().to_string())),
            place.target().execution(),
        ),
    };
    ScriptOutcome {
        steps: vec![Step {
            piece,
            outcome: Some(outcome),
        }],
        search_path: None,
        execution,
    }
}

/// `run`, with relative file paths looked up in `search_path` as well — a
/// notebook's folder, as `query::run_searching` does for a dashboard. The
/// connection is shared, so its own setting is put back before the lock is
/// let go, whatever the script did.
pub fn run_searching(search_path: Option<&str>, script: &str) -> Result<ScriptOutcome> {
    let Some(search_path) = search_path else {
        return run(script);
    };
    crate::compute::db::with_connection(|conn| run_searching_of(conn, search_path, script))
}

pub fn run_searching_of(
    conn: &Connection,
    search_path: &str,
    script: &str,
) -> Result<ScriptOutcome> {
    let guard = crate::compute::query::SearchPathGuard::push(conn, search_path)?;
    let outcome = run_of(conn, script);
    guard.restore()?;
    Ok(outcome)
}

pub fn run_of(conn: &Connection, script: &str) -> ScriptOutcome {
    let mut failed = false;
    let steps = split(script)
        .into_iter()
        .map(|piece| {
            if failed {
                return Step {
                    piece,
                    outcome: None,
                };
            }
            let text = &script[piece.range.clone()];
            let outcome = match piece.kind {
                PieceKind::Sql => crate::compute::query::run_of(conn, text),
                PieceKind::Dot => {
                    dot_command_sql(text).and_then(|sql| crate::compute::query::run_of(conn, &sql))
                }
            };
            failed = outcome.is_err();
            Step {
                piece,
                outcome: Some(outcome),
            }
        })
        .collect();
    ScriptOutcome {
        steps,
        search_path: search_path_of(conn),
        // `conn` is the window's.
        execution: crate::compute::db::target().execution(),
    }
}

/// Where unqualified names resolve on the window's connection; `None` when
/// it cannot be read.
pub fn search_path() -> Option<SearchPath> {
    crate::compute::db::with_connection(|conn| Ok(search_path_of(conn))).unwrap_or(None)
}

/// `USE database` on the window's connection, answering where names resolve
/// after it.
pub fn use_database(database: &str) -> anyhow::Result<Option<SearchPath>> {
    crate::compute::db::with_connection(|conn| {
        conn.execute_batch(&format!("USE {}", crate::sql::ident(database)))?;
        Ok(search_path_of(conn))
    })
}

pub fn search_path_of(conn: &Connection) -> Option<SearchPath> {
    conn.query_row("SELECT current_database(), current_schema()", [], |row| {
        Ok(SearchPath {
            database: row.get(0)?,
            schema: row.get(1)?,
        })
    })
    .ok()
}

/// A one-line label for a piece: its first line, whitespace collapsed,
/// shortened to `max_chars`.
pub fn summary(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        collapsed
    } else {
        let mut short: String = collapsed
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
        short.push('…');
        short
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_script_run_elsewhere_reports_that_run() {
        use crate::compute::execution::{Place, Target};
        let ran = run_on(&Place::Mock, "SELECT * FROM people");
        assert_eq!(ran.steps.len(), 1);
        match ran.steps[0].outcome.as_ref().unwrap() {
            Ok(QueryOutcome::Rows(result)) => assert_eq!(result.row_count(), 2),
            other => panic!("expected rows, got {:?}", other.as_ref().err()),
        }
        assert_eq!(ran.execution.target, Target::Mock);
        let described = ran.execution.describe();
        assert_eq!(described["execution_id"], "mock-1", "{described}");
        assert!(ran.search_path.is_none());

        // A failure there is the step's error, still reported as run there.
        let failed = run_on(&Place::Mock, "SELECT fail");
        assert!(failed.steps[0].outcome.as_ref().unwrap().is_err());
        assert_eq!(failed.execution.target, Target::Mock);

        // Two statements to a target that takes one are refused, whole.
        let two = run_on(&Place::Mock, "SELECT 1; SELECT 2");
        let error = two.steps[0].outcome.as_ref().unwrap().as_ref().unwrap_err();
        assert!(error.to_string().contains("one statement"), "{error}");
        assert_eq!(two.steps[0].piece.range, 0.."SELECT 1; SELECT 2".len());
    }
    use super::{
        dot_command_sql, run_of, run_on, run_searching_of, split, statement_at, summary, PieceKind,
    };
    use crate::compute::query::QueryOutcome;

    /// A notebook's relative paths are found beside it, and the shared
    /// connection's own setting is back once the script is done.
    #[test]
    fn a_searching_run_finds_files_in_the_folder_and_restores_the_setting() {
        let folder =
            std::env::temp_dir().join(format!("ducklocal_nb_search_{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("nb_rows.csv"), "n\n1\n2\n3\n").unwrap();
        let conn = duckdb::Connection::open_in_memory().unwrap();
        let setting = |conn: &duckdb::Connection| -> String {
            conn.query_row("SELECT current_setting('file_search_path')", [], |row| {
                row.get(0)
            })
            .unwrap()
        };
        let before = setting(&conn);
        let outcome = run_searching_of(
            &conn,
            &folder.to_string_lossy(),
            "SELECT count(*) AS n FROM 'nb_rows.csv'",
        )
        .unwrap();
        let Some(Ok(QueryOutcome::Rows(result))) = &outcome.steps[0].outcome else {
            panic!("expected rows");
        };
        assert_eq!(result.rows, [["3"]]);
        assert_eq!(setting(&conn), before);
        std::fs::remove_dir_all(&folder).ok();
    }

    fn texts(script: &str) -> Vec<(PieceKind, &str)> {
        split(script)
            .into_iter()
            .map(|p| (p.kind, &script[p.range]))
            .collect()
    }

    #[test]
    fn statements_split_at_semicolons() {
        assert_eq!(
            texts("ATTACH 'x.db' AS x;\nUSE x;\nSELECT 1"),
            [
                (PieceKind::Sql, "ATTACH 'x.db' AS x"),
                (PieceKind::Sql, "USE x"),
                (PieceKind::Sql, "SELECT 1"),
            ]
        );
    }

    #[test]
    fn a_cursor_picks_the_statement_it_is_in() {
        let script = "-- first\nSELECT 1; -- one\n\n-- second\nSELECT\n  ';'\n;\n.tables\nSELECT 3; SELECT 4;\n\n";
        let at = |needle: &str, past: usize| {
            let at = script.find(needle).unwrap() + past;
            &script[statement_at(script, at).unwrap()]
        };
        assert_eq!(at("-- first", 3), "SELECT 1");
        assert_eq!(at("SELECT 1", 0), "SELECT 1");
        assert_eq!(at("SELECT 1;", 9), "SELECT 1");
        assert_eq!(at("-- one", 6), "SELECT 1");
        // The blank line between, and the comment above, go with what follows.
        assert_eq!(at("\n\n-- second", 1), "SELECT\n  ';'");
        assert_eq!(at("-- second", 4), "SELECT\n  ';'");
        assert_eq!(at("';'", 2), "SELECT\n  ';'");
        assert_eq!(at(".tables", 7), ".tables");
        // Two on one line: each has its own part of it.
        assert_eq!(at("SELECT 3;", 9), "SELECT 3");
        assert_eq!(at("SELECT 4", 0), "SELECT 4");
        assert_eq!(
            &script[statement_at(script, script.len()).unwrap()],
            "SELECT 4"
        );
        assert_eq!(&script[statement_at(script, 10_000).unwrap()], "SELECT 4");
        assert_eq!(statement_at("  -- nothing\n", 3), None);
    }

    #[test]
    fn semicolons_inside_quotes_and_comments_do_not_split() {
        let script = "SELECT 'a;b', \"c;d\" -- e;f\nFROM t; /* g;h */ SELECT $$i;j$$, $x$k;l$x$";
        assert_eq!(
            texts(script),
            [
                (PieceKind::Sql, "SELECT 'a;b', \"c;d\" -- e;f\nFROM t"),
                (PieceKind::Sql, "SELECT $$i;j$$, $x$k;l$x$"),
            ]
        );
        // An escaped quote stays inside its string.
        assert_eq!(texts("SELECT 'it''s; fine'").len(), 1);
    }

    #[test]
    fn duckdb_unicode_spaces_and_dollar_tags_keep_their_statement_boundaries() {
        for space in ['\u{00a0}', '\u{2003}', '\u{200b}', '\u{3000}', '\u{feff}'] {
            let query = format!("sElEcT{space}$数据$a;b$数据$ AS result");
            let script = format!("{space}{query};{space}.tables;\n");
            assert_eq!(
                texts(&script),
                [
                    (PieceKind::Sql, query.as_str()),
                    (PieceKind::Dot, ".tables")
                ]
            );
        }
        // Ogham space and CJK letters can continue an unquoted identifier.
        assert_eq!(texts("SELECT 1 AS 城市$tag$值; SELECT 2").len(), 2);
        assert_eq!(
            texts("SELECT 1 AS a\u{1680};"),
            [(PieceKind::Sql, "SELECT 1 AS a\u{1680}")]
        );
    }

    #[test]
    fn comment_only_pieces_are_dropped() {
        assert_eq!(texts("-- nothing here;\n;;  \n/* nor; here */"), []);
        assert_eq!(
            texts("SELECT 1;\n-- trailing note"),
            [(PieceKind::Sql, "SELECT 1")]
        );
    }

    #[test]
    fn dot_commands_are_lines_of_their_own() {
        assert_eq!(
            texts(".tables\n.schema stat%;\nSELECT 1;"),
            [
                (PieceKind::Dot, ".tables"),
                (PieceKind::Dot, ".schema stat%"),
                (PieceKind::Sql, "SELECT 1"),
            ]
        );
    }

    #[test]
    fn a_parameter_is_not_a_dollar_quote() {
        for sql in [
            "SELECT $1; SELECT 2",
            "SELECT price$usd; SELECT 2",
            "SELECT a$tag$b; SELECT 2",
        ] {
            assert_eq!(texts(sql).len(), 2);
        }
    }

    #[test]
    fn a_script_runs_in_order_and_use_sticks() {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        let outcome = run_of(
            &conn,
            "ATTACH ':memory:' AS other; USE other; CREATE TABLE t AS SELECT 42 AS n; SELECT * FROM t",
        );
        assert_eq!(outcome.steps.len(), 4);
        assert!(outcome
            .steps
            .iter()
            .all(|s| matches!(s.outcome, Some(Ok(_)))));
        let path = outcome.search_path.clone().unwrap();
        assert_eq!(
            (path.database.as_str(), path.schema.as_str()),
            ("other", "main")
        );
        // The rows of the last statement are the ones reported.
        let primary = outcome.primary().unwrap();
        assert_eq!(primary, 3);
        let Some(Ok(QueryOutcome::Rows(result))) = &outcome.steps[primary].outcome else {
            panic!("expected rows");
        };
        assert_eq!(result.rows, [["42"]]);
    }

    #[test]
    fn a_failure_stops_the_script() {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        let outcome = run_of(&conn, "SELECT 1; SELECT * FROM missing; SELECT 3");
        assert!(matches!(outcome.steps[0].outcome, Some(Ok(_))));
        assert!(matches!(outcome.steps[1].outcome, Some(Err(_))));
        assert!(outcome.steps[2].outcome.is_none());
        assert_eq!(outcome.primary(), Some(1));
    }

    #[test]
    fn dot_commands_run() {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE stations(code VARCHAR); CREATE VIEW v AS SELECT 1")
            .unwrap();
        let outcome = run_of(
            &conn,
            ".tables\n.tables stat%\n.schema stations\n.databases\n.help",
        );
        let rows: Vec<usize> = outcome
            .steps
            .iter()
            .map(|s| match &s.outcome {
                Some(Ok(QueryOutcome::Rows(r))) => r.rows.len(),
                other => panic!(
                    "{:?}",
                    other
                        .as_ref()
                        .map(|o| o.as_ref().err().map(|e| e.to_string()))
                ),
            })
            .collect();
        assert_eq!(rows[0], 2, ".tables lists the table and the view");
        assert_eq!(rows[1], 1, "the pattern keeps stations only");
        assert_eq!(rows[2], 1);
        assert!(rows[3] >= 1);
        assert_eq!(rows[4], super::DOT_COMMANDS.len());
    }

    #[test]
    fn unknown_dot_commands_say_what_is_supported() {
        let error = dot_command_sql(".mode box").unwrap_err().to_string();
        assert!(error.contains(".mode"), "{error}");
        assert!(error.contains(".tables"), "{error}");
        // A quote in a pattern cannot break out of the literal.
        assert!(dot_command_sql(".tables x'y").unwrap().contains("'x''y'"));
    }

    #[test]
    fn summaries_are_one_short_line() {
        assert_eq!(summary("SELECT *\n  FROM t", 40), "SELECT * FROM t");
        assert_eq!(summary("SELECT something_long", 8), "SELECT …");
    }
}
