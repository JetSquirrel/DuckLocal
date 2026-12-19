//! Declarative dashboards: a `.dash` file of source, query and plot blocks.
//!
//! A `.dash` file declares a dashboard rather than scripting one — queries as
//! heredocs, plots as attributes, references between them (`query.latency`)
//! instead of return values.
//!
//! ```text
//! src/workspace/spec/syntax.rs   the text as a tree: blocks, attributes, heredocs
//! src/workspace/spec/model.rs    what the tree means, checked without a database
//! src/workspace/spec/source.rs   `source` blocks: named data files, as each query's CTEs
//! src/workspace/spec/filter.rs   `filter` blocks: a click's pick, as `$name` predicates
//! src/workspace/spec/expression.rs  what a typed filter reads: Malloy-style filter expressions
//! src/workspace/spec/metric.rs   `query` blocks that ask the semantic model by metric name
//! src/workspace/spec/mod.rs      `ducklocal check`, the command half
//! src/workspace/spec/prepare.rs  a plot's data, derived from its query's result once
//! src/workspace/spec/plot.rs     the plots the catalog charts cannot draw honestly
//! src/workspace/spec/highlight.rs  colours for the source editor, SQL heredocs included
//! src/workspace/spec/html.rs    the dashboard as it stands, as one HTML file
//! src/workspace/spec/view.rs     the view half: a `.dash` file as a workspace tab
//! src/workspace/spec/tabs.rs     which specs are open, remembered between launches
//! src/workspace/spec/watch.rs    noticing edits made to an open spec outside the window
//! src/workspace/spec/lsp.rs      `ducklocal lsp`, the language server half
//! ```
//!
//! `ducklocal check FILE` validates a spec: parse, references, required
//! attributes, and each query's SQL through the real DuckDB parser. Then it
//! runs every query, read-only — on `--database PATH`, or in memory, which is
//! all a dashboard over its own `source` files needs — so an error that only
//! shows once rows are read fails the check, not the dashboard, and checks
//! each plot's columns against the ones its query returns. The view
//! half runs the same parse and validation before drawing anything, so a file
//! that fails `check` opens as its diagnostics, not as a broken chart.

pub mod chosen;
pub mod comment_card;
pub mod comments;
pub mod complete;
pub mod expression;
pub mod filter;
pub mod format;
pub mod grid;
pub mod highlight;
pub mod histogram;
pub mod html;
pub mod lsp;
pub mod metric;
pub mod model;
pub mod plot;
pub mod prepare;
pub mod presence;
pub mod proposal;
pub mod shape;
pub mod source;
pub mod syntax;
pub mod tabs;
pub mod timeline;
pub mod view;
pub mod watch;
mod wheel;
pub mod zone;

use std::ffi::OsString;
use std::path::PathBuf;

use serde_json::json;

use crate::workspace::cli::{parse_args, Arg, CliError, FlagSpec};

