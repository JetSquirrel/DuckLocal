//! `ducklocal metrics`: ask a folder's semantic model by name.
//!
//! The model and its compiler are `crate::context::semantic`. This is the
//! command: it reads the flags, prints the vocabulary or the compiled SQL,
//! and runs a request through the same path as `ducklocal query`,
//! `--restricted` included.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::args::{parse_args, Arg, CliError, FlagSpec, Format};
use crate::context::semantic::compile::{self, Order, Request};
use crate::context::semantic::{ast, model, model_report, vocabulary, Refusal};
use crate::workspace::spec::source::expand_views;

pub(crate) const HELP: &str = "\
Usage: ducklocal metrics [MODEL]
       ducklocal metrics compile [MODEL] --metric NAME [REQUEST]
       ducklocal metrics query [MODEL] --metric NAME [REQUEST] [RUN]

A semantic model's vocabulary, and SQL compiled from it. MODEL is an Apache
Ossie model file, or a folder holding model.ossie.yaml; the default is the
current folder.

`metrics` lists the model's metrics, with whether each can be queried and why
not; its fields, by dataset, with which are time fields; and how the datasets
relate. `compile` writes the one SELECT that answers a request and reads no
data. `query` compiles and runs it the way `ducklocal query` runs SQL.

Request:
  --metric NAME[,NAME]   Metrics to compute; repeatable
  --by REF[,REF]         Break down by dataset.field; dataset.field:GRAIN
                         truncates a time field to second, minute, hour, day,
                         week, month, quarter or year; repeatable
  --where SQL            A condition over dataset.field (filters rows) or
                         metric names (filters groups); repeatable, all apply
  --order-by NAME[:desc] Order by an output column; repeatable. Default: the
                         --by columns, ascending
  --limit N              At most N rows

Run (query only):
  --views FILE.dash      Define the model's sources with this dashboard's
                         source and view blocks
  --database PATH        Existing database file, opened read-only
  --format FORMAT        json (default), md or html
  --restricted, --allow-read PATH, --timeout SECONDS, --memory-limit SIZE
                         As for ducklocal query --restricted

Output: compile prints {sql, columns, base, joins, request, model, compiler,
sql_sha256}; query prints the query result with that under \"semantic\". The
model is identified by its sha256: the same request on the same model and
DuckLocal compiles to the same SQL.

A request the model cannot answer exactly is refused, exit 2, with a kind:
metric_unknown_name, metric_fanout (a dimension on the many side of a
relationship), metric_multi_grain (metrics of different datasets),
metric_ambiguous_path, metric_no_path, metric_window_unsupported,
metric_not_aggregate, metric_filter_refused, metric_bad_grain, model_invalid.
";

impl From<Refusal> for CliError {
    fn from(refusal: Refusal) -> Self {
        CliError {
            kind: refusal.kind,
            message: refusal.message,
            code: if matches!(refusal.kind, "model_not_found" | "internal") {
                1
            } else {
                2
            },
            hint: refusal.hint,
        }
    }
}

const fn flag(name: &'static str, takes_value: bool) -> FlagSpec {
    FlagSpec { name, takes_value }
}

const REQUEST_FLAGS: &[FlagSpec] = &[
    flag("--metric", true),
    flag("--by", true),
    flag("--where", true),
    flag("--order-by", true),
    flag("--limit", true),
];

const QUERY_FLAGS: &[FlagSpec] = &[
    flag("--metric", true),
    flag("--by", true),
    flag("--where", true),
    flag("--order-by", true),
    flag("--limit", true),
    flag("--views", true),
    flag("--database", true),
    flag("--format", true),
    flag("--restricted", false),
    flag("--allow-read", true),
    flag("--timeout", true),
    flag("--memory-limit", true),
];

pub(crate) fn run(args: &[OsString]) -> Result<String, CliError> {
    let sub = args.first().and_then(|a| a.to_str());
    let rest = || &args[1..];
    if matches!(sub, Some("compile" | "query")) && rest().iter().any(|a| a == "--help") {
        return Ok(HELP.to_string());
    }
    match sub {
        Some("compile") => compile_command(rest()),
        Some("query") => query_command(rest()),
        _ => vocabulary_command(args),
    }
}

/// A comma-separated, repeatable flag's values.
fn list(value: &OsString, into: &mut Vec<String>) {
    into.extend(
        value
            .to_string_lossy()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    );
}

