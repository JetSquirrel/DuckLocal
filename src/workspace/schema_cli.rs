//! `ducklocal schema`: what there is to query, sized for a prompt.
//!
//! An agent about to write SQL needs the relations and their columns, and
//! learning them one `DESCRIBE` at a time costs a call per table. This answers
//! in one: data files (PATHs — files, folders and globs, expanded the way the
//! GUI expands a drop) and, with a database, its tables and views. A glob is
//! one relation, as a dashboard `source` reads it, when its files share a
//! reader; a folder is its files.
//!
//! A small catalog comes back whole. A large one would drown the prompt it is
//! meant for, so past [`FULL_RELATIONS`] relations or [`FULL_COLUMNS`] columns
//! only the [`SUMMARY_FULL`] largest keep their columns; the rest are listed
//! by name, kind, rows and column count, and the output says how to ask for
//! one of them whole (`--table`) or for everything (`--full`).
//!
//! `--stats` goes one level deeper on one relation: exact per-column
//! statistics (nulls, distinct, min/max, median, decimals, day coverage) —
//! what decides a chart's axis before one is drawn. It is `profile.rs`'s
//! report; `ducklocal profile` remains as its deprecated spelling.
//!
//! Every relation carries `from`: the SQL that reads it, ready to paste after
//! `FROM`. Row counts are what is cheap to know — a table's estimate, a
//! Parquet footer's count — and `null` where knowing would mean a scan.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::workspace::cli::{parse_args, Arg, CliError, FlagSpec};

pub(crate) const SCHEMA_HELP: &str = "\
Usage: ducklocal schema [PATH ...] [--database PATH] [--table NAME]
                        [--full|--stats [--columns NAMES] [--correlations]]