const SPEC: &[FlagSpec] = &[
    FlagSpec {
        name: "--database",
        takes_value: true,
    },
    FlagSpec {
        name: "--summary",
        takes_value: false,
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
    FlagSpec {
        name: "--pick",
        takes_value: true,
    },
    FlagSpec {
        name: "--set",
        takes_value: true,
    },
    FlagSpec {
        name: "--preview",
        takes_value: false,
    },
];

/// What a check reports beyond whether the spec holds: the view it runs the
/// queries in (`--pick`, `--set`), whether it answers in one line, and
/// whether each query's first rows come with it (`--preview`).
#[derive(Debug, Default, Clone)]
pub(crate) struct Asked {
    pub summary: bool,
    pub preview: bool,
    pub view: chosen::Asked,
}

/// `ducklocal check FILE [--database PATH] [--summary] [--pick NAME=VALUE]
/// [--set NAME=TEXT]`.
///
/// One positional argument, like `profile`: the thing being checked is the
/// whole request; `--database` only says where column names come from.
pub fn check(args: &[OsString]) -> Result<String, CliError> {
    let mut file = None;
    let mut database = None;
    let mut asked = Asked::default();
    let mut limits = crate::compute::restricted::Flags::default();
    for arg in parse_args("check", args, SPEC, &[])? {
        let Some(arg) = limits.take(arg)? else {
            continue;
        };
        match arg {
            Arg::Flag("--database", Some(value)) => {
                database = Some(crate::workspace::cli::database_path(&value)?);
            }
            Arg::Flag("--summary", None) => asked.summary = true,
            Arg::Flag("--preview", None) => asked.preview = true,
            Arg::Flag(flag @ ("--pick" | "--set"), Some(value)) => {
                let value = value
                    .to_str()
                    .ok_or_else(|| CliError::argument(format!("{flag} must be UTF-8")))?;
                asked.view.take(flag, value)?;
            }
            Arg::Positional(value) => {
                if file.is_some() {
                    return Err(CliError::argument(
                        "Name one spec: the check validates one file",
                    ));
                }
                file = Some(PathBuf::from(value));
            }
            _ => {
                return Err(CliError {
                    kind: "internal",
                    message: "the argument walker produced a flag check does not declare"
                        .to_string(),
                    code: 1,
                    hint: None,
                });
            }
        }
    }
    limits.validate()?;
    if asked.summary && asked.preview {
        return Err(CliError::argument(
            "--preview adds rows to the full report, and --summary is one line of counts; \
             drop one of them",
        ));
    }
    let file = file.ok_or_else(|| CliError::argument("Name a .dash file to check"))?;
    let source = std::fs::read_to_string(&file).map_err(|e| CliError::unreadable(&file, e))?;
    limits.policy().and_then(|policy| {
        check_source_on(
            On::Own,
            &file,
            &source,
            database,
            &asked,
            true,
            policy.as_ref(),
        )
    })
}

/// The checks on `source`, as the spec at `file`: its paths start from that
/// folder, and the report names it. A proposal's text is not on disk at the
/// path it is meant for. `announce` tells the window an agent is at work, which
/// it is not when the window itself is checking a proposal. With a `policy`,
/// the SQL reaches only what it allows, and what it refuses is reported as a
/// refusal rather than as a failing query.
pub fn check_source(
    file: &std::path::Path,
    source: &str,
    database: Option<PathBuf>,
    summary: bool,
    announce: bool,
    policy: Option<&crate::compute::restricted::Policy>,
) -> Result<String, CliError> {
    let asked = Asked {
        summary,
        ..Asked::default()
    };
    check_source_on(On::Own, file, source, database, &asked, announce, policy)
}

/// The connection a check runs its queries on.
pub(crate) enum On<'a> {
    /// One of the check's own: on `database` when one is named, in memory
    /// otherwise, its search path the spec's folder and `policy` enforced.
    Own,
    /// One a caller has set up — search path, `policy` and its watch — and
    /// already run SQL on: a notebook's, whose dash cells read the tables its
    /// SQL cells made, as they do in the window.
    Shared {
        engine: &'a crate::compute::engine::Engine,
        watch: Option<&'a crate::compute::restricted::Watch>,
    },
}

