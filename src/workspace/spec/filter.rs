//! `filter` blocks: a click on one plot narrows the queries of the others.
//! A filter with a `type` is typed instead (see `expression.rs`), and its
//! text stands for its `$name` the same way.
//!
//! ```text
//! filter "channel" {
//!   plot   = plot.revenue_by_channel   // a click on a bar (or a table row) picks
//!   column = channel                   // the value of this column; default: x
//! }
//! query "daily" {
//!   sql = "SELECT date, sum(orders) FROM orders WHERE $channel GROUP BY 1"
//! }
//! ```
//!
//! `$channel` in a query's SQL is a predicate: `("channel" = 'Web')` while a
//! value is picked, `TRUE` while none is — so a dashboard with nothing picked
//! runs exactly the SQL it would without the filter. Several filters combine
//! as the author writes them (`WHERE $channel AND $region`), and a query that
//! names none is never re-run when a pick changes.
//!
//! The picking plot's own queries see `TRUE`: the filter narrows everything
//! else, never the plot it is picked on — otherwise one click would collapse
//! the bars to the one just clicked, and there would be nothing left to click
//! next. This is the cross-filter of Mosaic and crossfilter.js.
//!
//! The picked value goes into the SQL as a string literal, quotes doubled, and
//! DuckDB casts it to the column's type where it is compared; the column is a
//! quoted identifier. Nothing the data holds can end the literal early, so
//! the rewrite keeps a read-only query read-only — the read-only check runs
//! on the SQL with every placeholder `TRUE`.
//!
//! Finding `$name` skips string literals, quoted identifiers, comments and
//! dollar-quoted strings, so a `'$5'` in the data or a `$$ … $$` body is never
//! mistaken for one.
//!
//! A filter with `multiple = true` collects values click by click; its
//! predicate is `("channel" IN ('Web', 'App'))`, with `OR … IS NULL` when NULL
//! is one of them.

use std::collections::HashMap;
use std::ops::Range;

use super::expression::{self, Clock};
use super::model::{Query, Spec};

/// One `$name` in a query's SQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Placeholder {
    pub name: String,
    /// Byte range of the whole `$name`, dollar included.
    pub range: Range<usize>,
}

/// What is picked on a plot, for the queries that name its filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pick {
    /// The column the predicate compares, as named on the filter.
    pub column: String,
    /// The cells as the result grid shows them, in the order picked, none
    /// repeated; `None` is SQL NULL. One unless the filter takes `multiple`;
    /// a pick with none is no pick and is not kept.
    pub values: Vec<Option<String>>,
}

impl Pick {
    /// The predicate on the bare column, as the tests write it.
    #[cfg(test)]
    pub(crate) fn predicate(&self) -> String {
        self.predicate_on(&crate::sql::ident(&self.column))
    }

    /// The predicate, comparing `column` — quoted SQL naming the column,
    /// after its relation when the filter names one.
    pub(crate) fn predicate_on(&self, column: &str) -> String {
        let null = self.values.iter().any(Option::is_none);
        let literals: Vec<String> = self
            .values
            .iter()
            .flatten()
            .map(|value| crate::sql::literal(value))
            .collect();
        let listed = match literals.as_slice() {
            [] => None,
            [one] => Some(format!("{column} = {one}")),
            many => Some(format!("{column} IN ({})", many.join(", "))),
        };
        match (listed, null) {
            (Some(listed), true) => format!("({listed} OR {column} IS NULL)"),
            (Some(listed), false) => format!("({listed})"),
            (None, _) => format!("({column} IS NULL)"),
        }
    }

    /// `value` taken out of the pick when it is in it, otherwise added.
    pub(crate) fn toggle(&mut self, value: Option<String>) {
        match self.values.iter().position(|v| *v == value) {
            Some(at) => {
                self.values.remove(at);
            }
            None => self.values.push(value),
        }
    }
}

