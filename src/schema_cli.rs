//! `ducklocal schema`: prompt-sized JSON catalog of data files, globs, and database relations.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::cli::{parse_args, Arg, CliError, FlagSpec};

pub(crate) const SCHEMA_HELP: &str = "\
Usage: ducklocal schema [PATH ...] [--database PATH] [--table NAME]
                        [--full|--stats]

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

Output: {detail, relations: [{name, kind, from, rows, column_count, columns?}],
without_columns, hint?}. `from` is the SQL that reads the relation. `rows` is
an estimate for tables, exact for Parquet, and null where it would need a scan.
With --stats: {target, row_count,
columns: [{name, type, nulls, distinct, ...}]}.
";

const fn flag(name: &'static str, takes_value: bool) -> FlagSpec {
    FlagSpec { name, takes_value }
}

const SPEC: &[FlagSpec] = &[
    flag("--database", true),
    flag("--table", true),
    flag("--full", false),
    flag("--stats", false),
];

const FULL_RELATIONS: usize = 12;
const FULL_COLUMNS: usize = 400;
const SUMMARY_FULL: usize = 5;

#[derive(serde::Serialize)]
struct Relation {
    name: String,
    kind: &'static str,
    from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip)]
    target: String,
    rows: Option<i64>,
    #[serde(skip)]
    columns: Vec<(String, String)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sheets: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    files: Option<usize>,
}

#[hotpath::measure]
pub(crate) fn run(args: &[OsString]) -> Result<String, CliError> {
    let mut paths = Vec::new();
    let mut database = None;
    let mut table = None;
    let mut full = false;
    let mut stats = false;
    for arg in parse_args("schema", args, SPEC, &[])? {
        match arg {
            Arg::Flag("--database", Some(v)) => database = Some(crate::cli::database_path(&v)?),
            Arg::Flag("--table", Some(v)) => {
                table = Some(
                    v.into_string()
                        .map_err(|_| CliError::argument("--table must be UTF-8"))?,
                );
            }
            Arg::Flag("--full", None) => full = true,
            Arg::Flag("--stats", None) => stats = true,
            Arg::Positional(v) => paths.push(v.to_string_lossy().into_owned()),
            _ => {
                return Err(CliError::failure(
                    "internal",
                    "the argument walker produced a flag schema does not declare",
                ))
            }
        }
    }

    let sources = crate::sources::resolve(&paths);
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

    let connection = crate::cli::open(database.clone(), false)?;
    // Canonicalize cwd to match canonicalized file paths (matters for Windows drive/case).
    let cwd = std::env::current_dir().unwrap_or_default();
    let cwd = crate::sources::canonical_file_path(&cwd.to_string_lossy())
        .map(PathBuf::from)
        .unwrap_or(cwd);

    let mut relations = Vec::new();
    let mut in_a_glob = std::collections::HashSet::new();
    for path in &paths {
        let expanded = crate::db::expand_tilde(path);
        if !crate::sources::is_pattern(&expanded) {
            continue;
        }
        let files = crate::sources::resolve(std::slice::from_ref(path)).files;
        if let Some(relation) = glob_relation(&connection, &expanded, &files, &cwd) {
            relations.push(relation);
            in_a_glob.extend(files);
        }
    }
    relations.extend(
        sources
            .files
            .iter()
            .filter(|file| !in_a_glob.contains(*file))
            .map(|file| file_relation(&connection, file, &cwd)),
    );
    if database.is_some() {
        relations.extend(database_relations(&connection)?);
    }

    if let Some(wanted) = table {
        let Some(index) = relations.iter().position(|r| names_match(r, &wanted)) else {
            let error = CliError::argument(format!("No relation named {wanted:?}"));
            return Err(match closest_name(&relations, &wanted) {
                Some(name) => error.with_hint(format!("Did you mean {name:?}?")),
                None => error.with_hint("Run the same command without --table to list the names"),
            });
        };
        let found = relations.swap_remove(index);
        if stats {
            return profile_relation(&connection, &found);
        }
        return Ok(json!({
            "detail": "full",
            "relations": [entry(&found, true)],
            "without_columns": 0,
        })
        .to_string());
    }

    if stats {
        let [only] = relations.as_slice() else {
            const SHOWN: usize = 8;
            let mut names: Vec<&str> = relations
                .iter()
                .take(SHOWN)
                .map(|r| r.name.as_str())
                .collect();
            if relations.len() > SHOWN {
                names.push("…");
            }
            return Err(CliError::argument(format!(
                "--stats profiles one relation; these arguments name {}",
                relations.len()
            ))
            .with_hint(format!(
                "Add --table NAME to pick one: {}",
                names.join(", ")
            )));
        };
        return profile_relation(&connection, only);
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
    if !whole {
        output["hint"] = json!(format!(
            "{without_columns} relations are listed without columns; \
             add --table NAME for one of them, or --full for all"
        ));
    }
    Ok(output.to_string())
}

#[derive(serde::Serialize)]
struct RelationEntry<'a> {
    #[serde(flatten)]
    relation: &'a Relation,
    column_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    columns: Option<Vec<Value>>,
}