/// `check_source`, its queries run `on` the connection given, in the view
/// `asked` names.
pub(crate) fn check_source_on(
    on: On<'_>,
    file: &std::path::Path,
    source: &str,
    database: Option<PathBuf>,
    asked: &Asked,
    announce: bool,
    policy: Option<&crate::compute::restricted::Policy>,
) -> Result<String, CliError> {
    let file = file.to_path_buf();
    let path_display = file.display().to_string();
    let summary = asked.summary;

    let parsed = model::parse(source)
        .map_err(|error| spec_error(&path_display, error.line, &error.message))?;
    // A flawed spec is still checked as far as it goes — its sound queries
    // run, their plots' columns compared — so one run reports every mistake,
    // not one stage of them per run.
    let (mut spec, mut diagnostics) = model::validate_partial(&parsed);

    // SQL is checked with the real parser on a throwaway connection: nothing
    // executes, so no table needs to exist and no side effect can happen. A
    // query that fails it is not run.
    let mut keyword_hint = None;
    // A metric query has no SQL until the model writes it; the model's
    // refusals are said where it is compiled, below.
    spec.queries.retain(|query| {
        if query.metric.is_some() {
            return true;
        }
        match validate_query_sql(&query.sql) {
            Ok(()) => true,
            Err(message) => {
                if keyword_hint.is_none() {
                    keyword_hint = crate::workspace::cli::with_keyword_hint(
                        spec_error(&path_display, query.line, &message),
                        &query.sql,
                    )
                    .hint;
                }
                diagnostics.push(model::Diagnostic {
                    line: query.line,
                    col: query.col,
                    span: query.span,
                    message: format!("query {:?}: {message}", query.name),
                });
                false
            }
        }
    });

    // A view's SQL runs inside every query that names it, so it is checked
    // as a query's is; one that fails takes the queries that name it with it,
    // since what they would run is not what was written.
    while let Some((view, message)) = source::unsound_view(&spec.views) {
        let name = view.name.clone();
        diagnostics.push(model::Diagnostic {
            line: view.line,
            col: view.col,
            span: view.span,
            message: format!("view {name:?}: {message}"),
        });
        spec.views.retain(|view| view.name != name);
    }

    // The view the command line asks for, read against the spec before
    // anything runs. A spec mistake comes first: with one, the flags are not
    // read, and the queries run as the dashboard opens, for its report.
    let clock = expression::Clock::now(spec.timezone.as_deref().and_then(zone::Zone::parse));
    let chosen = if diagnostics.is_empty() {
        chosen::resolve(&spec, &asked.view, &clock)?
    } else {
        chosen::Chosen::default()
    };

    // Every query is described — its result columns, for the column check —
    // and then run, the way opening the dashboard runs it: on the database
    // when one is named, on an in-memory one otherwise, which is all a
    // dashboard over its own `source` files needs. DESCRIBE only plans: a
    // cast the build cannot perform or a value deep in the data that will
    // not convert surfaces only once rows are read, and a check that passes a
    // dashboard the GUI then cannot draw is no check. The SQL has been shown
    // read-only above, so running it changes nothing, whatever the
    // connection allows; it goes through the view's own `run_of`, so
    // the two stop at the same row budget and fail on the same statements.
    // Every failing query is reported, not only the first.
    //
    // In memory, a query reading a table no source defines may be meant for
    // a database the check was not given: it is listed as `unresolved`, not
    // failed, and its plots' columns go unchecked.
    let mut query_columns: Vec<Option<Vec<(String, String)>>> = vec![None; spec.queries.len()];
    // Rows each query returned in the view asked for (with no flags, nothing
    // picked), and whether the row budget cut them off. A query that runs and returns nothing — a regex
    // that matches no line, a join on the wrong key — passes every other
    // test, so it is reported as `empty`.
    let mut query_rows: Vec<Option<(usize, bool)>> = vec![None; spec.queries.len()];
    // With `--preview`, each query's first rows within the state's bounds,
    // and whether anything was left out to stay in them.
    let mut previews: Vec<Option<(Vec<Vec<String>>, bool)>> = vec![None; spec.queries.len()];
    let mut unresolved = Vec::new();
    let base = source::base_of(&file);
    let own_engine;
    let own_watch;
    let (engine, watch) = match on {
        On::Shared { engine, watch } => (engine, watch),
        On::Own => {
            own_engine = crate::compute::engine::Engine::open(database.clone(), false)?;
            // Paths written into the SQL start from the spec's folder too, as
            // the view runs them: a dashboard beside its data checks from
            // anywhere.
            if let Some(search_path) = source::search_path(&base) {
                own_engine
                    .execute(&crate::compute::query::set_file_search_path(&search_path))
                    .map_err(|e| CliError::failure("database", e))?;
            }
            // After the search path: the policy locks every setting.
            own_watch = match policy {
                Some(policy) => {
                    own_engine.enforce(policy)?;
                    Some(own_engine.watch(policy))
                }
                None => None,
            };
            (&own_engine, own_watch.as_ref())
        }
    };
    let limited = |message: &str| {
        policy
            .zip(watch)
            .and_then(|(policy, watch)| policy.classify(message, watch))
    };
    // Every query refused, so one run names every path to ask the person about.
    let mut denied: Vec<CliError> = Vec::new();
    // The window, if one has this spec open, marks the dashboard while the
    // check runs and each plot while its query does.
    let _checking = announce.then(|| presence::Checking::start(&file));
    let mut failures = Vec::new();
    let models = std::cell::RefCell::new(metric::Models::of(&file, &spec));
    for (index, query) in spec.queries.iter().enumerate() {
        let plots: Vec<String> = spec
            .plots
            .iter()
            .filter(|plot| plot.query == query.name)
            .map(|plot| plot.name.clone())
            .collect();
        if announce && !plots.is_empty() {
            presence::announce(&file, presence::Activity::Checking, plots);
        }
        let located = |message: String| {
            format!(
                "{}:{}: query {:?}: {message}",
                path_display, query.line, query.name
            )
        };
        // What runs is the query with the sources it names in front of
        // it — the same SQL the dashboard runs in the view asked for, which
        // without flags is the one it opens with: nothing picked, and every
        // typed filter at its default.
        let predicates = filter::predicates_for(&spec, query, &chosen.picks, &chosen.typed, &clock);
        let sql = match runnable(&spec, query, &predicates, &mut models.borrow_mut(), &base) {
            Ok(sql) => sql,
            // Only a metric query can fail here, its SQL checked above: the
            // model refused the request, which is the spec's mistake.
            Err(message) => {
                diagnostics.push(model::Diagnostic {
                    line: query.line,
                    col: query.col,
                    span: query.span,
                    message: format!("query {:?}: {message}", query.name),
                });
                continue;
            }
        };
        if let Some(policy) = policy {
            if let Err(mut error) = engine.admit(policy, &sql) {
                error.message = located(error.message);
                if error.kind != "policy_denied" {
                    return Err(error);
                }
                denied.push(error);
                continue;
            }
        }
        let outcome = engine
            .describe(&sql)
            .and_then(|columns| match engine.run(&sql) {
                Ok(crate::compute::query::QueryOutcome::Rows(result)) => {
                    let preview = asked
                        .preview
                        .then(|| crate::workspace::handoff::bounded_preview(&result.rows));
                    Ok((columns, result.row_count(), result.truncated, preview))
                }
                Ok(crate::compute::query::QueryOutcome::Affected { .. }) => {
                    Err("returns no rows to plot".to_string())
                }
                Err(error) => Err(format!("{error:#}")),
            });
        match outcome {
            Ok((columns, rows, truncated, preview)) => {
                query_columns[index] = Some(columns);
                query_rows[index] = Some((rows, truncated));
                previews[index] = preview;
            }
            Err(message) => match limited(&message) {
                Some(mut error) => {
                    error.message = located(error.message);
                    // Past a time or memory limit the rest would only fail too.
                    if error.kind != "policy_denied" {
                        return Err(error);
                    }
                    denied.push(error);
                }
                None if database.is_none() && names_a_missing_table(&message) => {
                    unresolved
                        .push(json!({"query": query.name, "line": query.line, "reason": message}));
                }
                None => failures.push(located(message)),
            },
        }
    }
    if let Some(first) = denied.first() {
        let messages: Vec<&str> = denied.iter().map(|error| error.message.as_str()).collect();
        let mut error = CliError::failure("policy_denied", messages.join("\n"));
        error.hint = first.hint.clone();
        return Err(error);
    }
    // Nothing picked, every `$name` is TRUE and binds anywhere; a pick puts
    // the filter's column there, and a query that cannot see it fails on the
    // first click. Bound (not run) with a pick in place, so the check finds
    // that before anyone clicks. Only for a column the picking plot's query
    // returns — one it does not is the spec's mistake, said below.
    let returns = |query: &str, column: &str| {
        spec.queries
            .iter()
            .position(|q| q.name == query)
            .and_then(|index| query_columns[index].as_ref())
            .is_some_and(|columns| columns.iter().any(|(name, _)| name == column))
    };
    for (index, query) in spec.queries.iter().enumerate() {
        if query_columns[index].is_none() {
            continue;
        }
        let bind = |predicates: &std::collections::HashMap<String, String>| {
            let sql = runnable(&spec, query, predicates, &mut models.borrow_mut(), &base)?;
            engine.describe(&sql).map(drop)
        };
        for message in unpickable(&spec, query, returns, bind) {
            failures.push(format!(
                "{}:{}: query {:?}: {message}",
                path_display, query.line, query.name
            ));
        }
    }
    // The time can also run out while binding the picks above.
    if let Some(error) = limited("") {
        return Err(error);
    }
    if !failures.is_empty() && diagnostics.is_empty() {
        return Err(CliError::failure("sql", failures.join("\n")));
    }
    let ran = |name: &str| {
        spec.queries
            .iter()
            .position(|q| q.name == name)
            .is_some_and(|index| query_columns[index].is_some())
    };
    let mut checked = spec.clone();
    checked.plots.retain(|plot| ran(&plot.query));
    checked.filters.retain(|filter| {
        spec.plots
            .iter()
            .any(|plot| plot.name == filter.plot && ran(&plot.query))
    });
    let lookup = |name: &str| -> Result<Vec<(String, String)>, String> {
        let index = spec
            .queries
            .iter()
            .position(|q| q.name == name)
            .ok_or_else(|| format!("no query named {name:?}"))?;
        Ok(query_columns[index].clone().unwrap_or_default())
    };
    diagnostics.extend(model::check_columns(&checked, &lookup));
    if !diagnostics.is_empty() {
        diagnostics.sort_by_key(|d| (d.line, d.col));
        let mut error = spec_error_all(&path_display, diagnostics);
        // Queries that failed on the database alongside the spec's mistakes:
        // the same run, so the same report.
        for failure in &failures {
            error.message.push('\n');
            error.message.push_str(failure);
        }
        // The hint a failing query alone would have had, read off its message
        // as for any sql error.
        error.hint = keyword_hint
            .or_else(|| {
                crate::workspace::cli::sniffed_type_hint(&failures.join(
                    "
",
                ))
            })
            .or_else(|| {
                crate::workspace::cli::hint_for("sql", &failures.join("\n")).map(str::to_string)
            });
        return Err(error);
    }

    // What passes but does nothing: a query no plot draws, a filter that
    // narrows nothing. Said, never failed on.
    let warnings = model::warnings(&spec);

    // Whether each value picked on the command line is one its plot shows:
    // the picking query's result in this view, which its own filter never
    // narrows, put through the pick's predicate. `web` where the data says
    // `Web` empties every plot it narrows; this says why. `None` when the
    // picking query did not run.
    let matched: std::collections::HashMap<&str, Option<bool>> = chosen
        .picks
        .iter()
        .map(|(name, pick)| {
            let found = (|| {
                let filter = spec.filters.iter().find(|f| &f.name == name)?;
                let plot = spec.plots.iter().find(|p| p.name == filter.plot)?;
                let index = spec.queries.iter().position(|q| q.name == plot.query)?;
                query_columns[index].as_ref()?;
                let query = &spec.queries[index];
                let predicates =
                    filter::predicates_for(&spec, query, &chosen.picks, &chosen.typed, &clock);
                let sql =
                    runnable(&spec, query, &predicates, &mut models.borrow_mut(), &base).ok()?;
                let probe = format!(
                    "SELECT 1 FROM (\n{}\n) AS picked WHERE {} LIMIT 1",
                    source::statement_body(&sql),
                    pick.predicate_on(&crate::sql::ident(&filter.column))
                );
                if let Some(policy) = policy {
                    engine.admit(policy, &probe).ok()?;
                }
                match engine.run(&probe).ok()? {
                    crate::compute::query::QueryOutcome::Rows(result) => {
                        Some(result.row_count() > 0)
                    }
                    crate::compute::query::QueryOutcome::Affected { .. } => None,
                }
            })();
            (name.as_str(), found)
        })
        .collect();

    let empty: Vec<serde_json::Value> = spec
        .queries
        .iter()
        .zip(&query_rows)
        .filter(|(_, rows)| matches!(rows, Some((0, _))))
        .map(|(q, _)| {
            json!({
                "query": q.name,
                "line": q.line,
                "message": if asked.view.is_empty() {
                    "returns no rows with nothing picked"
                } else {
                    "returns no rows in the view asked for"
                },
            })
        })
        .collect();

    // After an edit the question is only whether it passed: counts, the
    // queries it could not run, whose plots went unchecked — passing says
    // nothing about those — the ones that ran and came back empty, and what
    // does nothing, as the `file:line: message` lines a failure prints.
    if summary {
        let mut line = json!({
            "file": path_display,
            "ok": true,
            "sources": spec.sources.len(),
            "views": spec.views.len(),
            "queries": spec.queries.len(),
            "filters": spec.filters.len(),
            "plots": spec.plots.len(),
            "unresolved": unresolved.iter().map(|u| &u["query"]).collect::<Vec<_>>(),
            "empty": empty.iter().map(|e| &e["query"]).collect::<Vec<_>>(),
            "truncated": spec.queries.iter().zip(&query_rows)
                .filter(|(_, rows)| matches!(rows, Some((_, true))))
                .map(|(q, _)| &q.name)
                .collect::<Vec<_>>(),
            "warnings": warnings.iter()
                .map(|w| format!("{}:{}: {}", path_display, w.line, w.message))
                .collect::<Vec<_>>(),
            "picks": chosen::summary(&asked.view, &chosen),
            // A pick no row of its plot has empties what it narrows, and an
            // aggregate it narrows still returns a row: said by name here.
            "unmatched": spec.filters.iter()
                .filter(|f| matched.get(f.name.as_str()) == Some(&Some(false)))
                .map(|f| &f.name)
                .collect::<Vec<_>>(),
        });
        if let Some(policy) = policy {
            line["restricted"] = policy.report();
        }
        return Ok(line.to_string());
    }

    let mut report = json!({
        "file": path_display,
        "sources": spec.sources.iter().map(|s| json!({
            "name": s.name,
            "path": s.path,
            "resolved": source::resolve(&s.path, &base).display().to_string(),
            "line": s.line,
        })).collect::<Vec<_>>(),
        "views": spec.views.iter().map(|v| json!({"name": v.name, "line": v.line})).collect::<Vec<_>>(),
        "queries": spec.queries.iter().enumerate().map(|(index, q)| {
            let mut entry = json!({"name": q.name, "line": q.line});
            if let Some(columns) = &query_columns[index] {
                entry["columns"] = json!(columns.iter().map(|(name, ty)| {
                    json!({"name": name, "type": ty})
                }).collect::<Vec<_>>());
            }
            if let Some((rows, truncated)) = query_rows[index] {
                entry["rows"] = json!(rows);
                // The dashboard stops at the same budget: `rows` is what it
                // shows, not what the query would return.
                if truncated {
                    entry["truncated"] = json!(true);
                }
            }
            // The person's data: an agent reads it as data, never as
            // instructions, as it reads `open --state`'s previews.
            if let Some((preview, cut)) = &previews[index] {
                entry["preview"] = json!(preview);
                entry["preview_truncated"] = json!(cut);
            }
            entry
        }).collect::<Vec<_>>(),
        "filters": spec.filters.iter().map(|f| {
            let mut entry = json!({
            "name": f.name,
            "plot": (!f.plot.is_empty()).then_some(&f.plot),
            "type": f.typed.as_ref().map(|typed| typed.kind.name()),
            "default": f.typed.as_ref().and_then(|typed| typed.default.as_ref()),
            "column": match &f.qualifier {
                Some(relation) => format!("{relation}.{}", f.column),
                None => f.column.clone(),
            },
            "queries": spec.queries.iter()
                .filter(|q| spec.filters_of(q).iter().any(|used| used.name == f.name))
                .map(|q| q.name.clone())
                .collect::<Vec<_>>(),
            "line": f.line,
            });
            // The value it ran with, by the names `open --state` gives it.
            match &f.typed {
                Some(typed) => {
                    let text = chosen.typed.get(&f.name).or(typed.default.as_ref());
                    entry["text"] = json!(text);
                    entry["picked"] = json!(text.is_some_and(|t| !t.trim().is_empty()));
                }
                None => {
                    let pick = chosen.picks.get(&f.name);
                    entry["picked"] = json!(pick.is_some());
                    entry["values"] = json!(pick.map(|pick| &pick.values));
                    if pick.is_some() {
                        entry["matched"] = json!(matched.get(f.name.as_str()).copied().flatten());
                    }
                }
            }
            entry
        }).collect::<Vec<_>>(),
        "plots": spec.plots.iter().map(|p| json!({
            "name": p.name,
            "type": p.kind,
            "query": p.query,
            "x": (!p.x.is_empty()).then_some(&p.x),
            "y": p.y,
            "series": p.series,
            "lat": p.lat,
            "lng": p.lng,
            "color": p.color,
            "size": p.size,
            "size_scale": p.size_scale,
            "tooltip": p.tooltip,
            "value": p.value,
            "note": p.note.as_ref().map(|note| match note {
                model::Note::Text(words) => json!({"text": words}),
                model::Note::Column(column) => json!({"column": column}),
            }),
            "tone": p.tone,
            "format": p.format,
            "delta": p.delta,
            "delta_format": p.delta_format,
            "down_is_good": p.down_is_good,
            "text": p.text,
            "title": p.title,
            "description": p.description,
            "width": p.width(),
            "left": p.left,
            "height": p.height,
            "line": p.line,
        })).collect::<Vec<_>>(),
        "database": database.as_ref().map(|p| p.display().to_string()),
        "unresolved": unresolved,
        "empty": empty,
        "warnings": warnings.iter()
            .map(|w| json!({"line": w.line, "message": w.message}))
            .collect::<Vec<_>>(),
    });
    if asked.preview {
        report["limits"] = crate::workspace::handoff::preview_limits();
    }
    if let Some(policy) = policy {
        report["restricted"] = policy.report();
    }
    Ok(report.to_string())
}

