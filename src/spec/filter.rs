//! `filter` blocks: a click on one plot narrows the queries of the others.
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

use std::collections::HashMap;
use std::ops::Range;

/// One `$name` in a query's SQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Placeholder {
    pub name: String,
    /// Byte range of the whole `$name`, dollar included.
    pub range: Range<usize>,
}

/// A value picked on a plot, for the queries that name its filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pick {
    /// The column the predicate compares, as named on the filter.
    pub column: String,
    /// The cell as the result grid shows it; `None` is a cell showing NULL.
    pub value: Option<String>,
}

impl Pick {
    /// The predicate that stands in for the placeholder.
    pub(crate) fn predicate(&self) -> String {
        let column = format!("\"{}\"", self.column.replace('"', "\"\""));
        match &self.value {
            // The grid shows SQL NULL and the text 'NULL' alike, so a cell
            // showing NULL matches either; the cast keeps the comparison
            // legal for a column that is not text.
            None => format!("({column} IS NULL OR CAST({column} AS VARCHAR) = 'NULL')"),
            Some(value) => format!("({column} = '{}')", value.replace('\'', "''")),
        }
    }
}

/// Every `$name` outside strings, quoted identifiers and comments, in order.
/// `$1`-style positional parameters are not names and are left alone.
pub(crate) fn placeholders(sql: &str) -> Vec<Placeholder> {
    let bytes = sql.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let is_word_char = |b: u8| ident(b) || b == b'$' || b >= 0x80;
    while i < bytes.len() {
        match bytes[i] {
            // DuckDB / PostgreSQL escape string literal: `E'...'` or `e'...'`,
            // where `\'`, `\\`, and `''` stay inside the literal. Only matches
            // when `E`/`e` is not the tail of an identifier.
            b'E' | b'e'
                if bytes.get(i + 1) == Some(&b'\'')
                    && (i == 0 || !is_word_char(bytes[i - 1])) =>
            {
                i += 2;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(bytes.len());
                        continue;
                    }
                    if bytes[i] == b'\'' {
                        if bytes.get(i + 1) == Some(&b'\'') {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            quote @ (b'\'' | b'"') => {
                // A doubled quote inside is an escaped one; either way the
                // scan resumes after the closing quote.
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == quote {
                        if bytes.get(i + 1) == Some(&quote) {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                i = sql[i..].find('\n').map_or(bytes.len(), |end| i + end + 1);
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                // DuckDB / PostgreSQL block comments nest: `/* /* ... */ */`.
                let mut depth = 1usize;
                i += 2;
                while i < bytes.len() && depth > 0 {
                    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                        depth += 1;
                        i += 2;
                    } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            b'$' => {
                let start = i;
                let mut end = i + 1;
                while end < bytes.len() && ident(bytes[end]) {
                    end += 1;
                }
                let tag = &sql[start..end];
                if bytes.get(end) == Some(&b'$') {
                    // `$$ … $$` or `$tag$ … $tag$`: a string; skip past its end.
                    let close = format!("{tag}$");
                    i = sql[end + 1..]
                        .find(&close)
                        .map_or(bytes.len(), |at| end + 1 + at + close.len());
                } else if end > start + 1 && !bytes[start + 1].is_ascii_digit() {
                    found.push(Placeholder {
                        name: sql[start + 1..end].to_string(),
                        range: start..end,
                    });
                    i = end;
                } else {
                    i = end.max(start + 1);
                }
            }
            _ => i += 1,
        }
    }
    found
}

/// `sql` with each `$name` replaced: by the picked value's predicate when
/// `picks` has one for that name, by `TRUE` when it does not.
pub(crate) fn apply(sql: &str, picks: &HashMap<String, Pick>) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut last = 0;
    for placeholder in placeholders(sql) {
        out.push_str(&sql[last..placeholder.range.start]);
        match picks.get(&placeholder.name) {
            Some(pick) => out.push_str(&pick.predicate()),
            None => out.push_str("TRUE"),
        }
        last = placeholder.range.end;
    }
    out.push_str(&sql[last..]);
    out
}

/// `sql` as it runs with nothing picked: every placeholder `TRUE`. What the
/// read-only check and `check` judge.
pub(crate) fn neutral(sql: &str) -> String {
    apply(sql, &HashMap::new())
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
            names("SELECT * FROM t WHERE $channel AND ($region OR x = 1)"),
            ["channel", "region"]
        );
        assert_eq!(
            names("SELECT '$not', \"$nor\", $$ $body $$, $t$ $x $t$ -- $no\n/* $none */ FROM t WHERE $yes"),
            ["yes"]
        );
        assert_eq!(names("SELECT 'it''s $x' WHERE $ok"), ["ok"]);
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
                value: Some("it's".into()),
            },
        );
        picks.insert(
            "day".to_string(),
            Pick {
                column: "day".into(),
                value: None,
            },
        );
        assert_eq!(
            apply(sql, &picks),
            "FROM t WHERE (\"Sales \"\"Channel\"\"\" = 'it''s') \
             AND (\"day\" IS NULL OR CAST(\"day\" AS VARCHAR) = 'NULL')"
        );
    }

    #[test]
    fn an_unterminated_string_ends_the_scan_without_panicking() {
        assert!(names("SELECT 'open $x").is_empty());
        assert!(names("SELECT E'open \\' $x").is_empty());
        assert!(names("SELECT E'trailing \\").is_empty());
        assert!(names("SELECT /* open $x").is_empty());
        assert!(names("SELECT /* /* nested */ open $x").is_empty());
        assert!(names("SELECT $$ open $x").is_empty());
        assert_eq!(names("SELECT $x"), ["x"]);
    }

    #[test]
    fn escape_strings_and_nested_block_comments_do_not_leak_placeholders() {
        // Attack payload: `$f` inside DuckDB `E'...'` after `\'` must stay literal.
        assert!(names(r"SELECT E'\' $f '").is_empty());
        assert!(names(r"SELECT e'\' $f '").is_empty());
        // Escaped backslash before closing quote ends the literal; `$f` after it IS real.
        assert_eq!(names(r"SELECT E'\\' WHERE $f"), ["f"]);
        assert_eq!(names(r"SELECT e'it\'s $no' WHERE $yes"), ["yes"]);
        assert_eq!(names(r"SELECT E'it''s $no' WHERE $yes"), ["yes"]);
        // Attack payload: `$f` inside nested block comment must stay commented out.
        assert!(names("SELECT /* /* */ $f */ 1").is_empty());
        assert!(names("SELECT /* /* /* */ */ $f */ 1").is_empty());
        assert_eq!(names("SELECT /* /* $no */ $still_no */ 1 WHERE $yes"), ["yes"]);

        // Applying a malicious pick must leave both payloads completely untouched.
        let mut picks = HashMap::new();
        picks.insert(
            "f".to_string(),
            Pick {
                column: "x".into(),
                value: Some("'; DROP TABLE victim; SELECT '".into()),
            },
        );
        let escape_payload = r"SELECT E'\' $f '";
        assert_eq!(apply(escape_payload, &picks), escape_payload);
        let comment_payload = "SELECT /* /* */ $f */ 1";
        assert_eq!(apply(comment_payload, &picks), comment_payload);
    }
}
