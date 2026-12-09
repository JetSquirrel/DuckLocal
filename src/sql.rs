//! Text spliced into DuckDB SQL. Every name or value the app builds into a
//! statement goes through one of these, so the escaping is written, and
//! reviewed, in one place.

/// `name` as a double-quoted identifier: a table, view, column, schema or
/// database, whatever its case or characters.
pub(crate) fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// `text` as a single-quoted string literal: a path, a pattern, a value.
pub(crate) fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// Whitespace recognized by DuckDB's SQL scanner and Parser::StripUnicodeSpaces.
/// Some zero-width spaces are accepted, while U+1680 is an identifier character.
pub(crate) fn sql_space(ch: char) -> bool {
    matches!(ch, ' ' | '\t'..='\r' | '\u{00a0}' | '\u{2000}'..='\u{200b}' |
        '\u{202f}' | '\u{205f}' | '\u{2060}' | '\u{3000}' | '\u{feff}')
}

/// Whether a dollar or escape-string prefix starts a token instead of continuing an identifier.
pub(crate) fn token_start(sql: &str, at: usize) -> bool {
    !sql[..at].chars().next_back().is_some_and(identifier_char)
}

pub(crate) fn identifier_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$') || (!ch.is_ascii() && !sql_space(ch))
}

pub(crate) fn comment_end(sql: &str, i: usize) -> Option<usize> {
    let bytes = sql.as_bytes();
    match bytes.get(i..i + 2)? {
        b"--" => Some(sql[i..].find('\n').map_or(bytes.len(), |n| i + n + 1)),
        b"/*" => Some(skip_block_comment(bytes, i)),
        _ => None,
    }
}

/// End of a literal, quoted identifier or comment beginning at byte `i`.
pub(crate) fn quoted_or_comment_end(sql: &str, i: usize) -> Option<usize> {
    let bytes = sql.as_bytes();
    match bytes[i] {
        b'-' | b'/' => comment_end(sql, i),
        quote @ (b'\'' | b'"') => Some(skip_quoted(sql, i, quote, false)),
        b'e' | b'E' if bytes.get(i + 1) == Some(&b'\'') && token_start(sql, i) => {
            Some(skip_quoted(sql, i + 1, b'\'', true))
        }
        b'$' if token_start(sql, i) => {
            let tag = dollar_tag(&sql[i..])?;
            let body = i + tag.len();
            Some(
                sql[body..]
                    .find(tag)
                    .map_or(bytes.len(), |n| body + n + tag.len()),
            )
        }
        _ => None,
    }
}

fn skip_block_comment(bytes: &[u8], start: usize) -> usize {
    let (mut depth, mut i) = (1usize, start + 2);
    while i + 1 < bytes.len() {
        match &bytes[i..i + 2] {
            b"/*" => {
                depth += 1;
                i += 2;
            }
            b"*/" => {
                depth -= 1;
                i += 2;
                if depth == 0 {
                    return i;
                }
            }
            _ => i += 1,
        }
    }
    bytes.len()
}

fn skip_quoted(script: &str, start: usize, quote: u8, allow_backslash: bool) -> usize {
    let bytes = script.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        if allow_backslash && bytes[i] == b'\\' {
            i += 1 + script[i + 1..].chars().next().map_or(0, char::len_utf8);
        } else if bytes[i] == quote {
            if bytes.get(i + 1) == Some(&quote) {
                i += 2;
            } else {
                return i + 1;
            }
        } else {
            i += 1;
        }
    }
    bytes.len()
}

fn dollar_tag(text: &str) -> Option<&str> {
    let rest = &text[1..];
    let len = rest
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || !b.is_ascii())
        .count();
    if rest.as_bytes().get(len) != Some(&b'$')
        || rest.as_bytes().first().is_some_and(u8::is_ascii_digit)
    {
        return None;
    }
    Some(&text[..len + 2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_double_their_quotes() {
        assert_eq!(ident("orders"), "\"orders\"");
        assert_eq!(ident("order items"), "\"order items\"");
        assert_eq!(ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(ident(""), "\"\"");
    }

    #[test]
    fn literals_double_their_quotes() {
        assert_eq!(literal("data.csv"), "'data.csv'");
        assert_eq!(literal("O'Brien's.csv"), "'O''Brien''s.csv'");
        assert_eq!(literal("say \"hi\""), "'say \"hi\"'");
        assert_eq!(literal(""), "''");
    }

    #[test]
    fn duckdb_reads_back_what_was_quoted() {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        let name = "it's a \"view\"";
        let value = "O'Brien \"Jr\"";
        conn.execute_batch(&format!(
            "CREATE VIEW {} AS SELECT {} AS v",
            ident(name),
            literal(value)
        ))
        .unwrap();
        let back: String = conn
            .query_row(&format!("SELECT v FROM {}", ident(name)), [], |r| r.get(0))
            .unwrap();
        assert_eq!(back, value);
    }
}