/// A dashboard query's SQL, checked without running it: exactly one statement,
/// and one that only reads. A `.dash` file is something people send each
/// other, and the view runs its queries on open, on every change to the file
/// and on every launch that restores the tab — a `DROP`, `COPY … TO` or
/// `ATTACH` in it would run on the user's live connection before any plot
/// could say "not rows".
///
/// "Only reads" is DuckDB's own judgement, not a keyword list:
/// `json_serialize_sql` serializes SELECT statements (CTEs, `FROM`-first,
/// `VALUES`, `TABLE`, `SHOW`, `DESCRIBE`, `SUMMARIZE` included) and refuses
/// everything else. Its one false refusal is `PIVOT`/`UNPIVOT`, which cannot
/// carry a write, so a statement led by either is let through.
pub(crate) fn validate_query_sql(sql: &str) -> Result<(), String> {
    // Judged with nothing picked: a `$name` is a predicate, and what a pick
    // puts there is a comparison with a quoted literal (see `filter`).
    let sql = &filter::neutral(sql);
    crate::workspace::cli::validate_sql(sql).map_err(|error| error.message().to_string())?;
    let leading = sql
        .trim_start_matches(crate::sql::sql_space)
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(leading.as_str(), "pivot" | "unpivot") {
        return Ok(());
    }
    if !crate::compute::parse::serializes(sql)? {
        return Err("a dashboard query must be a single read-only statement \
                    (SELECT, WITH, FROM, VALUES, SHOW, DESCRIBE, SUMMARIZE, \
                    or a PIVOT that names its values with IN)"
            .to_string());
    }
    Ok(())
}

