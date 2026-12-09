use std::collections::HashMap;
use std::ffi::{CStr, CString, OsString};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::ptr;
use std::sync::{LazyLock, Mutex};

use duckdb::{ffi, AccessMode, Connection};
use serde_json::json;

pub(crate) const HELP: &str = "\
DuckLocal — local data workspace and headless SQL

Usage:
  ducklocal [PATH ...]          Open the GUI on files, folders or globs
  ducklocal query [OPTIONS]     Run one SQL statement, print JSON
  ducklocal schema [PATH ...]   Relations and columns; --stats per column
  ducklocal open [OPTIONS]      Show work in the window; --state reads it back
  ducklocal check FILE          Validate a .dash dashboard spec
  ducklocal notebook run FILE   Run a .sql notebook's cells; `cells` lists them
  ducklocal metrics [MODEL]     A semantic model's metrics; compile or query them
  ducklocal comments FILE       Read and answer review comments on a dashboard
  ducklocal propose FILE        Suggest a dashboard change for the person to review
  ducklocal project check [DIR] Check a portable analysis folder and what it needs
  ducklocal session show [FILE] Read back how an analysis got where it did
  ducklocal presence FILE       Show the person which plots you are working on
  ducklocal --version

Run `ducklocal <command> --help` for its options.
A GUI path named like a command must be written with ./ (e.g. ./query).
";

pub(crate) const QUERY_HELP: &str = "\
Usage: ducklocal query (--sql SQL | --sql-file FILE) [OPTIONS]

Run one SQL statement and print the result as JSON.

Options:
  --sql SQL          SQL text
  --sql-file FILE    UTF-8 SQL file; - reads stdin
  --database PATH    Existing database file, opened read-only
  --read-write       Allow writes (requires --database)
  --limit N          Maximum rows, default 1000
  --format FORMAT    json (default); md, a Markdown table for reading; or
                     html, a self-contained page that sorts and filters,
                     to save (> result.html), send or publish
  --restricted       Run one SELECT that can reach nothing else (see below)
  --allow-read PATH  With --restricted: a file or folder it may read; repeatable
  --timeout SECONDS  With --restricted: stop after this long, default 60
  --memory-limit SIZE
                     With --restricted: such as 512MB, default 2GB

Output: {columns, rows, row_count, truncated, total_rows, total_rows_exact,
elapsed_ms}, at most 2,000,000 cells. Past the limit, rows are counted up to
100,000 more; beyond that total_rows is a lower bound and total_rows_exact is
false. Column types are Arrow names. Errors are JSON on stderr; exit 2 for
arguments, 1 for SQL or I/O. Read-only is not a sandbox: COPY can write files.

--restricted is for SQL you did not write yourself. DuckDB refuses every file
outside --allow-read, every URL, every extension and any change of settings,
and only one SELECT runs, so nothing is written. Exit 1 with kind policy_denied
for what it refuses, timeout or resource_limit for the limits; the output adds
{restricted}, the limits it ran under. It binds the SQL, not the command line,
and is no operating-system sandbox: see docs/agent-security.md.
";

pub(crate) const PROFILE_HELP: &str = "\
Usage: ducklocal profile TARGET [--database PATH]

Deprecated: the same as `ducklocal schema TARGET --stats`.

Exact per-column statistics as JSON: type, nulls, distinct, min and max, plus
median and decimals for numbers and day coverage for dates.

TARGET is a csv/tsv/parquet/json file, a workbook (its first sheet), or, with
--database, a table or view name.
";

pub(crate) const CHECK_HELP: &str = "\
Usage: ducklocal check FILE [--database PATH] [--summary]
                            [--restricted [--allow-read PATH]... [--timeout SECONDS]
                             [--memory-limit SIZE]]

Validate a .dash dashboard spec: parse it, resolve its references, check
each query with DuckDB's parser, then run every query read-only and check
plot columns against the results. Queries run on --database PATH when given,
in memory otherwise; in memory, a query that reads a table no source defines
is listed under \"unresolved\" instead of failing. Relative file paths, in
source blocks and in the SQL alike, start from the spec's folder.

On success the output describes every source, view, query, filter and plot;
each query that ran has its rows (with nothing picked), and truncated: true
when the dashboard's row budget cut it off. \"empty\" lists the queries that
ran and returned no rows: not a failure, but usually a pattern or join that
matched nothing. --summary prints one line instead: {file, ok, sources,
views, queries, filters, plots, unresolved, empty}, with unresolved the names
of the queries not run and empty those that returned no rows. Failures print the
same either way.

Exit 2 for spec mistakes, 1 for database or I/O failures.

--restricted is for a dashboard you did not write. Its SQL then runs under the
limits `query --restricted` sets, and nothing is readable but what --allow-read
names: not even the dashboard's own folder, unless you name it. Paths in the
SQL still start from the spec's folder. Every query must be one SELECT, so a
top-level PIVOT is refused. --timeout (default 60) covers the whole check.
Exit 1 with kind policy_denied, listing each query refused, or timeout or
resource_limit; the output adds {restricted}, the limits it ran under. It binds
the SQL, not the command line, and is no operating-system sandbox: see
docs/agent-security.md.

For editors, `ducklocal lsp [--database PATH]` serves the same diagnostics,
with completion, hover and go-to-definition, over stdio.
";

pub(crate) const LSP_HELP: &str = "\
Usage: ducklocal lsp [--database PATH]