What there is to query, as JSON sized for a prompt: data files (PATHs are
files, folders or globs) and, with --database, a database's tables and views.
A glob is one relation (kind \"glob\", with its file count) when its files
are all one format, as a .dash source reads it; a folder lists its files.
A small catalog lists every relation with its columns; a large one gives the
columns of the largest few, and name, kind, rows and column count for the rest.

Options:
  --database PATH    Existing database file, opened read-only
  --table NAME       One relation, whole: a table, a view, or a PATH's name
  --full             Every relation with its columns, however many
  --stats            Exact per-column statistics of one relation: the only one
                     named, or --table NAME. Type, nulls, distinct, min and
                     max, plus median and decimals for numbers, day
                     coverage for dates, and the word (null_marker) a text
                     column of numbers uses for missing, such as NA. A
                     workbook's first sheet is used.
  --columns NAMES    With --stats: only these columns, comma-separated. A wide
                     relation is profiled whole in batches; this is for when
                     only some columns matter, or one batch is too big
  --correlations     With --stats: which numeric columns move together, as
                     Pearson's r, the 20 strongest pairs first. At most 32
                     numeric columns; name them with --columns

Output: {detail, relations: [{name, kind, from, rows, column_count, columns?}],
without_columns, files_truncated?, hint?}. PATHs give at most 256 files;
files_truncated says when more were left out (not said with --stats). `from` is the SQL that reads the relation. `rows` is
an estimate for tables, exact for Parquet, and null where it would need a scan.
With --stats: {target, row_count, column_count? (with --columns),
columns: [{name, type, nulls, distinct, ...}], correlations?: {pairs,
strongest: [{columns: [a, b], r, rows}]}}. A file whose records sit in
one list, such as {\"Records\": [...]}, carries a hint with the SQL that reads
them as rows.
";

const SPEC: &[FlagSpec] = &[
    FlagSpec {
        name: "--database",
        takes_value: true,
    },
    FlagSpec {
        name: "--table",
        takes_value: true,
    },
    FlagSpec {
        name: "--full",
        takes_value: false,
    },
    FlagSpec {
        name: "--stats",
        takes_value: false,
    },
    FlagSpec {
        name: "--columns",
        takes_value: true,
    },
    FlagSpec {
        name: "--correlations",
        takes_value: false,
    },
];

/// A catalog up to this many relations comes back whole.
const FULL_RELATIONS: usize = 12;
/// …and up to this many columns across them.
const FULL_COLUMNS: usize = 400;
/// How many relations keep their columns in a summary.
const SUMMARY_FULL: usize = 5;

/// One queryable thing, before the output decides how much of it to show.
struct Relation {
    name: String,
    kind: &'static str,
    from: String,
    path: Option<String>,
    /// Each catalog identifier quoted separately for the profile SQL.
    catalog_relation: Option<String>,
    rows: Option<i64>,
    columns: Vec<(String, String)>,
    /// Why its columns could not be read: the file is there but DuckDB could
    /// not describe it.
    error: Option<String>,
    /// A workbook's sheets, which have no table function to read them by.
    sheets: Option<Vec<String>>,
    /// How many files a glob matched.
    files: Option<usize>,
}

#[hotpath::measure]
pub(crate) fn run(args: &[OsString]) -> Result<String, CliError> {
    let mut paths = Vec::new();
    let mut database = None;
    let mut table = None;
    let mut full = false;
    let mut stats = false;
    let mut correlations = false;
    let mut only: Option<Vec<String>> = None;
    for arg in parse_args("schema", args, SPEC, &[])? {
        match arg {
            Arg::Flag("--database", Some(value)) => {
                database = Some(crate::workspace::cli::database_path(&value)?);
            }
            Arg::Flag("--table", Some(value)) => {
                table = Some(
                    value
                        .into_string()
                        .map_err(|_| CliError::argument("--table must be UTF-8"))?,
                );
            }
            Arg::Flag("--full", None) => full = true,
            Arg::Flag("--stats", None) => stats = true,
            Arg::Flag("--correlations", None) => correlations = true,
            Arg::Flag("--columns", Some(value)) => {
                let value = value
                    .into_string()
                    .map_err(|_| CliError::argument("--columns must be UTF-8"))?;
                let names: Vec<String> = value
                    .split(',')
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_string)
                    .collect();
                if names.is_empty() {
                    return Err(CliError::argument("--columns names no columns"));
                }
                only = Some(names);
            }
            Arg::Positional(value) => paths.push(value.to_string_lossy().into_owned()),
            _ => {
                return Err(CliError::failure(
                    "internal",
                    "the argument walker produced a flag schema does not declare",
                ))
            }
        }
    }

    // PATHs resolve as the GUI resolves them, database files included: a
    // `.duckdb` named as a PATH is the same request as --database.
    let sources = crate::storage::sources::resolve(&paths);
    if !sources.problems.is_empty() {
        return Err(CliError::argument(sources.problems.join("\n")));
    }
    if let Some(named) = sources.database {
        if database.is_some() {
            return Err(CliError::argument(
                "Name one database: a PATH that is a database and --database are both given",
            ));
        }
        database = Some(PathBuf::from(named));
    }
    if paths.is_empty() && database.is_none() {
        return Err(
            CliError::argument("Name data files, folders or globs, or --database PATH").with_hint(
                "e.g. ducklocal schema ./data/  or  ducklocal schema --database warehouse.duckdb",
            ),
        );
    }

    if stats && full {
        return Err(CliError::argument(
            "--stats and --full are two answers; ask for one",
        ));
    }
    if only.is_some() && !stats {
        return Err(
            CliError::argument("--columns picks the columns --stats profiles")
                .with_hint("Add --stats, or use --table NAME for one relation's columns"),
        );
    }

    if correlations && !stats {
        return Err(CliError::argument("--correlations goes with --stats").with_hint("Add --stats"));
    }

    let engine = crate::compute::engine::Engine::open(database.clone(), false)?;
    // Canonical, as the files are: on Windows a shell's `E:\proj` and the
    // disk's `E:\Proj` are one folder, and only matching spellings strip.
    let cwd = std::env::current_dir().unwrap_or_default();
    let cwd = crate::storage::sources::canonical_file_path(&cwd.to_string_lossy())
        .map(PathBuf::from)
        .unwrap_or(cwd);
    // A glob over files of one format reads as one relation; its files are
    // not listed again on their own.
    let mut relations = Vec::new();
    let mut in_a_glob = std::collections::HashSet::new();
    for path in &paths {
        let expanded = crate::storage::files::expand_tilde(path);
        if !crate::storage::sources::is_pattern(&expanded) {
            continue;
        }
        let files = crate::storage::sources::resolve(std::slice::from_ref(path)).files;
        if let Some(relation) = glob_relation(&engine, &expanded, &files, &cwd) {
            relations.push(relation);
            in_a_glob.extend(files);
        }
    }
    relations.extend(
        sources
            .files
            .iter()
            .filter(|file| !in_a_glob.contains(*file))
            .map(|file| file_relation(&engine, file, &cwd)),
    );
    if database.is_some() {
        relations.extend(database_relations(&engine)?);
    }

    if let Some(wanted) = table {
        let index = match relations.iter().position(|r| names_match(r, &wanted)) {
            Some(index) => Some(index),
            None => by_file_stem(&relations, &wanted)?,
        };
        let Some(index) = index else {
            let error = CliError::argument(format!("No relation named {wanted:?}"));
            let hint = match closest_name(&relations, &wanted) {
                Some(name) => format!("Did you mean {name:?}?"),
                None => "Run the same command without --table to list the names".to_string(),
            };
            // The one asked for may be among the files left out.
            return Err(error.with_hint(match files_left_out(sources.truncated) {
                Some(left_out) => format!("{left_out}. {hint}"),
                None => hint,
            }));
        };
        let found = relations.swap_remove(index);
        if stats {
            drop(engine);
            return profile(&found, database, only.as_deref(), correlations);
        }
        let mut output = json!({
            "detail": "full",
            "relations": [entry(&found, true)],
            "without_columns": 0,
        });
        if let Some(left_out) = files_left_out(sources.truncated) {
            output["files_truncated"] = json!(true);
            output["hint"] = json!(left_out);
        }
        return Ok(output.to_string());
    }

    if stats {
        let [only_relation] = relations.as_slice() else {
            return Err(CliError::argument(format!(
                "--stats profiles one relation; these arguments name {}",
                relations.len()
            ))
            .with_hint({
                // The names to pick from, enough of them to pick by.
                const SHOWN: usize = 8;
                let mut names: Vec<&str> = relations
                    .iter()
                    .take(SHOWN)
                    .map(|r| r.name.as_str())
                    .collect();
                if relations.len() > SHOWN {
                    names.push("…");
                }
                format!("Add --table NAME to pick one: {}", names.join(", "))
            }));
        };
        drop(engine);
        return profile(only_relation, database, only.as_deref(), correlations);
    }

    let total_columns: usize = relations.iter().map(|r| r.columns.len()).sum();
    let whole = full || (relations.len() <= FULL_RELATIONS && total_columns <= FULL_COLUMNS);
    let keep = if whole {
        vec![true; relations.len()]
    } else {
        largest(&relations, SUMMARY_FULL)
    };
    let without_columns = keep.iter().filter(|kept| !**kept).count();
    let mut output = json!({
        "detail": if whole { "full" } else { "summary" },
        "relations": relations
            .iter()
            .zip(&keep)
            .map(|(relation, kept)| entry(relation, *kept))
            .collect::<Vec<_>>(),
        "without_columns": without_columns,
    });
    let mut hints = Vec::new();
    if let Some(left_out) = files_left_out(sources.truncated) {
        // Said in the output: a folder cut off here otherwise reads as whole.
        output["files_truncated"] = json!(true);
        hints.push(left_out);
    }
    if !whole {
        hints.push(format!(
            "{without_columns} relations are listed without columns; \
             add --table NAME for one of them, or --full for all"
        ));
    }
    if !hints.is_empty() {
        output["hint"] = json!(hints.join(". "));
    }
    Ok(output.to_string())
}

/// What to say when the PATHs held more files than one request reads.
fn files_left_out(truncated: bool) -> Option<String> {
    truncated.then(|| {
        format!(
            "Only the first {} files were read; name a narrower folder or a glob for the rest",
            crate::storage::sources::MAX_FILES
        )
    })
}

/// `--stats` for one relation, with what its shape hides said beside it.
fn profile(
    relation: &Relation,
    database: Option<PathBuf>,
    only: Option<&[String]>,
    correlations: bool,
) -> Result<String, CliError> {
    let output = crate::workspace::cli::profile_target(
        &relation.name,
        database,
        only,
        relation.catalog_relation.as_deref(),
        correlations,
    )?;
    let Some(hint) = wrapped_records(relation) else {
        return Ok(output);
    };
    match serde_json::from_str::<Value>(&output) {
        Ok(mut value) if value.is_object() => {
            value["hint"] = json!(hint);
            Ok(value.to_string())
        }
        _ => Ok(output),
    }
}

/// How to read a file whose records sit in one list, as CloudTrail's
/// `{"Records": [...]}` does: its one row and one column describe the
/// wrapper, and say nothing about what an analysis is after.
fn wrapped_records(relation: &Relation) -> Option<String> {
    let [(name, ty)] = relation.columns.as_slice() else {
        return None;
    };
    if relation.kind != "file" || !(ty.starts_with("STRUCT(") && ty.ends_with("[]")) {
        return None;
    }
    let column = quote(name);
    Some(format!(
        "{column} is one list holding every record, so the rows and statistics here describe \
         the wrapper. Read the records as rows with: \
         SELECT unnest({column}, max_depth := 2) FROM {}",
        relation.from
    ))
}

/// A relation as output: everything, or everything but the column list.
fn entry(relation: &Relation, with_columns: bool) -> Value {
    let mut value = json!({
        "name": relation.name,
        "kind": relation.kind,
        "from": relation.from,
        "rows": relation.rows,
        "column_count": relation.columns.len(),
    });
    if let Some(path) = &relation.path {
        value["path"] = json!(path);
    }
    if let Some(error) = &relation.error {
        value["error"] = json!(error);
    }
    if let Some(sheets) = &relation.sheets {
        value["sheets"] = json!(sheets);
    }
    if let Some(files) = relation.files {
        value["files"] = json!(files);
    }
    if let Some(hint) = wrapped_records(relation) {
        value["hint"] = json!(hint);
    }
    if with_columns {
        value["columns"] = json!(relation
            .columns
            .iter()
            .map(|(name, ty)| json!({"name": name, "type": ty}))
            .collect::<Vec<_>>());
    }
    value
}

/// Which relations keep their columns in a summary: the `n` with the most
/// rows, unknown counts after known ones, catalog order breaking ties.
fn largest(relations: &[Relation], n: usize) -> Vec<bool> {
    let mut order: Vec<usize> = (0..relations.len()).collect();
    order.sort_by_key(|&ix| std::cmp::Reverse(relations[ix].rows.unwrap_or(-1)));
    let mut keep = vec![false; relations.len()];
    for &ix in order.iter().take(n) {
        keep[ix] = true;
    }
    keep
}

/// `--table` matches a relation's name as listed, its unqualified table name,
/// or — for a file — the path as given or its file name.
/// The relation name `wanted` is a slip of — one or two edits away, ignoring
/// case — as DuckDB suggests for a table a query misnames.
fn closest_name<'a>(relations: &'a [Relation], wanted: &str) -> Option<&'a str> {
    let wanted = wanted.trim().to_lowercase();
    relations
        .iter()
        .map(|r| {
            let distance = crate::text::edit_distance(&wanted, &r.name.to_lowercase());
            (distance, r.name.as_str())
        })
        // A short name is a few edits from anything; it has to keep most of
        // its letters to be a slip.
        .filter(|(distance, _)| *distance <= 2 && *distance * 2 < wanted.chars().count())
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, name)| name)
}