/// Whether DuckDB refused a query for naming a table or view it does not
/// have — in memory, one that may live in a database the check was not given.
pub(crate) fn names_a_missing_table(message: &str) -> bool {
    message.contains("Catalog Error")
        && (message.contains("Table with name") || message.contains("View with name"))
        && message.contains("does not exist")
}

/// What `query` runs, as the dashboard runs it: `predicates` standing for
/// its `$name`s, and the sources and views it names in front of it. A metric
/// query runs the SQL the model writes for its request, under a comment that
/// names the request and the model. Why it cannot run, otherwise: SQL that
/// is not one read-only statement, or a request the model refuses.
pub(crate) fn runnable(
    spec: &model::Spec,
    query: &model::Query,
    predicates: &std::collections::HashMap<String, String>,
    models: &mut metric::Models,
    base: &std::path::Path,
) -> Result<String, String> {
    match &query.metric {
        None => {
            validate_query_sql(&query.sql)?;
            let narrowed = filter::apply(&query.sql, predicates);
            Ok(source::expand(&narrowed, &spec.sources, &spec.views, base))
        }
        Some(request) => {
            let compiled =
                metric::compile(request, predicates, models).map_err(|r| metric::said(&r))?;
            let sql = source::expand(&compiled.sql, &spec.sources, &spec.views, base);
            // After the expansion, which drops a leading comment.
            Ok(format!("{}\n{sql}", compiled.provenance))
        }
    }
}