fn entry(relation: &Relation, with_columns: bool) -> RelationEntry<'_> {
    RelationEntry {
        relation,
        column_count: relation.columns.len(),
        columns: with_columns.then(|| {
            relation
                .columns
                .iter()
                .map(|(name, ty)| json!({"name": name, "type": ty}))
                .collect()
        }),
    }
}

fn largest(relations: &[Relation], n: usize) -> Vec<bool> {
    let mut order: Vec<usize> = (0..relations.len()).collect();
    order.sort_by_key(|&ix| std::cmp::Reverse(relations[ix].rows.unwrap_or(-1)));
    let mut keep = vec![false; relations.len()];
    order.iter().take(n).for_each(|&ix| keep[ix] = true);
    keep
}

fn closest_name<'a>(relations: &'a [Relation], wanted: &str) -> Option<&'a str> {
    let wanted = wanted.trim().to_lowercase();
    relations
        .iter()
        .map(|r| {
            (
                crate::cli::edit_distance(&wanted, &r.name.to_lowercase()),
                r.name.as_str(),
            )
        })
        .filter(|(d, _)| *d <= 2 && *d * 2 < wanted.chars().count())
        .min_by_key(|(d, _)| *d)
        .map(|(_, name)| name)
}

fn names_match(relation: &Relation, wanted: &str) -> bool {
    let wanted = wanted.trim();
    if relation.name.eq_ignore_ascii_case(wanted) {
        return true;
    }
    if relation.kind != "file"
        && relation
            .name
            .rsplit('.')
            .next()
            .is_some_and(|last| last.eq_ignore_ascii_case(wanted))
    {
        return true;
    }
    relation.path.as_deref().is_some_and(|path| {
        path == wanted
            || Path::new(path)
                .file_name()
                .is_some_and(|name| name.to_string_lossy() == wanted)
    })
}

fn sql_literal(path: &str) -> String {
    format!("'{}'", path.replace('\'', "''"))
}

fn reader_relation(
    connection: &duckdb::Connection,
    kind: &'static str,
    reader: &str,
    read_path: &str,
    shown: String,
    empty: bool,
    files: Option<usize>,
) -> Relation {
    let read_lit = sql_literal(read_path);
    // DuckDB reads an empty CSV as one synthetic `column0` VARCHAR column.
    let (columns, error) = if empty {
        (Vec::new(), Some("The file is empty (0 bytes)".to_string()))
    } else {
        match describe(connection, &format!("SELECT * FROM {reader}({read_lit})")) {
            Ok(columns) => (columns, None),
            Err(message) => (Vec::new(), Some(message)),
        }
    };
    let rows = if empty {
        Some(0)
    } else if reader == "read_parquet" {
        connection
            .query_row(
                &format!("SELECT sum(num_rows)::BIGINT FROM parquet_file_metadata({read_lit})"),
                [],
                |row| row.get::<_, Option<i64>>(0),
            )
            .ok()
            .flatten()
    } else {
        None
    };
    let shown_lit = sql_literal(&shown);
    let from = if reader == "read_csv_auto" && !read_path.to_ascii_lowercase().ends_with(".csv") {
        format!("{reader}({shown_lit})")
    } else {
        shown_lit
    };
    Relation {
        name: shown.clone(),
        kind,
        from,
        target: shown.clone(),
        path: Some(shown),
        rows,
        columns,
        error,
        sheets: None,
        files,
    }
}