fn names_match(relation: &Relation, wanted: &str) -> bool {
    let wanted = wanted.trim();
    if relation.name.eq_ignore_ascii_case(wanted) {
        return true;
    }
    if let Some(last) = relation.name.rsplit('.').next() {
        if relation.kind != "file" && last.eq_ignore_ascii_case(wanted) {
            return true;
        }
    }
    relation.path.as_deref().is_some_and(|path| {
        path == wanted
            || Path::new(path)
                .file_name()
                .is_some_and(|name| name.to_string_lossy() == wanted)
    })
}

/// The one file whose name, without its extensions, is `wanted`
/// (`index_trade` for `data/index_trade.parquet`), as an agent names a file
/// it has just seen listed. Two such files (`orders.csv` beside
/// `orders.parquet`) are a question, not a pick: the error lists them.
fn by_file_stem(relations: &[Relation], wanted: &str) -> Result<Option<usize>, CliError> {
    let wanted = wanted.trim();
    let hits: Vec<usize> = relations
        .iter()
        .enumerate()
        .filter(|(_, r)| r.kind == "file")
        .filter(|(_, r)| file_stem(r).is_some_and(|stem| stem.eq_ignore_ascii_case(wanted)))
        .map(|(i, _)| i)
        .collect();
    match hits.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some(*one)),
        several => {
            let names: Vec<&str> = several
                .iter()
                .map(|&i| relations[i].name.as_str())
                .collect();
            Err(
                CliError::argument(format!("{wanted:?} names {} files", names.len()))
                    .with_hint(format!("Pass --table with one of: {}", names.join(", "))),
            )
        }
    }
}