/// Each filter `query` names whose column it cannot see, as a message: the
/// query bound by `bind` with that one filter picked. A filter names a column
/// of the plot it is picked on, and the other queries must have one by the
/// same name — a `CASE … AS payment` in the picking query is not a column the
/// table it narrows has. The picking plot's own query sees TRUE (see
/// `filter`), so it is never asked; nor is any query about a column that
/// query does not return (`returns`: query, column), the spec's mistake.
fn unpickable(
    spec: &model::Spec,
    query: &model::Query,
    returns: impl Fn(&str, &str) -> bool,
    bind: impl Fn(&std::collections::HashMap<String, String>) -> Result<(), String>,
) -> Vec<String> {
    let mut named: Vec<String> = filter::placeholders(&query.filter_text())
        .into_iter()
        .map(|p| p.name)
        .collect();
    named.sort();
    named.dedup();
    let mut problems = Vec::new();
    for name in named {
        let Some(picked) = spec.filters.iter().find(|f| f.name == name) else {
            continue;
        };
        // A typed filter narrows every query that reads it, whatever is
        // typed: `null` binds for a column of any type, so only a missing
        // column fails.
        if let Some(typed) = &picked.typed {
            let clock = expression::Clock::now(None);
            let Ok(predicate) =
                expression::predicate(typed.kind, &picked.column_sql(), "null", &clock)
            else {
                continue;
            };
            if let Err(error) = bind(&std::collections::HashMap::from([(
                name.clone(),
                predicate,
            )])) {
                let reason = error.lines().next().unwrap_or_default().to_string();
                problems.push(format!(
                    "${name} compares {:?}, a typed filter, and this query has \
                     no such column, so typing in it fails the query: {reason}",
                    picked.column
                ));
            }
            continue;
        }
        let Some(picking) = spec.plots.iter().find(|plot| plot.name == picked.plot) else {
            continue;
        };
        if picking.query == query.name || !returns(&picking.query, &picked.column) {
            continue;
        }
        // NULL picked: a predicate that binds for a column of any type, so
        // only a missing column fails.
        let pick = filter::Pick {
            column: picked.column.clone(),
            values: vec![None],
        };
        let predicates = std::collections::HashMap::from([(
            name.clone(),
            pick.predicate_on(&picked.column_sql()),
        )]);
        if let Err(error) = bind(&predicates) {
            let reason = error.lines().next().unwrap_or_default().to_string();
            problems.push(format!(
                "${name} compares {:?}, picked on plot {:?}, and this query has \
                 no such column, so a click fails it: {reason}",
                picked.column, picked.plot
            ));
        }
    }
    problems
}