/// The model, and whether the flag was a request flag `take` used.
fn request_flag(arg: &Arg, request: &mut Request) -> Result<bool, CliError> {
    match arg {
        Arg::Flag("--metric", Some(value)) => list(value, &mut request.metrics),
        Arg::Flag("--by", Some(value)) => list(value, &mut request.by),
        Arg::Flag("--where", Some(value)) => request.filters.push(
            value
                .to_str()
                .ok_or_else(|| CliError::argument("--where must be UTF-8"))?
                .to_string(),
        ),
        Arg::Flag("--order-by", Some(value)) => {
            let mut names = Vec::new();
            list(value, &mut names);
            for name in names {
                let (name, descending) = match name.rsplit_once(':') {
                    Some((name, dir)) if dir.eq_ignore_ascii_case("desc") => (name, true),
                    Some((name, dir)) if dir.eq_ignore_ascii_case("asc") => (name, false),
                    _ => (name.as_str(), false),
                };
                request.order_by.push(Order {
                    name: name.to_string(),
                    descending,
                });
            }
        }
        Arg::Flag("--limit", Some(value)) => {
            request.limit = Some(crate::args::row_limit(value)? as u64);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn model_path(model: &mut Option<PathBuf>, value: &OsString) -> Result<(), CliError> {
    if model.is_some() {
        return Err(CliError::argument("Name one model"));
    }
    *model = Some(PathBuf::from(value));
    Ok(())
}

fn unexpected(command: &str) -> CliError {
    CliError::failure(
        "internal",
        format!("the argument walker produced a flag metrics {command} does not declare"),
    )
}

/// Open the parser and load the model.
fn load(path: Option<&Path>) -> Result<(ast::Sql, model::Model), CliError> {
    let sql = ast::Sql::open().map_err(|e| CliError::failure("database", e))?;
    let path = model::locate(path);
    let model = model::load(&path, &sql)?;
    Ok((sql, model))
}

fn vocabulary_command(args: &[OsString]) -> Result<String, CliError> {
    let mut path = None;
    for arg in parse_args("metrics", args, &[], &[])? {
        match arg {
            Arg::Positional(value) => model_path(&mut path, &value)?,
            _ => return Err(unexpected("")),
        }
    }
    let (sql, model) = load(path.as_deref())?;
    Ok(vocabulary(&model, &sql).to_string())
}

/// A compiled request, as `compile` prints it and `query` reports it.
fn compiled_report(
    model: &model::Model,
    sql: &ast::Sql,
    request: &Request,
    compiled: &compile::Compiled,
) -> Value {
    json!({
        "sql": compiled.sql,
        "columns": compiled.columns,
        "base": compiled.base,
        "joins": compiled.joins,
        "request": request,
        "model": model_report(model),
        "compiler": {
            "name": "ducklocal",
            "version": env!("CARGO_PKG_VERSION"),
            "duckdb": sql.version(),
        },
        "sql_sha256": format!("{:x}", Sha256::digest(compiled.sql.as_bytes())),
    })
}

fn compile_command(args: &[OsString]) -> Result<String, CliError> {
    let mut path = None;
    let mut request = Request::default();
    for arg in parse_args("metrics compile", args, REQUEST_FLAGS, &[])? {
        if request_flag(&arg, &mut request)? {
            continue;
        }
        match arg {
            Arg::Positional(value) => model_path(&mut path, &value)?,
            _ => return Err(unexpected("compile")),
        }
    }
    let (sql, model) = load(path.as_deref())?;
    let compiled = compile::compile(&model, &sql, &request)?;
    Ok(compiled_report(&model, &sql, &request, &compiled).to_string())
}

fn query_command(args: &[OsString]) -> Result<String, CliError> {
    let mut path = None;
    let mut request = Request::default();
    let mut views = None;
    let mut database = None;
    let mut format = Format::Json;
    let mut limits = crate::compute::restricted::Flags::default();
    for arg in parse_args("metrics query", args, QUERY_FLAGS, &[])? {
        if request_flag(&arg, &mut request)? {
            continue;
        }
        let Some(arg) = limits.take(arg)? else {
            continue;
        };
        match arg {
            Arg::Positional(value) => model_path(&mut path, &value)?,
            Arg::Flag("--views", Some(value)) => views = Some(PathBuf::from(value)),
            Arg::Flag("--database", Some(value)) => {
                database = Some(crate::args::database_path(&value)?);
            }
            Arg::Flag("--format", Some(value)) => format = Format::parse(&value)?,
            _ => return Err(unexpected("query")),
        }
    }
    limits.validate()?;
    let (sql, model) = load(path.as_deref())?;
    let compiled = compile::compile(&model, &sql, &request)?;
    let report = compiled_report(&model, &sql, &request, &compiled);
    drop(sql);
    let text = match &views {
        Some(file) => with_views(&compiled.sql, file)?,
        None => compiled.sql.clone(),
    };
    let rows = request
        .limit
        .map(|n| n as usize)
        .unwrap_or(1000)
        .min(crate::compute::query::MAX_ROWS);
    let (result, policy) = crate::workspace::cli::execute(
        &text,
        &crate::compute::execution::Place::Local,
        database,
        false,
        rows,
        &limits,
    )?;
    crate::workspace::cli::write_result(
        result,
        policy.as_ref(),
        format,
        &text,
        Some(("semantic", report)),
    )
}

/// `sql` with the source and view blocks of the dashboard at `file` in front
/// of it, as the dashboard's own queries get them.
fn with_views(sql: &str, file: &Path) -> Result<String, CliError> {
    // A file that is not there is an I/O failure; one that does not read as
    // a dashboard is the argument's.
    std::fs::metadata(file)
        .map_err(|e| CliError::failure("io", format!("{}: {e}", file.display())))?;
    expand_views(sql, file).map_err(CliError::argument)
}