/// A file's name without its extensions: `orders` for `orders.csv.gz`.
fn file_stem(relation: &Relation) -> Option<String> {
    let path = relation.path.as_deref().unwrap_or(&relation.name);
    let name = Path::new(path).file_name()?.to_string_lossy().into_owned();
    Some(match name.split_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_string(),
        _ => name,
    })
}

/// A data file as a relation: its columns per DuckDB's reader, and its row
/// count when the format keeps one.
#[hotpath::measure]
fn file_relation(engine: &crate::compute::engine::Engine, file: &str, cwd: &Path) -> Relation {
    let shown = Path::new(file)
        .strip_prefix(cwd)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| file.to_string());
    let literal = crate::sql::literal(&shown);
    if crate::storage::files::is_excel_file(file) {
        return Relation {
            name: shown.clone(),
            kind: "workbook",
            from: String::new(),
            catalog_relation: None,
            path: Some(shown),
            rows: None,
            columns: Vec::new(),
            error: Some(
                "A workbook has no table function; open it in DuckLocal, or see its first \
                 sheet's columns with --stats"
                    .to_string(),
            ),
            sheets: crate::compute::excel::sheets(file).ok(),
            files: None,
        };
    }
    let reader = crate::storage::files::data_file_reader(file).unwrap_or("read_csv_auto");
    let absolute = crate::sql::literal(file);
    // DuckDB reads an empty CSV as one VARCHAR column named column0, which
    // is a column the file does not have.
    let empty = std::fs::metadata(file).is_ok_and(|m| m.len() == 0);
    let (columns, error) = if empty {
        (Vec::new(), Some("The file is empty (0 bytes)".to_string()))
    } else {
        match engine.describe(&format!("SELECT * FROM {reader}({absolute})")) {
            Ok(columns) => (columns, None),
            Err(message) => (Vec::new(), Some(message)),
        }
    };
    let rows = (reader == "read_parquet")
        .then(|| engine.parquet_rows(&absolute))
        .flatten();
    Relation {
        name: shown.clone(),
        kind: "file",
        // A quoted path is how DuckDB reads a file by its extension; the
        // explicit reader is only needed where the extension is ambiguous.
        from: if reader == "read_csv_auto" && !file.to_ascii_lowercase().ends_with(".csv") {
            format!("{reader}({literal})")
        } else {
            literal
        },
        catalog_relation: None,
        path: Some(shown),
        rows: if empty { Some(0) } else { rows },
        columns,
        error,
        sheets: None,
        files: None,
    }
}