Language server for .dash files over stdio, for editors to spawn: the
diagnostics `check` reports, completion, hover and go-to-definition. With
--database, each query's SQL is also checked by DuckDB's parser.
";

#[derive(Debug)]
pub(crate) struct CliError {
    pub(crate) kind: &'static str,
    pub(crate) message: String,
    pub(crate) code: i32,
    /// What to do about it, when that is known: the next command to run or
    /// the flag to add. An agent reading the error acts on this line rather
    /// than guessing from DuckDB's message; `dispatch` fills it in from
    /// [`hint_for`] when the error site did not.
    pub(crate) hint: Option<String>,
}

impl CliError {
    pub(crate) fn message(&self) -> &str {
        &self.message
    }

    pub(crate) fn argument(message: impl Into<String>) -> Self {
        Self {
            kind: "argument",
            message: message.into(),
            code: 2,
            hint: None,
        }
    }

    pub(crate) fn failure(kind: &'static str, error: impl std::fmt::Display) -> Self {
        Self {
            kind,
            message: error.to_string(),
            code: 1,
            hint: None,
        }
    }

    pub(crate) fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
}

/// The next step for a CSV the reader typed from its first rows and then
/// could not read: a column of numbers in which `NA` first appears past the
/// sample. The message names the value; a short word is a missing-value
/// marker to read as NULL, anything else needs every row sampled.
pub(crate) fn sniffed_type_hint(message: &str) -> Option<String> {
    if !message.contains("auto-detected from the CSV file") {
        return None;
    }
    let value = message
        .split_once("Could not convert string \"")
        .and_then(|(_, rest)| rest.split_once("\" to '"))
        .map(|(value, _)| value)?;
    // The reader's settings name the file, as it was given.
    let file = message
        .lines()
        .find_map(|line| line.trim().strip_prefix("file = "))
        .map(crate::sql::literal)
        .unwrap_or_else(|| "'PATH'".to_string());
    let short = !value.is_empty() && value.chars().count() <= 6 && !value.contains('\'');
    Some(if short {
        format!(
            "The reader typed the column from its first rows, then met \"{value}\": read \
             it as missing with read_csv({file}, nullstr = '{value}'), or type from every \
             row with sample_size = -1"
        )
    } else {
        format!(
            "The reader typed the column from its first rows only: read_csv({file}, \
             sample_size = -1) types it from every row"
        )
    })
}

/// The next step for an error whose site gave none, read off its message.
///
/// DuckDB's messages say what went wrong; these say what to run next, in this
/// CLI's own terms — which flag, which command. Only the mistakes an agent
/// actually makes are here, and each hint is a thing to do, never a restating
/// of the message.
pub(crate) fn hint_for(kind: &str, message: &str) -> Option<&'static str> {
    let has = |needle: &str| message.contains(needle);
    if kind == "sql" || kind == "database" {
        if has("read-only mode") || has("read-only database") {
            return Some("File databases open read-only; add --read-write to allow writes");
        }
        if has("Table with name") && has("does not exist") {
            return Some(
                "List what exists with `ducklocal schema` (with --database PATH for a database \
                 file); read a data file by quoting its path: FROM 'data.csv'",
            );
        }
        if has("Referenced column") || has("Candidate bindings") {
            return Some(
                "See a relation's columns with `ducklocal schema PATH` or DESCRIBE; double-quote \
                 names with spaces or capitals",
            );
        }
        if has("No files found") {
            return Some(
                "Relative paths resolve against the current directory, and in a .dash against \
                 the spec's folder; check the name, or use an absolute path",
            );
        }
        // DuckDB 2.0 refuses the 1.x lambda arrow, and its message offers a
        // SET that cannot help here: each call is its own connection, and a
        // .dash query is one SELECT. The rewrite is the way through.
        if has("Deprecated lambda arrow") {
            return Some(
                "Rewrite the lambda for DuckDB 2.0: `x -> x * 2` becomes `lambda x: x * 2`, \
                 `(x, i) -> …` becomes `lambda x, i: …`; a SET lambda_syntax does not carry \
                 over to the next call, and a .dash query cannot run one",
            );
        }
        // Nothing here retries: whether to try again is the person's to say.
        if has("Could not establish connection")
            || has("Unable to connect")
            || has("Connection refused")
            || has("Connection reset")
            || has("Failed to connect")
            || has("Could not resolve")
        {
            return Some(
                "The remote source did not answer: check the address and the network. An attached \
                 server needs DETACH and ATTACH again once it is back; neither is done for you",
            );
        }
        if has("HTTP") && (has("403") || has("401")) {
            return Some(
                "The remote source refused these credentials: ask the person to check the key, \
                 region and bucket in DuckLocal. Never put a key in SQL or on the command line",
            );
        }
        if has("Could not convert") || has("Conversion Error") {
            return Some(
                "TRY_CAST(expr AS type) turns values that do not convert into NULL; \
                 `ducklocal schema PATH --stats` shows what the column holds",
            );
        }
    }
    if kind == "argument" && has("Expected exactly one SQL statement") {
        return Some(
            "Run one statement per call: chain steps with WITH … AS (…), or make separate calls",
        );
    }
    None
}

