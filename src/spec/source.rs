//! `source` blocks: resolve relative data files/globs and inject them as per-query CTEs.

use std::path::{Path, PathBuf};

use super::model::Source;

pub(crate) fn unreadable(path: &str) -> Option<String> {
    if crate::db::data_file_reader(path).is_some() {
        return None;
    }
    Some(if crate::db::is_excel_file(path) {
        "A workbook cannot be a source; open it in DuckLocal and query the table it becomes"
            .to_string()
    } else {
        format!(
            "path {path:?}: a source reads .csv, .tsv, .txt, .parquet, .json, .jsonl or .ndjson files"
        )
    })
}

pub(crate) fn resolve(path: &str, base: &Path) -> PathBuf {
    let expanded = PathBuf::from(crate::db::expand_tilde(path));
    let joined = if expanded.is_absolute() {
        expanded
    } else {
        base.join(expanded)
    };
    std::path::absolute(&joined).unwrap_or(joined)
}

pub(crate) fn base_of(spec_path: &Path) -> PathBuf {
    spec_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

pub(crate) fn search_path(base: &Path) -> Option<String> {
    let base = if base.as_os_str().is_empty() {
        Path::new(".")
    } else {
        base
    };
    let path = std::path::absolute(base)
        .ok()?
        .to_string_lossy()
        .into_owned();
    (!path.contains(',')).then_some(path)
}

/// Prepend CTEs for any `sources` referenced by word-match in `sql`.
pub(crate) fn expand(sql: &str, sources: &[Source], base: &Path) -> String {
    let words: Vec<&str> = sql
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .collect();
    let used: Vec<&Source> = sources
        .iter()
        .filter(|s| words.iter().any(|w| w.eq_ignore_ascii_case(&s.name)))
        .collect();
    if used.is_empty() {
        return sql.to_string();
    }
    let ctes = used
        .iter()
        .map(|s| {
            let path = resolve(&s.path, base).to_string_lossy().into_owned();
            let reader = crate::db::data_file_reader(&path).unwrap_or("read_csv_auto");
            format!(
                "\"{}\" AS (SELECT * FROM {reader}('{}'))",
                s.name.replace('"', "\"\""),
                path.replace('\'', "''")
            )
        })
        .collect::<Vec<_>>()
        .join(",\n");

    let pieces = crate::script::split(sql);
    let [piece] = pieces.as_slice() else {
        return sql.to_string();
    };
    let body = &sql[piece.range.clone()];
    let keyword = body
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or("");
    if keyword.eq_ignore_ascii_case("select") || keyword.eq_ignore_ascii_case("from") {
        format!("WITH {ctes}\n{body}")
    } else {
        // Local WITH bindings may shadow a dashboard source of the same name.
        format!("WITH {ctes}\nSELECT * FROM (\n{body}\n)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fully absolute fixtures on both platforms, independent of the runner's drive.
    fn root() -> &'static Path {
        #[cfg(windows)]
        {
            Path::new(r"C:\")
        }
        #[cfg(not(windows))]
        {
            Path::new("/")
        }
    }

    fn source(name: &str, path: &str) -> Source {
        Source {
            name: name.into(),
            path: path.into(),
            line: 1,
            name_span: (7, 10),
        }
    }

    #[test]
    fn a_query_that_names_no_source_runs_as_written() {
        let sources = [source("orders", "orders.csv")];
        let sql = "SELECT * FROM customers";
        assert_eq!(expand(sql, &sources, &root().join("data")), sql);
        // Part of a longer word is not the name.
        let sql = "SELECT * FROM orders_2026";
        assert_eq!(expand(sql, &sources, &root().join("data")), sql);
    }

    #[test]
    fn a_named_source_becomes_a_cte_read_from_the_specs_folder() {
        let base = root().join("data").join("dash");
        let path = base.join("exports").join("o*.csv");
        let sources = [
            source("orders", "exports/o*.csv"),
            source("unused", "u.parquet"),
        ];
        let sql = expand("SELECT channel FROM ORDERS GROUP BY 1", &sources, &base);
        assert_eq!(
            sql,
            format!("WITH \"orders\" AS (SELECT * FROM read_csv_auto('{}'))\nSELECT channel FROM ORDERS GROUP BY 1", path.display())
        );
        assert!(!sql.contains("unused"), "{sql}");
    }

    #[test]
    fn a_query_with_its_own_ctes_keeps_them() {
        let path = root().join("abs").join("o.parquet");
        let sources = [source("orders", &path.to_string_lossy())];
        let base = root().join("ignored");
        assert_eq!(
            expand("-- note\nWITH t AS (FROM orders) SELECT * FROM t", &sources, &base),
            format!("WITH \"orders\" AS (SELECT * FROM read_parquet('{}'))\nSELECT * FROM (\nWITH t AS (FROM orders) SELECT * FROM t\n)", path.display())
        );
        assert_eq!(
            expand("with recursive t AS (FROM orders) FROM t", &sources, &base),
            format!("WITH \"orders\" AS (SELECT * FROM read_parquet('{}'))\nSELECT * FROM (\nwith recursive t AS (FROM orders) FROM t\n)", path.display())
        );
    }

    #[test]
    fn statements_a_cte_cannot_lead_are_wrapped() {
        let path = root().join("abs").join("o.json");
        let sources = [source("orders", &path.to_string_lossy())];
        assert_eq!(
            expand("SUMMARIZE orders; -- all of it", &sources, root()),
            format!("WITH \"orders\" AS (SELECT * FROM read_json_auto('{}'))\nSELECT * FROM (\nSUMMARIZE orders\n)", path.display())
        );
    }

    #[test]
    fn quotes_in_a_path_stay_inside_the_literal() {
        let sources = [source("o", "it's.csv")];
        let base = root().join("d");
        let sql = expand("FROM o", &sources, &base);
        let escaped = base.join("it''s.csv");
        assert_eq!(
            sql,
            format!(
                "WITH \"o\" AS (SELECT * FROM read_csv_auto('{}'))\nFROM o",
                escaped.display()
            )
        );
    }

    #[test]
    fn relative_paths_follow_the_spec_and_absolute_ones_stay() {
        let base = root().join("x").join("y");
        let absolute = root().join("abs.csv");
        assert_eq!(resolve("a/b.csv", &base), base.join("a").join("b.csv"));
        assert_eq!(resolve(&absolute.to_string_lossy(), &base), absolute);
        assert_eq!(base_of(&base.join("d.dash")), base);
        // A spec named without a folder is in the working directory.
        assert_eq!(
            search_path(&base_of(Path::new("d.dash"))),
            Some(std::env::current_dir().unwrap().display().to_string())
        );
        assert_eq!(search_path(&base.join("a,b")), None);
    }

    #[test]
    fn only_readable_extensions_are_sources() {
        assert_eq!(unreadable("logs/*.parquet"), None);
        assert_eq!(unreadable("a.TSV"), None);
        assert!(unreadable("book.xlsx").unwrap().contains("workbook"));
        assert!(unreadable("data").unwrap().contains(".csv"));
    }
}