/// Glob `pattern` as one relation over its matched `files`, read the way a
/// `source` reads it — `None` when they are not all of one format (or the
/// pattern matched nothing), and are listed one by one instead.
fn glob_relation(
    engine: &crate::compute::engine::Engine,
    pattern: &str,
    files: &[String],
    cwd: &Path,
) -> Option<Relation> {
    let first = files.first()?;
    let reader = crate::storage::files::data_file_reader(first)?;
    if crate::storage::files::data_file_reader(pattern) != Some(reader)
        || files.len() >= crate::storage::sources::MAX_FILES
    {
        return None;
    }
    if files
        .iter()
        .any(|file| crate::storage::files::data_file_reader(file) != Some(reader))
    {
        return None;
    }
    let absolute = std::path::absolute(pattern).unwrap_or_else(|_| PathBuf::from(pattern));
    let shown = absolute
        .strip_prefix(cwd)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| pattern.to_string());
    let read = crate::sql::literal(&absolute.to_string_lossy());
    let (columns, error) = match engine.describe(&format!("SELECT * FROM {reader}({read})")) {
        Ok(columns) => (columns, None),
        Err(message) => (Vec::new(), Some(message)),
    };
    let rows = (reader == "read_parquet")
        .then(|| engine.parquet_rows(&read))
        .flatten();
    let csv = pattern.to_ascii_lowercase().ends_with(".csv");
    Some(Relation {
        name: shown.clone(),
        kind: "glob",
        from: if reader == "read_csv_auto" && !csv {
            format!("{reader}({})", crate::sql::literal(&shown))
        } else {
            crate::sql::literal(&shown)
        },
        catalog_relation: None,
        path: Some(shown),
        rows,
        columns,
        error,
        sheets: None,
        files: Some(files.len()),
    })
}