/// `error` with a hint added when it is a syntax error a keyword caused by
/// standing as a column alias without `AS` — `SELECT count(*) minutes`. Those
/// are names time-series SQL reaches for, and DuckDB's message gives no
/// reason; for `at` it does not even say where.
pub(crate) fn with_keyword_hint(error: CliError, sql: &str) -> CliError {
    if error.hint.is_some() {
        return error;
    }
    match keyword_alias(sql, &error.message) {
        Some(word) => error.with_hint(format!(
            "\"{word}\" is a SQL keyword, so as a column alias it needs AS: write AS {word}, \
             or quote it as \"{word}\""
        )),
        None => error,
    }
}

static DUCKDB_KEYWORDS: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    let mut map = HashMap::new();
    let Ok(config) = crate::db::config().and_then(|c| c.with("threads", "1")) else {
        return map;
    };
    let Ok(conn) = Connection::open_in_memory_with_flags(config) else {
        return map;
    };
    if let Ok(mut stmt) =
        conn.prepare("SELECT keyword_name, keyword_category FROM duckdb_keywords()")
    {
        if let Ok(rows) = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        }) {
            for (name, category) in rows.flatten() {
                map.insert(name, category);
            }
        }
    }
    map
});

pub(crate) fn is_reserved_keyword(name: &str) -> bool {
    DUCKDB_KEYWORDS.is_empty()
        || DUCKDB_KEYWORDS
            .get(&name.to_ascii_lowercase())
            .is_some_and(|category| category == "reserved")
}

/// The keyword a parser error in `sql` most likely trips over as a bare
/// alias: the token the message points at, else the word just before where
/// the parser stopped (`SELECT 1 at, 2` stops at the comma, `SELECT 1 at` at
/// the end).
///
/// Only a keyword DuckDB does not reserve counts — a reserved one where a
/// clause is missing (`SELECT * FROM`) fails the same way, and an alias is the
/// wrong fix for it — and only right after the end of an expression: a
/// literal, a closing bracket or quote, or a name that is not a keyword.
fn keyword_alias(sql: &str, message: &str) -> Option<String> {
    if !message.contains("Parser Error: syntax error") {
        return None;
    }
    let category = |word: &str| {
        DUCKDB_KEYWORDS
            .get(&word.to_ascii_lowercase())
            .map(String::as_str)
    };
    // The word at `start` as an alias left without its AS.
    let bare_alias = |start: usize, word: &str| -> bool {
        if !matches!(
            category(word),
            Some("unreserved" | "column_name" | "type_function")
        ) {
            return false;
        }
        let before = sql[..start].trim_end();
        match before.chars().last() {
            Some(')' | '\'' | '"' | ']') => true,
            Some(c) if c.is_ascii_digit() => true,
            Some(c) if c.is_alphabetic() || c == '_' => category(word_before(before)).is_none(),
            _ => false,
        }
    };
    // Where the parser stopped: the token it names, or the end of input.
    let stopped = match crate::query::error_byte_range(sql, message) {
        Some(range) => {
            // The underlined span runs to the next space, so `before;`
            // carries its semicolon: the word is what leads it.
            let rest = &sql[range.start..];
            let token = &rest[..rest
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(rest.len())];
            if is_word(token) && bare_alias(range.start, token) {
                return Some(token.to_string());
            }
            range.start
        }
        None if message.contains("at end of input") => {
            sql.trim_end().trim_end_matches(';').trim_end().len()
        }
        None => return None,
    };
    let before = sql[..stopped].trim_end();
    let word = word_before(before);
    (is_word(word) && bare_alias(before.len() - word.len(), word)).then(|| word.to_string())
}

/// The identifier-shaped word `text` ends with, or `""`.
fn word_before(text: &str) -> &str {
    let start = text
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_alphanumeric() || *c == '_')
        .last()
        .map_or(text.len(), |(ix, _)| ix);
    &text[start..]
}

fn is_word(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// The known flag an unknown one was most likely meant to be: one or two
/// edits away, or the same name with a different number of dashes.
fn closest_flag<'a>(text: &str, spec: &'a [FlagSpec]) -> Option<&'a str> {
    let bare = text.trim_start_matches('-');
    spec.iter()
        .map(|flag| {
            (
                flag.name,
                edit_distance(bare, flag.name.trim_start_matches('-')),
            )
        })
        .filter(|(_, distance)| *distance <= 2)
        .min_by_key(|(_, distance)| *distance)
        .map(|(name, _)| name)
}

/// Edit distance over chars, with two neighbours swapped counting as one edit
/// (`nmae` for `name`), the slip typing makes most; names here are short.
pub(crate) fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    // Three rows: two back for a swap, one back for the rest.
    let mut before: Vec<usize> = vec![0; b.len() + 1];
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut row = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            row[j] = (previous[j - 1] + cost)
                .min(previous[j] + 1)
                .min(row[j - 1] + 1);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                row[j] = row[j].min(before[j - 2] + 1);
            }
        }
        before = std::mem::replace(&mut previous, row);
    }
    previous[b.len()]
}

/// One flag a command accepts: its name and whether it takes a value.
pub(crate) struct FlagSpec {
    pub name: &'static str,
    pub takes_value: bool,
}