/// Every `$name` outside strings, quoted identifiers and comments, in order.
/// `$1`-style positional parameters are not names and are left alone.
pub(crate) fn placeholders(sql: &str) -> Vec<Placeholder> {
    let bytes = sql.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(end) = crate::sql::quoted_or_comment_end(sql, i) {
            i = end;
        } else if bytes[i] == b'$'
            && crate::sql::token_start(sql, i)
            && bytes
                .get(i + 1)
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        {
            let start = i;
            i += 2;
            while bytes
                .get(i)
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
            {
                i += 1;
            }
            found.push(Placeholder {
                name: sql[start + 1..i].to_owned(),
                range: start..i,
            });
        } else {
            i += 1;
        }
    }
    found
}

/// `sql` with each `$name` replaced: by its predicate when `predicates` has
/// one for that name, by `TRUE` when it does not.
pub(crate) fn apply(sql: &str, predicates: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut last = 0;
    for placeholder in placeholders(sql) {
        out.push_str(&sql[last..placeholder.range.start]);
        match predicates.get(&placeholder.name) {
            Some(predicate) => out.push_str(predicate),
            None => out.push_str("TRUE"),
        }
        last = placeholder.range.end;
    }
    out.push_str(&sql[last..]);
    out
}

/// `sql` as it runs with nothing picked: every placeholder `TRUE`. What the
/// read-only check judges.
pub(crate) fn neutral(sql: &str) -> String {
    apply(sql, &HashMap::new())
}