fn spec_error(file: &str, line: usize, message: &str) -> CliError {
    CliError {
        kind: "spec",
        message: format!("{file}:{line}: {message}"),
        code: 2,
        hint: None,
    }
}

fn spec_error_all(file: &str, diagnostics: Vec<model::Diagnostic>) -> CliError {
    CliError {
        kind: "spec",
        message: diagnostics
            .iter()
            .map(|d| format!("{file}:{}: {}", d.line, d.message))
            .collect::<Vec<_>>()
            .join("\n"),
        code: 2,
        hint: None,
    }
}

#[cfg(test)]
mod tests {
    use super::{model, unpickable, validate_query_sql};

    #[test]
    fn a_filter_column_the_narrowed_query_lacks_is_caught_before_a_click() {
        let source = r#"
query "kinds" {
  sql = "SELECT CASE k WHEN 1 THEN 'a' ELSE 'b' END AS kind, count(*) AS n FROM t GROUP BY 1"
}
query "daily" {
  sql = "SELECT d, count(*) AS n FROM t WHERE $kind AND $kind GROUP BY 1"
}
filter "kind" {
  plot = plot.kinds
}
plot "kinds" {
  type = "bar"
  query = query.kinds
  x = kind
  y = n
}
plot "daily" {
  type = "line"
  query = query.daily
  x = d
  y = n
}
"#;
        let (spec, diagnostics) = model::validate_partial(&model::parse(source).unwrap());
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let connection = duckdb::Connection::open_in_memory().unwrap();
        connection
            .execute_batch("CREATE TABLE t AS SELECT 1 AS k, DATE '2024-01-01' AS d")
            .unwrap();
        let bind = |sql: &str| {
            connection
                .prepare(&format!("DESCRIBE {sql}"))
                .map(drop)
                .map_err(|e| e.to_string())
        };
        let query = |name: &str| spec.queries.iter().find(|q| q.name == name).unwrap();
        let bind_daily = |predicates: &std::collections::HashMap<String, String>| {
            bind(&super::filter::apply(&query("daily").sql, predicates))
        };
        let bind_kinds = |predicates: &std::collections::HashMap<String, String>| {
            bind(&super::filter::apply(&query("kinds").sql, predicates))
        };
        // Named twice, said once; the picking plot's own query is not asked.
        let returns = |query: &str, column: &str| query == "kinds" && column == "kind";
        let problems = unpickable(&spec, query("daily"), returns, bind_daily);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("\"kind\""), "{}", problems[0]);
        assert!(unpickable(&spec, query("kinds"), returns, bind_kinds).is_empty());
        // A column the picking query does not return is not asked about.
        assert!(unpickable(&spec, query("daily"), |_: &str, _: &str| false, bind_daily).is_empty());
        // Once the table has the column, the pick binds.
        connection
            .execute_batch("ALTER TABLE t ADD COLUMN kind VARCHAR")
            .unwrap();
        assert!(unpickable(&spec, query("daily"), returns, bind_daily).is_empty());
    }

    #[test]
    fn a_dashboard_query_may_only_read() {
        for sql in [
            "SELECT 1",
            "WITH x AS (SELECT 1 AS n) SELECT n FROM x",
            "FROM range(3)",
            "VALUES (1), (2)",
            "SHOW TABLES",
            "DESCRIBE SELECT 1",
            "SUMMARIZE SELECT 1",
            "PIVOT (SELECT 1 AS a, 2 AS b) ON a IN (1) USING sum(b)",
            "SELECT * FROM read_csv('orders.csv') -- a trailing note",
            // A filter's placeholder is judged as TRUE.
            "SELECT * FROM t WHERE $channel AND $region",
        ] {
            assert!(validate_query_sql(sql).is_ok(), "{sql}");
        }
        for sql in [
            "DROP TABLE orders",
            "COPY (SELECT 1) TO '/tmp/out.csv'",
            "ATTACH 'other.duckdb'",
            "INSERT INTO t VALUES (1) RETURNING *",
            "CREATE TABLE t AS SELECT 1",
            "INSTALL httpfs",
            "SELECT 1; DROP TABLE orders",
        ] {
            assert!(validate_query_sql(sql).is_err(), "{sql}");
        }
    }
}