/// A walked argument: a recognized flag with its value, or a positional the
/// command interprets itself.
pub(crate) enum Arg {
    Flag(&'static str, Option<OsString>),
    Positional(OsString),
}

/// Walk `args` against `spec` with the checks every command shares —
/// unknown, duplicate, and missing-value errors worded for `command`.
///
/// A value is missing when the next argument is absent, empty, exactly one of
/// the known flags or `--help`, or — unless the flag is in `dash_value_ok`
/// (`--sql`, whose text may legitimately start with dashes) — starts with
/// `--`. Anything not starting with `--` is a positional for the command to
/// handle itself.
pub(crate) fn parse_args(
    command: &str,
    args: &[OsString],
    spec: &[FlagSpec],
    dash_value_ok: &[&str],
) -> Result<Vec<Arg>, CliError> {
    let mut parsed = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let text = arg
            .to_str()
            .ok_or_else(|| CliError::argument("Option names must be UTF-8"))?;
        if !text.starts_with("--") {
            parsed.push(Arg::Positional(arg.clone()));
            continue;
        }
        let Some(flag) = spec.iter().find(|flag| flag.name == text) else {
            let error = CliError::argument(format!("Unknown {command} option: {text}"));
            return Err(match closest_flag(text, spec) {
                Some(name) => error.with_hint(format!("Did you mean {name}?")),
                None => error.with_hint(format!("See ducklocal {command} --help")),
            });
        };
        if !seen.insert(flag.name) && !REPEATABLE.contains(&flag.name) {
            return Err(CliError::argument(format!(
                "Duplicate option: {}",
                flag.name
            )));
        }
        if !flag.takes_value {
            parsed.push(Arg::Flag(flag.name, None));
            continue;
        }
        let value = args
            .next()
            .filter(|value| !value.is_empty())
            .filter(|value| {
                let text = value.to_str();
                text != Some("--help") && !spec.iter().any(|flag| Some(flag.name) == text)
            })
            .filter(|value| {
                dash_value_ok.contains(&flag.name) || !value.to_string_lossy().starts_with("--")
            })
            .ok_or_else(|| CliError::argument(format!("Missing value for {}", flag.name)))?;
        parsed.push(Arg::Flag(flag.name, Some(value.clone())));
    }
    Ok(parsed)
}

/// The path half of `--database`: `:memory:` is the default, not a value.
pub(crate) fn database_path(value: &OsString) -> Result<PathBuf, CliError> {
    if value == ":memory:" {
        return Err(CliError::argument(
            "Omit --database for an in-memory database",
        ));
    }
    Ok(PathBuf::from(value))
}

#[derive(Debug)]
struct Options {
    sql: Option<String>,
    sql_file: Option<PathBuf>,
    database: Option<PathBuf>,
    read_write: bool,
    limit: usize,
    format: Format,
    limits: crate::restricted::Flags,
}

/// How a result is written to stdout.
///
/// `Json` is the contract a caller parses; `Markdown` is the same result
/// rendered to be read — by a person, or by an agent writing it into a
/// document. `Html` is a page to open, send or publish. The values are the
/// same values; only the framing differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Json,
    Markdown,
    Html,
}

impl Format {
    pub(crate) fn parse(value: &OsString) -> Result<Self, CliError> {
        match value.to_string_lossy().to_ascii_lowercase().as_str() {
            "json" => Ok(Format::Json),
            "md" | "markdown" => Ok(Format::Markdown),
            "html" => Ok(Format::Html),
            _ => Err(CliError::argument(format!(
                "--format must be json, md or html; got {:?}",
                value.to_string_lossy()
            ))),
        }
    }
}

/// `--limit N`: a whole number of rows, 1 or more.
pub(crate) fn row_limit(value: &OsString) -> Result<usize, CliError> {
    let text = value.to_str().unwrap_or("");
    text.parse()
        .ok()
        .filter(|n| *n > 0)
        .filter(|_| text.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| {
            CliError::argument(format!(
                "--limit must be a whole number of rows, 1 or more; got {text:?}"
            ))
        })
}

const QUERY_SPEC: &[FlagSpec] = &[
    FlagSpec {
        name: "--sql",
        takes_value: true,
    },
    FlagSpec {
        name: "--sql-file",
        takes_value: true,
    },
    FlagSpec {
        name: "--database",
        takes_value: true,
    },
    FlagSpec {
        name: "--read-write",
        takes_value: false,
    },
    FlagSpec {
        name: "--limit",
        takes_value: true,
    },
    FlagSpec {
        name: "--format",
        takes_value: true,
    },
    FlagSpec {
        name: "--restricted",
        takes_value: false,
    },
    FlagSpec {
        name: "--allow-read",
        takes_value: true,
    },
    FlagSpec {
        name: "--timeout",
        takes_value: true,
    },
    FlagSpec {
        name: "--memory-limit",
        takes_value: true,
    },
];

/// The flags that may be given more than once.
const REPEATABLE: &[&str] = &["--allow-read", "--metric", "--by", "--where", "--order-by"];

const PROFILE_SPEC: &[FlagSpec] = &[FlagSpec {
    name: "--database",
    takes_value: true,
}];

