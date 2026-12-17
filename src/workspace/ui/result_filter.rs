//! Conditions picked from a result's own cells — only these values, or all
//! but them — and the query that asks the same of the whole result.
//!
//! The table applies them to the rows it holds. That can be fewer than the
//! query has, which is what the query is for.

use std::collections::HashSet;

use gpui_kit::component::table::ColumnSort;

use crate::compute::query::{ColumnKind, ColumnMeta};
use crate::sql::{ident, literal};
use crate::workspace::ui::cell_copy::{has_literals, sql_value};

/// The most values one condition lists: more is not a list to read.
pub const MAX_VALUES: usize = 100;
/// How many characters of its values a condition's chip shows.
const LABEL_CHARS: usize = 40;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Condition {
    /// The result's column, by position.
    pub column: usize,
    /// The cells as the table shows them, none repeated; `None` is NULL.
    pub values: Vec<Option<String>>,
    /// All but these values, rather than only these.
    pub exclude: bool,
}

/// Whether a cell of `column` can be asked for by its value. An interval can
/// be written but not compared: DuckDB holds `1 month` and `30 days` equal.
pub fn can_filter(column: &ColumnMeta) -> bool {
    has_literals(column)
        && !column.duck_type.starts_with("Interval")
        && !column.duck_type.starts_with("Duration")
}

impl Condition {
    pub fn keeps(&self, cell: Option<&str>) -> bool {
        self.values.iter().any(|value| value.as_deref() == cell) != self.exclude
    }

    /// `region = EU`, `region ≠ EU, US`.
    pub fn label(&self, columns: &[ColumnMeta]) -> String {
        let name = columns.get(self.column).map_or("", |c| c.name.as_str());
        let sign = if self.exclude { "≠" } else { "=" };
        let values: Vec<&str> = self
            .values
            .iter()
            .map(|value| value.as_deref().unwrap_or("NULL"))
            .collect();
        let values = crate::compute::script::summary(&values.join(", "), LABEL_CHARS);
        format!("{name} {sign} {values}")
    }

    /// The same rows in SQL. Excluding a value keeps the NULLs, as it does
    /// in the table, where a bare `<>` would drop them.
    fn sql(&self, columns: &[ColumnMeta]) -> Option<String> {
        let column = columns.get(self.column)?;
        let name = ident(&column.name);
        let null = self.values.iter().any(Option::is_none);
        let values: Vec<String> = self
            .values
            .iter()
            .flatten()
            .map(|value| sql_value(column, Some(value)))
            .collect();
        Some(match (values.as_slice(), self.exclude) {
            ([], false) => format!("{name} IS NULL"),
            ([], true) => format!("{name} IS NOT NULL"),
            ([one], false) if !null => format!("{name} = {one}"),
            ([one], true) if !null => format!("{name} IS DISTINCT FROM {one}"),
            (many, false) => {
                let listed = format!("{name} IN ({})", many.join(", "));
                if null {
                    format!("({listed} OR {name} IS NULL)")
                } else {
                    listed
                }
            }
            // `NOT IN` is not true of a NULL, which is what this wants.
            (many, true) if null => format!("{name} NOT IN ({})", many.join(", ")),
            (many, true) => {
                format!("({name} NOT IN ({}) OR {name} IS NULL)", many.join(", "))
            }
        })
    }
}

/// What the table shows of a result, beyond the result itself.
pub struct Shown<'a> {
    pub conditions: &'a [Condition],
    /// The text looked for in every column; empty is none.
    pub text: &'a str,
    /// The column sorted by, and which way.
    pub sort: Option<(usize, ColumnSort)>,
}

