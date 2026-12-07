//! Cross-filter `$name` placeholder scanning and safe SQL predicate substitution.

use std::collections::HashMap;
use std::ops::Range;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Placeholder {
    pub name: String,
    pub range: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pick {
    pub column: String,
    pub value: Option<String>,
}

impl Pick {
    pub(crate) fn predicate(&self) -> String {
        let col = format!("\"{}\"", self.column.replace('"', "\"\""));
        match &self.value {
            // Grid shows SQL NULL and literal 'NULL' alike; cast keeps non-text columns legal.
            None => format!("({col} IS NULL OR CAST({col} AS VARCHAR) = 'NULL')"),
            Some(value) => format!("({col} = '{}')", value.replace('\'', "''")),
        }
    }
}

/// Skip a quoted SQL literal (`'...'`, `"..."`, or `E'...'` when `backslash` is true).
fn skip_sql_quote(bytes: &[u8], mut i: usize, quote: u8, backslash: bool) -> usize {
    while i < bytes.len() {
        if backslash && bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == quote {
            if bytes.get(i + 1) == Some(&quote) {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    i
}

/// Find every `$name` outside string literals, quoted identifiers, comments, and dollar-quoted strings.
pub(crate) fn placeholders(sql: &str) -> Vec<Placeholder> {
    let bytes = sql.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let is_word_char = |b: u8| ident(b) || b == b'$' || b >= 0x80;
    while i < bytes.len() {
        match bytes[i] {
            // DuckDB / PostgreSQL escape string `E'...'` / `e'...'` (not tail of an identifier).
            b'E' | b'e'
                if bytes.get(i + 1) == Some(&b'\'') && (i == 0 || !is_word_char(bytes[i - 1])) =>
            {
                i = skip_sql_quote(bytes, i + 2, b'\'', true);
            }
            quote @ (b'\'' | b'"') => i = skip_sql_quote(bytes, i + 1, quote, false),
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                i = sql[i..].find('\n').map_or(bytes.len(), |end| i + end + 1);
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                // DuckDB / PostgreSQL block comments nest.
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
                let valid_tag = end == start + 1 || !bytes[start + 1].is_ascii_digit();
                if bytes.get(end) == Some(&b'$') && valid_tag {
                    let close = format!("{}$", &sql[start..end]);
                    i = sql[end + 1..]
                        .find(&close)
                        .map_or(bytes.len(), |at| end + 1 + at + close.len());
                } else if end > start + 1
                    && !bytes[start + 1].is_ascii_digit()
                    && (start == 0 || !is_word_char(bytes[start - 1]))
                {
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

pub(crate) fn apply(sql: &str, picks: &HashMap<String, Pick>) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut last = 0;
    for ph in placeholders(sql) {
        out.push_str(&sql[last..ph.range.start]);
        match picks.get(&ph.name) {
            Some(pick) => out.push_str(&pick.predicate()),
            None => out.push_str("TRUE"),
        }
        last = ph.range.end;
    }
    out.push_str(&sql[last..]);
    out
}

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
        assert_eq!(
            names("SELECT /* /* $no */ $still_no */ 1 WHERE $yes"),
            ["yes"]
        );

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