fn parse(args: &[OsString]) -> Result<Options, CliError> {
    let mut options = Options {
        sql: None,
        sql_file: None,
        database: None,
        read_write: false,
        limit: 1000,
        format: Format::Json,
        limits: Default::default(),
    };
    for arg in parse_args("query", args, QUERY_SPEC, &["--sql"])? {
        let Some(arg) = options.limits.take(arg)? else {
            continue;
        };
        match arg {
            Arg::Flag("--sql", Some(value)) => {
                options.sql = Some(
                    value
                        .to_str()
                        .ok_or_else(|| CliError::argument("SQL must be UTF-8"))?
                        .to_string(),
                );
            }
            Arg::Flag("--sql-file", Some(value)) => options.sql_file = Some(value.into()),
            Arg::Flag("--database", Some(value)) => {
                options.database = Some(database_path(&value)?);
            }
            Arg::Flag("--read-write", None) => options.read_write = true,
            Arg::Flag("--format", Some(value)) => options.format = Format::parse(&value)?,
            Arg::Flag("--limit", Some(value)) => options.limit = row_limit(&value)?,
            Arg::Positional(value) => {
                return Err(CliError::argument(format!(
                    "Unknown query option: {}",
                    value.to_string_lossy()
                )));
            }
            _ => {
                return Err(CliError::failure(
                    "internal",
                    "the argument walker produced a flag query does not declare",
                ));
            }
        }
    }
    if options.sql.is_some() == options.sql_file.is_some() {
        return Err(CliError::argument(
            "Provide exactly one of --sql and --sql-file",
        ));
    }
    if options.read_write && options.database.is_none() {
        return Err(CliError::argument("--read-write requires --database"));
    }
    if options.limits.restricted && options.read_write {
        return Err(
            CliError::argument("--restricted only reads; it cannot take --read-write")
                .with_hint("Writing needs the person's approval to run without --restricted"),
        );
    }
    options.limits.validate()?;
    Ok(options)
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
pub(crate) fn validate_sql(sql: &str) -> Result<(), CliError> {
    let sql =
        CString::new(sql).map_err(|_| CliError::argument("SQL must not contain NUL bytes"))?;
    let guard = SQL_PARSER.lock().unwrap_or_else(|e| e.into_inner());
    let session = match guard.as_ref() {
        Ok(session) => session,
        Err(message) => return Err(CliError::failure("database", *message)),
    };
    unsafe {
        let mut raw = ptr::null_mut();
        let count = ffi::duckdb_extract_statements(session.conn.0, sql.as_ptr(), &mut raw);
        let extracted = ExtractedStatements(raw);
        if extracted.0.is_null() {
            return Err(CliError::failure("sql", "Cannot parse the SQL"));
        }
        let error = ffi::duckdb_extract_statements_error(extracted.0);
        if !error.is_null() && !CStr::from_ptr(error).to_bytes().is_empty() {
            return Err(CliError::failure(
                "sql",
                CStr::from_ptr(error).to_string_lossy(),
            ));
        }
        if count != 1 {
            return Err(CliError::argument(format!(
                "Expected exactly one SQL statement; found {count}"
            )));
        }
    }
    Ok(())
}

#[hotpath::measure]
fn query(args: &[OsString]) -> Result<String, CliError> {
    let options = parse(args)?;
    let sql = match options.sql {
        Some(sql) => sql,
        None => {
            let Some(path) = options.sql_file.as_ref() else {
                return Err(CliError::failure(
                    "internal",
                    "argument parsing accepted neither --sql nor --sql-file",
                ));
            };
            if path.as_os_str() == "-" {
                let mut sql = String::new();
                std::io::stdin()
                    .read_to_string(&mut sql)
                    .map_err(|e| CliError::failure("io", e))?;
                sql
            } else {
                std::fs::read_to_string(path).map_err(|e| CliError::failure("io", e))?
            }
        }
    };
    let (result, policy) = execute(
        &sql,
        options.database,
        options.read_write,
        options.limit,
        &options.limits,
    )?;
    write_result(result, policy.as_ref(), options.format, &sql, None)
}

/// Run one statement the way `query` does — checked, restricted when asked,
/// recorded in the session — for every command that runs SQL it was given or
/// made.
pub(crate) fn execute(
    sql: &str,
    database: Option<PathBuf>,
    read_write: bool,
    limit: usize,
    limits: &crate::restricted::Flags,
) -> Result<(crate::query::CliResult, Option<crate::restricted::Policy>), CliError> {
    // Whatever stops it from here is worth a line in a session: a refusal, or
    // a failure, is as much a part of how the work went as a result.
    let run = || -> Result<_, CliError> {
        validate_sql(sql).map_err(|e| with_keyword_hint(e, sql))?;
        let policy = limits.policy()?;
        let conn = open(database.clone(), read_write)?;
        let watch = match &policy {
            Some(policy) => {
                policy.enforce(&conn)?;
                policy.admit(&conn, sql)?;
                Some(policy.watch(&conn))
            }
            None => None,
        };
        let result = crate::query::run_cli_of(&conn, sql, limit).map_err(|e| {
            let message = e.to_string();
            match (&policy, &watch) {
                (Some(policy), Some(watch)) => policy.classify(&message, watch),
                _ => None,
            }
            .unwrap_or_else(|| with_keyword_hint(CliError::failure("sql", message), sql))
        })?;
        Ok((result, policy))
    };
    let outcome = run();
    crate::session::record_query(
        sql,
        database.as_deref(),
        limits.restricted,
        outcome.as_ref().map(|(result, _)| result),
    );
    outcome
}

/// A result as `format` writes it. JSON carries the limits it ran under, and
/// `extra` as one more key, when given.
pub(crate) fn write_result(
    result: crate::query::CliResult,
    policy: Option<&crate::restricted::Policy>,
    format: Format,
    sql: &str,
    extra: Option<(&str, serde_json::Value)>,
) -> Result<String, CliError> {
    if format == Format::Json && (policy.is_some() || extra.is_some()) {
        let mut output =
            serde_json::to_value(&result).map_err(|e| CliError::failure("output", e))?;
        if let Some(policy) = policy {
            output["restricted"] = policy.report();
        }
        if let Some((key, value)) = extra {
            output[key] = value;
        }
        return Ok(output.to_string());
    }
    let output = match format {
        // Trailing newline is not part of the document; `dispatch` adds the
        // one line ending every output gets.
        Format::Markdown => Ok(crate::query::format_markdown(&result)
            .trim_end()
            .to_string()),
        Format::Html => Ok(crate::html_page::format_html(&result, sql)),
        Format::Json => {
            hotpath::measure_block!("cli::serialize_json", serde_json::to_string(&result))
                .map_err(|e| CliError::failure("output", e))
        }
    };
    // The process exits right after printing. Freeing up to 2M cells one by
    // one, each an object for a DECIMAL, DATE or TIMESTAMP, took as long as
    // building them; the OS reclaims the memory at exit for free.
    std::mem::forget(result);
    output
}

/// The connection every subcommand runs on: its own, never the GUI's, from
/// the shared [`crate::db::config`] (no extension auto-installation), with a
/// file database read-only unless the caller asked for writes.
#[hotpath::measure]
pub(crate) fn open(database: Option<PathBuf>, read_write: bool) -> Result<Connection, CliError> {
    let config = crate::db::config().map_err(|e| CliError::failure("database", e))?;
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
                crate::storage::explain_error(
                    &path.to_string_lossy(),
                    e,
                    crate::i18n::Language::En,
                ),
            )
        })?;
        crate::db::preload_extensions(&conn);
        return Ok(conn);
    }
    let conn = Connection::open_in_memory_with_flags(config)
        .map_err(|e| CliError::failure("database", e))?;
    crate::db::preload_extensions(&conn);
    Ok(conn)
}