#[hotpath::measure]
fn file_relation(connection: &duckdb::Connection, file: &str, cwd: &Path) -> Relation {
    let shown = Path::new(file)
        .strip_prefix(cwd)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| file.to_string());
    if crate::db::is_excel_file(file) {
        return Relation {
            name: shown.clone(),
            kind: "workbook",
            from: String::new(),
            target: shown.clone(),
            path: Some(shown),
            rows: None,
            columns: Vec::new(),
            error: Some(
                "A workbook has no table function; open it in DuckLocal, or see its first \
                 sheet's columns with --stats"
                    .to_string(),
            ),
            sheets: crate::excel::sheets(file).ok(),
            files: None,
        };
    }
    let reader = crate::db::data_file_reader(file).unwrap_or("read_csv_auto");
    let empty = std::fs::metadata(file).is_ok_and(|m| m.len() == 0);
    reader_relation(connection, "file", reader, file, shown, empty, None)
}

fn glob_relation(
    connection: &duckdb::Connection,
    pattern: &str,
    files: &[String],
    cwd: &Path,
) -> Option<Relation> {
    // Reusing a broad wildcard in DuckDB would also open ignored non-data files.
    let reader = crate::db::data_file_reader(pattern)?;
    files.first()?;
    if files
        .iter()
        .any(|f| crate::db::data_file_reader(f) != Some(reader))
    {
        return None;
    }
    let absolute = std::path::absolute(pattern).unwrap_or_else(|_| PathBuf::from(pattern));
    let shown = absolute
        .strip_prefix(cwd)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| pattern.to_string());
    Some(reader_relation(
        connection,
        "glob",
        reader,
        &absolute.to_string_lossy(),
        shown,
        false,
        Some(files.len()),
    ))
}

fn database_relations(connection: &duckdb::Connection) -> Result<Vec<Relation>, CliError> {
    let current: String = connection
        .query_row("SELECT current_database()", [], |row| row.get(0))
        .map_err(|e| CliError::failure("database", e))?;
    let catalog = crate::schema::load_catalog_of(connection)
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
            let name = parts.join(".");
            Relation {
                kind: match table.kind {
                    crate::schema::NodeKind::Table => "table",
                    crate::schema::NodeKind::View => "view",
                },
                from: parts.iter().map(|p| quote(p)).collect::<Vec<_>>().join("."),
                path: None,
                target: name.clone(),
                name,
                rows: table.estimated_rows,
                columns: table
                    .columns
                    .into_iter()
                    .map(|c| (c.name, c.data_type))
                    .collect(),
                error: None,
                sheets: None,
                files: None,
            }
        })
        .collect())
}

fn profile_relation(conn: &duckdb::Connection, relation: &Relation) -> Result<String, CliError> {
    let from = if matches!(relation.kind, "table" | "view") {
        relation.from.clone()
    } else {
        crate::profile::relation_of(conn, &relation.target)
            .map_err(|e| CliError::argument(e.to_string()))?
    };
    crate::profile::run(conn, &relation.target, &from)
        .map(|stats| stats.to_string())
        .map_err(|e| CliError::failure("sql", e))
}

fn quote(name: &str) -> String {
    let mut chars = name.chars();
    let plain = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if plain && !crate::cli::is_reserved_keyword(name) {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

#[hotpath::measure]
fn describe(connection: &duckdb::Connection, sql: &str) -> Result<Vec<(String, String)>, String> {
    let mut stmt = connection
        .prepare(&format!("DESCRIBE {sql}"))
        .map_err(|e| e.to_string())?;
    stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .and_then(|rows| rows.collect())
        .map_err(|e| e.to_string())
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
            target: name.into(),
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
}
