//! Selected cells written for somewhere other than a spreadsheet: a CSV
//! file, a Markdown table, an `INSERT`, the list of an `IN`.

use crate::compute::query::{ColumnKind, ColumnMeta};
use crate::sql::{ident, literal};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyFormat {
    Csv,
    Markdown,
    Insert,
    InList,
}

impl CopyFormat {
    pub const ALL: [Self; 4] = [Self::Csv, Self::Markdown, Self::Insert, Self::InList];

    /// The menu item's text.
    pub fn label(self) -> &'static str {
        match self {
            Self::Csv => "results.copy.csv",
            Self::Markdown => "results.copy.markdown",
            Self::Insert => "results.copy.insert",
            Self::InList => "results.copy.in_list",
        }
    }

    /// Whether `columns` can be written so. The SQL formats need cells that
    /// say what they hold, and a list is of one column.
    pub fn takes(self, columns: &[&ColumnMeta]) -> bool {
        match self {
            Self::Csv | Self::Markdown => true,
            Self::Insert => columns.iter().all(|column| has_literals(column)),
            Self::InList => matches!(columns, [column] if has_literals(column)),
        }
    }
}

/// Whether a cell of `column` can be written back as SQL from what the table
/// shows: a blob shows its size, and a list its values without their quotes.
pub fn has_literals(column: &ColumnMeta) -> bool {
    match column.kind {
        ColumnKind::Numeric | ColumnKind::Text | ColumnKind::Boolean | ColumnKind::Temporal => true,
        // An ENUM.
        ColumnKind::Other => column.duck_type.starts_with("Dictionary"),
    }
}

/// `cell` of `column` as SQL; `None` is NULL.
pub fn sql_value(column: &ColumnMeta, cell: Option<&str>) -> String {
    let Some(cell) = cell else {
        return "NULL".into();
    };
    match column.kind {
        ColumnKind::Boolean => cell.to_string(),
        // Bare but for what SQL has no number for, and a FLOAT: its digits
        // are a DECIMAL's when bare, which the FLOAT they name is not.
        ColumnKind::Numeric
            if column.duck_type != "Float32" && cell.ends_with(|c: char| c.is_ascii_digit()) =>
        {
            cell.to_string()
        }
        // Shown in UTC and without saying so, which a session elsewhere
        // would read as its own time.
        ColumnKind::Temporal if column.duck_type.contains("Some(") => {
            literal(&format!("{cell}+00"))
        }
        _ => literal(cell),
    }
}

/// `rows` of `columns`, the first line their names where the format has one.
pub fn text<'a>(
    format: CopyFormat,
    columns: &[&ColumnMeta],
    rows: impl Iterator<Item = Vec<Option<&'a str>>>,
) -> String {
    let joined = |cells: Vec<String>, by: &str| cells.join(by);
    match format {
        CopyFormat::Csv => {
            let names = columns.iter().map(|c| csv(Some(&c.name))).collect();
            let mut lines = vec![joined(names, ",")];
            lines.extend(rows.map(|row| joined(row.into_iter().map(csv).collect(), ",")));
            lines.join("\n")
        }
        CopyFormat::Markdown => {
            let line = |cells: Vec<String>| format!("| {} |", cells.join(" | "));
            let cell = crate::compute::query::markdown_cell;
            let rule = |c: &&ColumnMeta| match c.kind {
                ColumnKind::Numeric => "---:".to_string(),
                _ => "---".to_string(),
            };
            let mut lines = vec![
                line(columns.iter().map(|c| cell(&c.name)).collect()),
                line(columns.iter().map(rule).collect()),
            ];
            lines.extend(rows.map(|row| {
                line(
                    row.into_iter()
                        .map(|text| cell(text.unwrap_or("NULL")))
                        .collect(),
                )
            }));
            lines.join("\n")
        }
        CopyFormat::Insert => {
            let names = joined(columns.iter().map(|c| ident(&c.name)).collect(), ", ");
            let rows: Vec<String> = rows
                .map(|row| {
                    let values = columns.iter().zip(row).map(|(c, cell)| sql_value(c, cell));
                    format!("  ({})", joined(values.collect(), ", "))
                })
                .collect();
            format!(
                "INSERT INTO table_name ({names}) VALUES\n{};",
                rows.join(",\n")
            )
        }
        CopyFormat::InList => {
            // Each value once, and no NULL: `IN` never matches one.
            let mut seen = std::collections::HashSet::new();
            let values = rows
                .filter_map(|row| {
                    let cell = row.first().copied().flatten()?;
                    seen.insert(cell).then(|| sql_value(columns[0], Some(cell)))
                })
                .collect();
            format!("({})", joined(values, ", "))
        }
    }
}

/// A CSV field: quoted when it has to be, NULL empty, and an empty text `""`
/// so that the two stay apart, as DuckDB writes and reads them.
fn csv(cell: Option<&str>) -> String {
    match cell {
        None => String::new(),
        Some(text) if text.is_empty() || text.contains([',', '"', '\n', '\r']) => {
            format!("\"{}\"", text.replace('"', "\"\""))
        }
        Some(text) => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(name: &str, kind: ColumnKind, duck_type: &str) -> ColumnMeta {
        ColumnMeta {
            name: name.into(),
            duck_type: duck_type.into(),
            kind,
        }
    }

    fn written(format: CopyFormat, columns: &[ColumnMeta], rows: &[&[Option<&str>]]) -> String {
        let columns: Vec<&ColumnMeta> = columns.iter().collect();
        text(format, &columns, rows.iter().map(|row| row.to_vec()))
    }

    #[test]
    fn each_format_quotes_what_would_break_it() {
        let columns = [
            column("who", ColumnKind::Text, "Utf8"),
            column("n", ColumnKind::Numeric, "Int64"),
        ];
        let rows: [&[Option<&str>]; 3] = [
            &[Some("O'Hara, \"J\""), Some("1")],
            &[Some("a|b"), None],
            &[Some(""), Some("-2")],
        ];
        assert_eq!(
            written(CopyFormat::Csv, &columns, &rows),
            "who,n\n\"O'Hara, \"\"J\"\"\",1\na|b,\n\"\",-2"
        );
        assert_eq!(
            written(CopyFormat::Markdown, &columns, &rows),
            "| who | n |\n| --- | ---: |\n| O'Hara, \"J\" | 1 |\n| a\\|b | NULL |\n|  | -2 |"
        );
        assert_eq!(
            written(CopyFormat::Insert, &columns, &rows),
            "INSERT INTO table_name (\"who\", \"n\") VALUES\n  \
             ('O''Hara, \"J\"', 1),\n  ('a|b', NULL),\n  ('', -2);"
        );
    }

    #[test]
    fn a_list_has_each_value_once_and_no_null() {
        let columns = [column("k", ColumnKind::Text, "Utf8")];
        let rows: [&[Option<&str>]; 4] = [&[Some("b")], &[None], &[Some("a")], &[Some("b")]];
        assert_eq!(written(CopyFormat::InList, &columns, &rows), "('b', 'a')");
    }

    #[test]
    fn cells_that_do_not_say_what_they_hold_are_not_written_as_sql() {
        let blob = column("b", ColumnKind::Other, "Binary");
        let number = column("n", ColumnKind::Numeric, "Int64");
        assert!(!CopyFormat::Insert.takes(&[&number, &blob]));
        assert!(CopyFormat::Csv.takes(&[&number, &blob]));
        assert!(CopyFormat::InList.takes(&[&number]));
        assert!(!CopyFormat::InList.takes(&[&number, &number]));
    }
}