/// `ducklocal profile TARGET [--database PATH]`: the deprecated spelling of
/// `schema TARGET --stats`, kept so released scripts keep working.
///
/// One positional argument, because the thing being profiled is the whole
/// request; `--database` only says where to look for a name.
fn profile(args: &[OsString]) -> Result<String, CliError> {
    let (target, rest) = args
        .split_first()
        .ok_or_else(|| CliError::argument("Name a data file, a table or a view to profile"))?;
    let target = target
        .to_str()
        .ok_or_else(|| CliError::argument("TARGET must be UTF-8"))?;
    if target.starts_with("--") {
        return Err(CliError::argument(
            "The first profile argument is the target, not an option",
        ));
    }
    let mut database = None;
    for arg in parse_args("profile", rest, PROFILE_SPEC, &[])? {
        match arg {
            Arg::Flag("--database", Some(value)) => database = Some(database_path(&value)?),
            Arg::Positional(value) => {
                return Err(CliError::argument(format!(
                    "Unknown profile option: {}",
                    value.to_string_lossy()
                )));
            }
            _ => {
                return Err(CliError::failure(
                    "internal",
                    "the argument walker produced a flag profile does not declare",
                ));
            }
        }
    }
    profile_target(target, database, None, None)
}

/// Exact per-column statistics of one relation: a data file, a workbook's
/// first sheet, or — with a database — a table or view name. `only` names the
/// columns to profile, when not all of them.
pub(crate) fn profile_target(
    target: &str,
    database: Option<PathBuf>,
    only: Option<&[String]>,
    catalog_relation: Option<&str>,
) -> Result<String, CliError> {
    let conn = open(database, false)?;
    // A target that names nothing is a mistake in the arguments, and reporting
    // it as a SQL failure would send a caller looking at their data instead of
    // at their command line — it is still an argument error even though
    // resolution now needs the connection: a workbook has no table function,
    // so its first sheet is imported into the connection to be profiled.
    let relation = match catalog_relation {
        Some(from) => from.to_owned(),
        None => crate::profile::relation_of(&conn, target)
            .map_err(|e| CliError::argument(e.to_string()))?,
    };
    let all = crate::profile::describe(&conn, &relation)
        .map_err(|error| CliError::failure("sql", error))?;
    let (columns, of) = match only {
        None => (all, None),
        Some(wanted) => {
            let mut picked = Vec::with_capacity(wanted.len());
            for name in wanted {
                let found = all.iter().find(|(column, _)| column == name).or_else(|| {
                    all.iter()
                        .find(|(column, _)| column.eq_ignore_ascii_case(name))
                });
                let Some(found) = found else {
                    let error = CliError::argument(format!("{target} has no column {name:?}"));
                    let wanted = name.to_lowercase();
                    let closest = all
                        .iter()
                        .map(|(column, _)| (edit_distance(&wanted, &column.to_lowercase()), column))
                        .filter(|(distance, _)| {
                            *distance <= 2 && *distance * 2 < wanted.chars().count()
                        })
                        .min_by_key(|(distance, _)| *distance);
                    return Err(match closest {
                        Some((_, column)) => error.with_hint(format!("Did you mean {column:?}?")),
                        None => error.with_hint(format!(
                            "Run ducklocal schema {target} to list its columns"
                        )),
                    });
                };
                if !picked.contains(found) {
                    picked.push(found.clone());
                }
            }
            let of = all.len();
            (picked, Some(of))
        }
    };
    let profile = crate::profile::run(&conn, target, &relation, &columns, of).map_err(|error| {
        let failure = CliError::failure("sql", &error);
        // Exact distinct counts and medians hold state in proportion to the
        // values they see. Batching bounds that for typical columns; a relation
        // whose columns are each huge (long text, millions of distinct values)
        // can still exceed the limit, and the way out is fewer columns at once.
        if error.to_string().contains("Out of Memory") {
            failure.with_hint(
                "Profile fewer columns at once: add --columns NAME,NAME to the same command",
            )
        } else {
            failure
        }
    })?;
    serde_json::to_string(&profile).map_err(|e| CliError::failure("output", e))
}

