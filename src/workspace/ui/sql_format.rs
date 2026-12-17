//! The editor's Format button: SQL laid out again, and nothing else changed.
//!
//! `sqlformat` knows SQL in general, and takes apart what is DuckDB's own:
//! `0x1F` came back as `0 x1F`, the number 0 named x1F, and a `$$ … $$` string
//! with line breaks it did not have. So what it would break is hidden from it,
//! and what it hands back is read against what went in, token by token.

use crate::sql::{comment_end, identifier_char, quoted_or_comment_end, sql_space, token_start};

/// Operators of more than one character, the longer before the shorter they
/// begin with. One taken apart is another statement; two single ones (`=-1`)
/// may be.
const OPERATORS: &[&str] = &[
    "!~~*", "->>", "~~*", "!~~", "!~*", "<=>", "<->", "::", "||", "//", "**", "<=", ">=", "<>",
    "!=", "==", ":=", "=>", "->", "&&", "@>", "<@", "^@", "<<", ">>", "~~", "!~", "~*",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Space,
    Comment,
    /// A quoted string or name: its text is its value.
    Quoted,
    /// What `sqlformat` takes apart: `e'…'`, `$$…$$`, `0x1F`, `.5`.
    Fragile,
    /// A name, a keyword, a number or an operator.
    Plain,
}

/// `sql` laid out, or `None` when that would change what it says.
pub(crate) fn format(sql: &str) -> Option<String> {
    // A dot command ends with its line, which laying it out would move.
    let pieces = crate::compute::script::split(sql);
    if pieces
        .iter()
        .any(|piece| piece.kind != crate::compute::script::PieceKind::Sql)
    {
        return None;
    }
    let (hidden, fragile) = hide(sql);
    let mut formatted = sqlformat::format(
        &hidden,
        &sqlformat::QueryParams::None,
        &sqlformat::FormatOptions {
            indent: sqlformat::Indent::Spaces(2),
            uppercase: Some(true),
            ..Default::default()
        },
    );
    for (name, text) in fragile {
        formatted = formatted.replacen(&name, text, 1);
    }
    (said(&formatted) == said(sql)).then_some(formatted)
}

/// `sql` with each fragile token under a name that is nowhere in it, and
/// those tokens by their names.
fn hide(sql: &str) -> (String, Vec<(String, &str)>) {
    let mut prefix = "fragile".to_string();
    while sql.contains(&prefix) {
        prefix.push('_');
    }
    let mut hidden = String::with_capacity(sql.len());
    let mut fragile = Vec::new();
    for (kind, text) in tokens(sql) {
        if kind == Kind::Fragile {
            // Ended by a letter, so that no name begins another.
            let name = format!("{prefix}{}x", fragile.len());
            hidden.push_str(&name);
            fragile.push((name, text));
        } else {
            hidden.push_str(text);
        }
    }
    (hidden, fragile)
}

/// What `sql` says, whatever its layout and the case of its names.
fn said(sql: &str) -> Vec<String> {
    tokens(sql)
        .into_iter()
        .filter_map(|(kind, text)| match kind {
            Kind::Space => None,
            // Laid out with the rest.
            Kind::Comment => Some(text.split_whitespace().collect::<Vec<_>>().join(" ")),
            Kind::Quoted | Kind::Fragile => Some(text.to_string()),
            Kind::Plain => Some(text.to_lowercase()),
        })
        .collect()
}

fn tokens(sql: &str) -> Vec<(Kind, &str)> {
    let mut found: Vec<(Kind, &str)> = Vec::new();
    let mut at = 0;
    while at < sql.len() {
        // What a `.5` would be part of, after a name or a closing bracket.
        let after_value = sql[..at]
            .chars()
            .next_back()
            .is_some_and(|ch| identifier_char(ch) || matches!(ch, '"' | ')' | ']'));
        let (kind, len) = token(sql, at, after_value);
        found.push((kind, &sql[at..at + len]));
        at += len;
    }
    found
}