/// The query whose rows are those of `statement` that `shown` keeps, in its
/// order. `None` when it cannot name a column it needs: two have that name.
pub fn query(statement: &str, columns: &[ColumnMeta], shown: &Shown) -> Option<String> {
    let mut named = HashSet::new();
    let repeated: HashSet<String> = columns
        .iter()
        .map(|column| column.name.to_lowercase())
        .filter(|name| !named.insert(name.clone()))
        .collect();
    let sole = |ix: usize| {
        columns
            .get(ix)
            .is_some_and(|column| !repeated.contains(&column.name.to_lowercase()))
    };
    let mut wheres = Vec::new();
    for condition in shown.conditions {
        if !sole(condition.column) {
            return None;
        }
        wheres.push(condition.sql(columns)?);
    }
    let text = shown.text.trim();
    if !text.is_empty() {
        let found: Vec<String> = (0..columns.len())
            .map(|ix| {
                let column = &columns[ix];
                sole(ix).then(|| match column.kind {
                    ColumnKind::Text => ident(&column.name),
                    _ => format!("CAST({} AS VARCHAR)", ident(&column.name)),
                })
            })
            .collect::<Option<Vec<_>>>()?
            .into_iter()
            .map(|name| format!("contains(lower({name}), {})", literal(&text.to_lowercase())))
            .collect();
        wheres.push(format!("({})", found.join("\n    OR ")));
    }
    // The closing paren on a line of its own: the statement may end in a
    // comment.
    let mut sql = format!("SELECT *\nFROM (\n{statement}\n) AS result");
    if !wheres.is_empty() {
        sql.push_str("\nWHERE ");
        sql.push_str(&wheres.join("\n  AND "));
    }
    if let Some((column, sort)) = shown.sort.filter(|(_, sort)| *sort != ColumnSort::Default) {
        if !sole(column) {
            return None;
        }
        let way = if sort == ColumnSort::Descending {
            "DESC"
        } else {
            "ASC"
        };
        let name = ident(&columns[column].name);
        sql.push_str(&format!("\nORDER BY {name} {way} NULLS LAST"));
    }
    Some(sql)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compute::query::{run_of, QueryOutcome, QueryResult};

    fn rows(conn: &duckdb::Connection, sql: &str) -> QueryResult {
        match run_of(conn, sql).unwrap_or_else(|e| panic!("{e}\n{sql}")) {
            QueryOutcome::Rows(result) => result,
            QueryOutcome::Affected { .. } => panic!("no rows from {sql}"),
        }
    }

    fn cell(result: &QueryResult, row: usize, column: usize) -> Option<String> {
        (!result.is_sql_null(row, column)).then(|| result.rows[row][column].clone())
    }

    /// Every type a value can be picked from, picked and excluded: the query
    /// keeps the rows the table keeps.
    #[test]
    fn the_query_keeps_the_rows_the_table_keeps_for_every_type() {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        let statement = "SELECT * FROM (VALUES
            (1, 0.1::FLOAT, 0.1::DOUBLE, 1.50::DECIMAL(9,2), 170141183460469231731687303715884105727::HUGEINT,
             'a''b', true, DATE '2024-01-02', TIME '03:04:05.5', TIMESTAMP '2024-01-02 03:04:05.123456',
             TIMESTAMPTZ '2024-01-02 03:04:05+02', TIMESTAMP_NS '2024-01-02 03:04:05.123456789',
             '4ac7a9e9-607c-4c8a-84f3-843f0191e3fd'::UUID, 'x'::ENUM('x', 'y')),
            (2, 'inf'::FLOAT, 1e300, 2.00, -1, 'NULL', false, DATE '2024-01-03', TIME '00:00:00',
             TIMESTAMP '2024-01-03 00:00:00', TIMESTAMPTZ '2024-01-03 00:00:00+00',
             TIMESTAMP_NS '2024-01-03 00:00:00', '00000000-0000-0000-0000-000000000000'::UUID, 'y'),
            (3, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)
          ) t(id, f, d, dec, huge, s, b, day, tm, ts, tz, ns, u, e) -- the end";
        let result = rows(&conn, statement);
        assert_eq!(result.rows.len(), 3);
        for (column, meta) in result.columns.iter().enumerate() {
            assert!(can_filter(meta), "{meta:?}");
            for picked in [
                vec![0],
                vec![1],
                vec![2],
                vec![0, 1],
                vec![1, 2],
                vec![0, 1, 2],
            ] {
                for exclude in [false, true] {
                    let condition = Condition {
                        column,
                        values: picked.iter().map(|&r| cell(&result, r, column)).collect(),
                        exclude,
                    };
                    let kept: Vec<String> = (0..3)
                        .filter(|&r| condition.keeps(cell(&result, r, column).as_deref()))
                        .map(|r| result.rows[r][0].clone())
                        .collect();
                    let sql = query(
                        statement,
                        &result.columns,
                        &Shown {
                            conditions: &[condition],
                            text: "",
                            sort: Some((0, ColumnSort::Ascending)),
                        },
                    )
                    .unwrap();
                    let asked: Vec<String> = rows(&conn, &sql)
                        .rows
                        .iter()
                        .map(|r| r[0].clone())
                        .collect();
                    assert_eq!(asked, kept, "{meta:?}\n{sql}");
                }
            }
        }
    }

    #[test]
    fn text_conditions_and_order_go_into_one_query() {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        let statement = "SELECT range AS n, 'Web' || range % 3 AS kind FROM range(9)";
        let result = rows(&conn, statement);
        let conditions = [Condition {
            column: 1,
            values: vec![Some("Web0".into())],
            exclude: true,
        }];
        let sql = query(
            statement,
            &result.columns,
            &Shown {
                conditions: &conditions,
                text: " wEB1 ",
                sort: Some((0, ColumnSort::Descending)),
            },
        )
        .unwrap();
        let asked: Vec<String> = rows(&conn, &sql)
            .rows
            .iter()
            .map(|r| r[0].clone())
            .collect();
        assert_eq!(asked, ["7", "4", "1"], "{sql}");
        assert_eq!(conditions[0].label(&result.columns), "kind ≠ Web0");
    }

    #[test]
    fn a_column_that_shares_its_name_cannot_be_asked_for() {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        let statement = "SELECT 1 AS a, 2 AS \"A\", 3 AS b";
        let result = rows(&conn, statement);
        let on = |column| {
            let conditions = [Condition {
                column,
                values: vec![Some("1".into())],
                exclude: false,
            }];
            query(
                statement,
                &result.columns,
                &Shown {
                    conditions: &conditions,
                    text: "",
                    sort: None,
                },
            )
        };
        assert_eq!(on(0), None);
        assert!(on(2).is_some());
    }
}