pub fn dispatch(args: &[OsString]) -> Option<i32> {
    let first = args.first()?.to_str()?;
    if !matches!(
        first,
        "query"
            | "schema"
            | "profile"
            | "open"
            | "check"
            | "metrics"
            | "comments"
            | "propose"
            | "project"
            | "session"
            | "presence"
            | "notebook"
            | "lsp"
            | "--help"
            | "--version"
    ) && !first.starts_with("--")
    {
        return None;
    }
    #[cfg(windows)]
    crate::windows::attach_cli_console();
    // The CLI speaks English whatever the window does; shared code that
    // words its messages in the UI's language (`sources`' file problems)
    // reads this process's language, which is never persisted from here.
    crate::i18n::set_current(crate::i18n::Language::En);

    // The language server's stdio is a frame stream, not a document: it
    // handles its own output and exit code, so it never reaches the writeln
    // path below.
    if first == "lsp"
        && args.get(1).map(|arg| arg.as_os_str()) != Some(std::ffi::OsStr::new("--help"))
    {
        return Some(crate::spec::lsp::main(&args[1..]));
    }
    // A command whose output is a report keeps it on stdout when part of the
    // work failed, and says so with the exit code instead of an error.
    let mut exit_code = 0;
    let result = match (first, args.len()) {
        ("--help", 1) => Ok(HELP.to_string()),
        ("notebook", 2) if args[1] == "--help" => Ok(crate::notebook::cli::HELP.to_string()),
        ("notebook", 3) if args[2] == "--help" => Ok(crate::notebook::cli::HELP.to_string()),
        ("notebook", _) => crate::notebook::cli::run(&args[1..]).map(|(output, code)| {
            exit_code = code;
            output
        }),
        ("--version", 1) => Ok(format!("ducklocal {}", env!("CARGO_PKG_VERSION"))),
        ("query", 2) if args[1] == "--help" => Ok(QUERY_HELP.to_string()),
        ("query", _) => query(&args[1..]),
        ("schema", 2) if args[1] == "--help" => Ok(crate::schema_cli::SCHEMA_HELP.to_string()),
        ("schema", _) => crate::schema_cli::run(&args[1..]),
        ("profile", 2) if args[1] == "--help" => Ok(PROFILE_HELP.to_string()),
        ("profile", _) => profile(&args[1..]),
        ("open", 2) if args[1] == "--help" => Ok(crate::remote::OPEN_HELP.to_string()),
        ("open", _) => crate::remote::open(&args[1..]),
        ("check", 2) if args[1] == "--help" => Ok(CHECK_HELP.to_string()),
        ("check", _) => crate::spec::check(&args[1..]),
        ("metrics", 2) if args[1] == "--help" => Ok(crate::semantic::HELP.to_string()),
        ("metrics", _) => crate::semantic::run(&args[1..]),
        ("comments", 2) if args[1] == "--help" => {
            Ok(crate::spec::comments::COMMENTS_HELP.to_string())
        }
        ("comments", _) => crate::spec::comments::run(&args[1..]),
        ("propose", 2) if args[1] == "--help" => {
            Ok(crate::spec::proposal::PROPOSE_HELP.to_string())
        }
        ("propose", _) => crate::spec::proposal::run(&args[1..]),
        ("project", 2) if args[1] == "--help" => Ok(crate::project::HELP.to_string()),
        ("project", _) => crate::project::run(&args[1..]),
        ("session", 2) if args[1] == "--help" => Ok(crate::session::HELP.to_string()),
        ("session", _) => crate::session::run(&args[1..]),
        ("presence", 2) if args[1] == "--help" => Ok(crate::spec::presence::HELP.to_string()),
        ("presence", _) => crate::spec::presence::run(&args[1..]),
        ("lsp", 2) if args[1] == "--help" => Ok(LSP_HELP.to_string()),
        _ => Err(CliError::argument(
            "Unknown or extra arguments; use ducklocal --help",
        )),
    };
    let result = result.and_then(|output| {
        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "{output}")
            .and_then(|_| stdout.flush())
            .map_err(|e| CliError::failure("io", e))
    });
    Some(match result {
        Ok(()) => exit_code,
        Err(error) => {
            let hint = error
                .hint
                .clone()
                .or_else(|| sniffed_type_hint(&error.message))
                .or_else(|| hint_for(error.kind, &error.message).map(str::to_string));
            let mut body = json!({"kind": error.kind, "message": error.message});
            if let Some(hint) = hint {
                body["hint"] = json!(hint);
            }
            let _ = writeln!(std::io::stderr().lock(), "{}", json!({"error": body}));
            error.code
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_failure_says_what_to_do_and_a_refusal_differs() {
        for message in [
            "IO Error: Could not establish connection to host",
            "IO Error: Unable to connect to URL \"https://example.com/x.csv\"",
            "IO Error: Connection refused",
        ] {
            let hint = hint_for("sql", message).unwrap();
            assert!(hint.contains("DETACH"), "{message}: {hint}");
        }
        let hint = hint_for("sql", "HTTP Error: HTTP GET error on 's3://b/x' (HTTP 403)").unwrap();
        assert!(hint.contains("credentials"), "{hint}");
        assert!(hint.contains("Never put a key"), "{hint}");
        // Not everything mentioning a number is a refusal.
        assert_eq!(hint_for("sql", "Binder Error: column 403 not found"), None);
    }

    #[test]
    fn a_misspelled_flag_is_matched_to_the_one_meant() {
        assert_eq!(closest_flag("--limt", QUERY_SPEC), Some("--limit"));
        assert_eq!(closest_flag("-sql", QUERY_SPEC), Some("--sql"));
        assert_eq!(closest_flag("--databse", QUERY_SPEC), Some("--database"));
        assert_eq!(closest_flag("--everything", QUERY_SPEC), None);
        assert_eq!(edit_distance("kitten", "sitting"), 3);
        assert_eq!(edit_distance("nmae", "name"), 1);
        assert_eq!(edit_distance("", "abc"), 3);
        assert_eq!(edit_distance("abc", ""), 3);
        assert_eq!(closest_flag("--lmiit", QUERY_SPEC), Some("--limit"));
    }

    /// The keyword a parser error trips over, from the error the SQL really
    /// produces.
    fn alias_in(sql: &str) -> Option<String> {
        let message = match validate_sql(sql) {
            Err(error) => error.message,
            Ok(()) => {
                let conn = Connection::open_in_memory().unwrap();
                match conn.prepare(sql) {
                    Err(error) => error.to_string(),
                    Ok(_) => return None,
                }
            }
        };
        keyword_alias(sql, &message)
    }

    #[test]
    fn a_keyword_left_as_a_bare_alias_is_named() {
        for (sql, word) in [
            ("SELECT 1 minutes", "minutes"),
            ("SELECT count(*) minutes FROM range(3)", "minutes"),
            ("SELECT x year FROM (SELECT 1 x)", "year"),
            // The parser points at `at` itself at the end, and past it at a
            // `;` or `,`.
            ("SELECT 1 at", "at"),
            ("SELECT 1 at;", "at"),
            ("SELECT 1 at, 2 b", "at"),
        ] {
            assert_eq!(alias_in(sql).as_deref(), Some(word), "{sql}");
        }
        // DuckDB 2.0 takes these as bare aliases, so there is nothing to hint.
        for sql in [
            "SELECT 1 sample",
            "SELECT round(2.5) before;",
            "SELECT 'a' time",
        ] {
            assert!(validate_sql(sql).is_ok(), "{sql}");
            assert!(
                Connection::open_in_memory().unwrap().prepare(sql).is_ok(),
                "{sql}"
            );
        }
    }

    #[test]
    fn other_syntax_errors_get_no_alias_hint() {
        for sql in [
            // A reserved word where a clause is missing.
            "SELECT * FROM",
            "SELECT 1 FROM range(2) ORDER BY",
            "SELECT FROM WHERE",
            // Two keywords in a row: not an expression then its alias.
            "SELECT 1 FROM range(2) ORDER BY 1 NULLS FIRST LAST",
            "SELECT (1",
        ] {
            assert_eq!(alias_in(sql), None, "{sql}");
        }
        // Not a syntax error at all.
        assert_eq!(
            keyword_alias(
                "SELECT minutes",
                "Binder Error: Referenced column \"minutes\" not found"
            ),
            None
        );
        // A hint the site already gave is kept.
        let error = CliError::failure("sql", "Parser Error: syntax error at end of input")
            .with_hint("mine");
        assert_eq!(
            with_keyword_hint(error, "SELECT 1 at").hint.as_deref(),
            Some("mine")
        );
    }

    #[test]
    fn hints_follow_the_message_and_the_kind() {
        let read_only = "Invalid Input Error: Cannot execute statement of type \"DROP\" on database \"w\" which is attached in read-only mode!";
        assert!(hint_for("sql", read_only).unwrap().contains("--read-write"));
        assert!(
            hint_for("sql", "Catalog Error: Table with name x does not exist!")
                .unwrap()
                .contains("ducklocal schema")
        );
        // DuckDB's own wording, cut to the lines the hint reads.
        let sniffed = [
            "Conversion Error: CSV Error on Line: 24108",
            "Error when converting column \"p\". Could not convert string \"NA\" to 'DOUBLE'",
            "This type was auto-detected from the CSV file.",
            "  file = data/play.csv",
            "  delimiter = ,",
        ]
        .join("\n");
        let sniffed = sniffed.as_str();
        let hint = sniffed_type_hint(sniffed).unwrap();
        assert!(
            hint.contains("read_csv('data/play.csv', nullstr = 'NA')"),
            "{hint}"
        );
        let long = sniffed.replace("\"NA\"", "\"twenty-one\"");
        assert!(sniffed_type_hint(&long)
            .unwrap()
            .contains("sample_size = -1"));
        assert!(
            sniffed_type_hint("Conversion Error: Could not convert string \"x\" to 'INT'")
                .is_none()
        );
        let arrow = "Binder Error: Deprecated lambda arrow (->) detected. Please transition to the new lambda syntax, i.e.., lambda x, i: x + i, before DuckDB's next release.";
        assert!(hint_for("sql", arrow).unwrap().contains("lambda x: x * 2"));
        let two = "Expected exactly one SQL statement; found 2";
        assert!(hint_for("argument", two).unwrap().contains("WITH"));
        // A kind the hint is not about gets none.
        assert!(hint_for("io", "Table with name x does not exist").is_none());
        assert!(hint_for("sql", "Parser Error: syntax error at or near \"x\"").is_none());
    }
}