/// The token at `at`: its kind, and its length in bytes.
fn token(sql: &str, at: usize, after_value: bool) -> (Kind, usize) {
    let rest = &sql[at..];
    let run = |from: usize, of: fn(char) -> bool| {
        from + rest[from..]
            .find(|ch: char| !of(ch))
            .unwrap_or(rest.len() - from)
    };
    let space = |ch: char| sql_space(ch) || ch.is_whitespace();
    let mut chars = rest.chars();
    let first = chars.next().unwrap_or_default();
    let second = chars.next();

    if space(first) {
        return (
            Kind::Space,
            rest.find(|ch| !space(ch)).unwrap_or(rest.len()),
        );
    }
    if let Some(end) = comment_end(sql, at) {
        return (Kind::Comment, end - at);
    }
    // `e'…'`, and `x'…'` and `b'…'`, whose quotes end as a plain string's do.
    if first.is_ascii_alphabetic() && second == Some('\'') && token_start(sql, at) {
        let end = quoted_or_comment_end(sql, at).or_else(|| quoted_or_comment_end(sql, at + 1));
        return (Kind::Fragile, end.map_or(rest.len(), |end| end - at));
    }
    if let Some(end) = quoted_or_comment_end(sql, at) {
        let kind = if first == '$' {
            Kind::Fragile
        } else {
            Kind::Quoted
        };
        return (kind, end - at);
    }
    let digit = |ch: Option<char>| ch.is_some_and(|ch| ch.is_ascii_digit());
    if digit(Some(first)) || (first == '.' && digit(second) && !after_value) {
        let mut end = run(0, |ch| identifier_char(ch) || ch == '.');
        // `1e-5`, where `0x1e-5` is a subtraction.
        let exponent = rest[..end].ends_with(['e', 'E'])
            && rest[..end - 1]
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.' || byte == b'_');
        if exponent && rest[end..].starts_with(['+', '-']) {
            end = run(end + 1, |ch| ch.is_ascii_digit());
        }
        // `12` and `1.5` are safe; `.5` and `1e-5` are not.
        let plain = digit(Some(first))
            && rest[..end]
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.');
        let kind = if plain { Kind::Plain } else { Kind::Fragile };
        return (kind, end);
    }
    if identifier_char(first) {
        return (Kind::Plain, run(0, identifier_char));
    }
    let operator = OPERATORS.iter().find(|op| rest.starts_with(**op));
    (
        Kind::Plain,
        operator.map_or(first.len_utf8(), |op| op.len()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::literal;

    /// Read by DuckDB's own parser: the same tree, positions and the case of
    /// names aside.
    fn tree(conn: &duckdb::Connection, sql: &str) -> String {
        let json: String = conn
            .query_row(
                &format!(
                    "SELECT json_serialize_sql({}::VARCHAR)::VARCHAR",
                    literal(sql)
                ),
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!json.contains("\"error\":true"), "{json}\n{sql}");
        fn strip(value: &mut serde_json::Value) {
            match value {
                serde_json::Value::Object(map) => {
                    map.retain(|key, _| !key.contains("location"));
                    map.values_mut().for_each(strip);
                }
                serde_json::Value::Array(list) => list.iter_mut().for_each(strip),
                _ => {}
            }
        }
        let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
        strip(&mut value);
        value.to_string().to_lowercase()
    }

    #[test]
    fn duckdb_reads_the_same_query_after_formatting() {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        for sql in [
            "select 0x1F, 0b101, 1_000, 1e-5, 1.5E+3, .5, t.a from t",
            r"select e'\n', E'it\'s', x'AB' as blob, 'it''s'",
            "select $$ raw 'text' -- not a comment $$, $tag$ two\n  lines $tag$",
            "select a,b from t where x=-1 and y in (1,2,3) group by all order by 1 desc limit 10",
            "from 'orders.csv' select region, sum(amount) as total group by region",
            "select * exclude (a) replace (b+1 as b) from read_csv('x.csv', header=true)",
            "select {'a': 1, 'b': [1,2]} as s, list_transform([1,2], x -> x+1), t['k'], 10//3, a::varchar, b[1:2] from t",
            "with c as (select 1 as x) select x, row_number() over (partition by x order by x) as rn from c qualify rn = 1",
            "-- note\nselect count(*) filter (where a) from t /* two\n   lines */",
            "select a from t where c ->> '$.x' = 'y' and d @> [1] and e ^@ 'p' and f !~~ 'q' and g ~~* 'r'",
            "select columns('a.*') from t; select '中文' as 名称 from 表 where \"A b\" != 1",
            "select a - -1, a--1\n from t",
            "select * from t where d between date '2024-01-01' and current_date - interval 3 day",
        ] {
            let formatted = format(sql).unwrap_or_else(|| panic!("not formatted: {sql}"));
            assert_eq!(tree(&conn, &formatted), tree(&conn, sql), "{formatted}");
            let again = format(&formatted).expect("formatted once, it formats again");
            assert_eq!(tree(&conn, &again), tree(&conn, sql), "{again}");
        }
    }

    #[test]
    fn fragile_literals_keep_their_text_where_they_stood() {
        assert_eq!(
            format("select 0x1F, e'\\n', $$ a\n b $$ from t").unwrap(),
            "SELECT\n  0x1F,\n  e'\\n',\n  $$ a\n b $$\nFROM\n  t"
        );
        // A name the hiding would use is already taken.
        assert_eq!(
            format("select fragile0x, 0x1F").unwrap(),
            "SELECT\n  fragile0x,\n  0x1F"
        );
    }

    #[test]
    fn tokens_taken_apart_or_run_together_are_noticed() {
        for (one, other) in [
            ("0x1F", "0 x1F"),
            ("e'a'", "e 'a'"),
            ("a ->> b", "a - >> b"),
            ("- -1", "--1"),
            ("1e-5", "1e - 5"),
            ("'a  b'", "'a b'"),
            ("\"A\"", "\"a\""),
            ("a b", "ab"),
        ] {
            assert_ne!(said(one), said(other), "{one} / {other}");
        }
        assert_eq!(said("select a=-1"), said("SELECT\n  a = -1"));
    }

    #[test]
    fn a_script_with_dot_commands_is_left_alone() {
        assert_eq!(format(".tables\nselect 1"), None);
    }
}