/// Every table and view the database holds, named as SQL on this connection
/// reaches it: bare in the default schema, `schema.table` elsewhere, and
/// `database.schema.table` outside the attached file.
fn database_relations(engine: &crate::compute::engine::Engine) -> Result<Vec<Relation>, CliError> {
    let current = engine
        .current_database()
        .map_err(|e| CliError::failure("database", e))?;
    let catalog = engine
        .catalog()
        .map_err(|e| CliError::failure("database", format!("{e:#}")))?;
    Ok(catalog
        .into_iter()
        .flat_map(|database| database.tables)
        .filter(|table| table.database != "temp")
        .map(|table| {
            let parts: Vec<&str> = if table.database != current {
                vec![&table.database, &table.schema, &table.name]
            } else if table.schema != "main" {
                vec![&table.schema, &table.name]
            } else {
                vec![&table.name]
            };
            Relation {
                name: parts.join("."),
                kind: match table.kind {
                    crate::compute::catalog::NodeKind::Table => "table",
                    crate::compute::catalog::NodeKind::View => "view",
                },
                from: parts
                    .iter()
                    .map(|part| quote(part))
                    .collect::<Vec<_>>()
                    .join("."),
                path: None,
                catalog_relation: Some(
                    parts
                        .iter()
                        .map(|part| crate::sql::ident(part))
                        .collect::<Vec<_>>()
                        .join("."),
                ),
                rows: table.estimated_rows,
                columns: table
                    .columns
                    .into_iter()
                    .map(|column| (column.name, column.data_type))
                    .collect(),
                error: None,
                sheets: None,
                files: None,
            }
        })
        .collect())
}

/// An identifier as SQL: bare when it can be, double-quoted when not.
fn quote(name: &str) -> String {
    let mut chars = name.chars();
    let plain = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if plain && !crate::workspace::cli::is_reserved_keyword(name) {
        name.to_string()
    } else {
        crate::sql::ident(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relation(name: &str, rows: Option<i64>) -> Relation {
        Relation {
            name: name.into(),
            kind: "table",
            from: name.into(),
            path: None,
            catalog_relation: None,
            rows,
            columns: Vec::new(),
            error: None,
            sheets: None,
            files: None,
        }
    }

    #[test]
    fn a_summary_keeps_the_largest_relations_whole() {
        let relations = [
            relation("small", Some(10)),
            relation("view", None),
            relation("big", Some(1_000)),
            relation("mid", Some(100)),
        ];
        assert_eq!(largest(&relations, 2), vec![false, false, true, true]);
        // Unknown counts come last, but still come when there is room.
        assert_eq!(largest(&relations, 4), vec![true; 4]);
    }

    #[test]
    fn identifiers_are_quoted_only_when_they_must_be() {
        assert_eq!(quote("orders"), "orders");
        assert_eq!(quote("Orders"), "\"Orders\"");
        assert_eq!(quote("order items"), "\"order items\"");
        assert_eq!(quote("a\"b"), "\"a\"\"b\"");
    }

    #[test]
    fn table_names_match_qualified_bare_or_by_file_name() {
        let mut table = relation("sales.orders", None);
        assert!(names_match(&table, "sales.orders"));
        assert!(names_match(&table, "ORDERS"));
        table.kind = "file";
        table.name = "data/orders.csv".into();
        table.path = Some("data/orders.csv".into());
        assert!(names_match(&table, "orders.csv"));
        assert!(!names_match(&table, "orders"));
    }

    #[test]
    fn a_bare_file_name_picks_the_one_file_it_names() {
        let file = |path: &str| Relation {
            kind: "file",
            path: Some(path.into()),
            ..relation(path, None)
        };
        let relations = [
            file("data/index_trade.parquet"),
            file("data/index_info.parquet"),
            file("logs/events.json.gz"),
            relation("index_trade", None),
        ];
        assert_eq!(by_file_stem(&relations, "index_trade").unwrap(), Some(0));
        assert_eq!(by_file_stem(&relations, "EVENTS").unwrap(), Some(2));
        assert_eq!(by_file_stem(&relations, "index").unwrap(), None);

        let both = [file("orders.csv"), file("orders.parquet")];
        let error = by_file_stem(&both, "orders").unwrap_err();
        let error = error.message();
        assert!(error.contains("names 2 files"), "{error}");
    }
}