/// What each filter `query` reads stands for, by name: a pick's predicate —
/// except a filter picked on a plot this very query draws, which would
/// otherwise narrow the plot down to the one value just clicked — or a typed
/// filter's text, as `typed` has it or else its `default`, read at `clock`.
/// A filter with neither is left out, and reads `TRUE`.
///
/// Typed text is read here, when the query runs, not when it was typed: a
/// run after midnight reads "today" as the new day.
pub(crate) fn predicates_for(
    spec: &Spec,
    query: &Query,
    picks: &HashMap<String, Pick>,
    typed: &HashMap<String, String>,
    clock: &Clock,
) -> HashMap<String, String> {
    spec.filters_of(query)
        .into_iter()
        .filter_map(|filter| {
            let predicate = match &filter.typed {
                Some(kind) => {
                    let text = typed.get(&filter.name).or(kind.default.as_ref())?;
                    // Text is shown to parse before it is kept, and a default
                    // when the file is read; one that does not filters nothing.
                    expression::predicate(kind.kind, &filter.column_sql(), text, clock).ok()?
                }
                None => {
                    let picking = spec.plots.iter().find(|plot| plot.name == filter.plot);
                    if picking.is_some_and(|plot| plot.query == query.name) {
                        return None;
                    }
                    let pick = picks.get(&filter.name)?;
                    // The column is the spec's as it stands, not as it was
                    // clicked.
                    Pick {
                        column: filter.column.clone(),
                        values: pick.values.clone(),
                    }
                    .predicate_on(&filter.column_sql())
                }
            };
            Some((filter.name.clone(), predicate))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(sql: &str) -> Vec<String> {
        placeholders(sql).into_iter().map(|p| p.name).collect()
    }

    #[test]
    fn placeholders_are_found_outside_strings_and_comments() {
        assert_eq!(
            neutral("FROM a$tag$b WHERE $1 = price$usd AND $region"),
            "FROM a$tag$b WHERE $1 = price$usd AND TRUE"
        );
        assert_eq!(
            names("SELECT * FROM t WHERE $channel AND ($region OR x = 1)"),
            ["channel", "region"]
        );
        assert_eq!(
            names("SELECT '$not', \"$nor\", $$ $body $$, $t$ $x $t$ -- $no\n/* $none */ FROM t WHERE $yes"),
            ["yes"]
        );
        assert_eq!(names("SELECT 'it''s $x' WHERE $ok"), ["ok"]);
        assert_eq!(
            names("SELECT\u{2003}$数据$ $hidden $数据$ WHERE\u{00a0}$region"),
            ["region"]
        );
        assert_eq!(
            names(concat!("SELECT\u{2003}", r"E'it\'s $hidden' WHERE $ok")),
            ["ok"]
        );
        assert!(names("SELECT 城市$tag$值, a\u{1680}$hidden").is_empty());
        // Positional parameters and a lone dollar are not filters.
        assert!(names("SELECT $1, $ FROM t").is_empty());
    }

    #[test]
    fn nothing_picked_is_true_and_a_pick_is_a_quoted_comparison() {
        let sql = "FROM t WHERE $channel AND $day";
        assert_eq!(neutral(sql), "FROM t WHERE TRUE AND TRUE");
        let mut picks = HashMap::new();
        picks.insert(
            "channel".to_string(),
            Pick {
                column: "Sales \"Channel\"".into(),
                values: vec![Some("it's".into())],
            },
        );
        picks.insert(
            "day".to_string(),
            Pick {
                column: "day".into(),
                values: vec![None],
            },
        );
        let predicates = picks
            .iter()
            .map(|(name, pick)| (name.clone(), pick.predicate()))
            .collect();
        assert_eq!(
            apply(sql, &predicates),
            "FROM t WHERE (\"Sales \"\"Channel\"\"\" = 'it''s') \
             AND (\"day\" IS NULL)"
        );
    }

    #[test]
    fn a_pick_of_several_values_reads_any_of_them() {
        let mut pick = Pick {
            column: "kind".into(),
            values: vec![Some("api".into())],
        };
        pick.toggle(Some("o'web".into()));
        assert_eq!(pick.predicate(), "(\"kind\" IN ('api', 'o''web'))");
        pick.toggle(None);
        pick.toggle(Some("api".into()));
        assert_eq!(
            pick.values,
            [Some("o'web".to_string()), None],
            "a value toggled twice is out again"
        );
        assert_eq!(
            pick.predicate(),
            "(\"kind\" = 'o''web' OR \"kind\" IS NULL)"
        );
        pick.toggle(Some("o'web".into()));
        assert_eq!(pick.predicate(), "(\"kind\" IS NULL)");
    }

    #[test]
    fn several_values_select_their_rows_and_nulls_when_asked() {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        let count = |values: Vec<Option<&str>>| -> i64 {
            let predicate = Pick {
                column: "x".into(),
                values: values.into_iter().map(|v| v.map(String::from)).collect(),
            }
            .predicate();
            conn.query_row(
                &format!(
                    "SELECT count(*) FROM (VALUES (1), (2), (3), (NULL::INTEGER)) AS t(x) \
                     WHERE {predicate}"
                ),
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(count(vec![Some("1"), Some("3")]), 2);
        assert_eq!(count(vec![Some("1"), None]), 2);
        assert_eq!(count(vec![Some("1"), Some("2"), None]), 3);
    }

    /// The grid shows both as NULL, and they are different rows.
    #[test]
    fn a_picked_null_and_the_text_null_select_their_own_rows() {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        let count = |value: Option<&str>| -> i64 {
            let predicate = Pick {
                column: "x".into(),
                values: vec![value.map(String::from)],
            }
            .predicate();
            conn.query_row(
                &format!(
                    "SELECT count(*) FROM (VALUES (NULL::VARCHAR), ('NULL'), ('ok')) AS t(x) \
                     WHERE {predicate}"
                ),
                [],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(count(None), 1);
        assert_eq!(count(Some("NULL")), 1);
        assert_eq!(count(Some("ok")), 1);
    }

    /// From a real result to the pick: the marker is what says which it was.
    #[test]
    fn a_result_says_which_cells_are_sql_null() {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        let crate::compute::query::QueryOutcome::Rows(result) = crate::compute::query::run_of(
            &conn,
            "SELECT * FROM (VALUES (1, NULL::VARCHAR), (2, 'NULL'), (3, 'ok')) AS t(n, x) ORDER BY n",
        )
        .unwrap() else {
            panic!("a SELECT returns rows");
        };
        assert_eq!(result.rows[0][1], "NULL");
        assert_eq!(result.rows[1][1], "NULL");
        assert!(result.is_sql_null(0, 1));
        assert!(!result.is_sql_null(1, 1));
        assert!(!result.is_sql_null(2, 1));
    }

    #[test]
    fn an_unterminated_string_ends_the_scan_without_panicking() {
        assert!(names("SELECT 'open $x").is_empty());
        assert!(names("SELECT /* open $x").is_empty());
        assert!(names("SELECT $$ open $x").is_empty());
        assert_eq!(names("SELECT $x"), ["x"]);
    }
}
