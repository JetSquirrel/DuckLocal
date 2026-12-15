//! SQL highlighting that reads DuckDB's SQL rather than the grammar's.
//!
//! The editor's stock SQL highlighting is the `tree-sitter-sequel` grammar,
//! which is a generic SQL. Two places it reads DuckDB wrong:
//!
//! - A double-quoted name is a *literal* to it, so `WHERE level = "error"`
//!   colours `"error"` as a string. In DuckDB it is a column name, and that
//!   query fails — the colour says the opposite of what DuckDB will do.
//! - It has no FROM-first queries (`FROM t;`, `FROM t WHERE …`), so such a
//!   statement is one parse error and comes out with no colour at all.
//!
//! This highlighter runs the same grammar, so a statement it reads is
//! coloured exactly as before, and then mends both: a double-quoted name
//! loses the string colour, and inside what the grammar could not parse a
//! small scanner colours keywords, strings, numbers, comments and the names
//! after `FROM` / `JOIN` the way the grammar would have.

use std::ops::Range;
use std::rc::Rc;

use gpui_kit::component::highlighter::SyntaxHighlighter;
use gpui_kit::component::input::{
    EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter,
    InputHighlighterFactory, Rope,
};
use gpui_kit::{Context, HighlightStyle, SharedString, Window};

/// The editor language the highlighter answers for.
const LANGUAGE: &str = "sql";

/// The factory a SQL editor installs, before it first draws: `sql` gets this
/// highlighter, anything else none.
pub fn factory() -> InputHighlighterFactory {
    Rc::new(|language| {
        (language == LANGUAGE).then(|| Box::new(SqlHighlighter::new()) as Box<dyn InputHighlighter>)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Word,
    /// `'…'`: a string.
    Str,
    /// `"…"`: a name.
    Quoted,
    Number,
    Comment,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Token {
    range: Range<usize>,
    kind: Kind,
    /// Precomputed highlight name when inside a parse error (`None` = plain).
    fallback: Option<&'static str>,
}

/// Words coloured as keywords where the grammar could not parse. Not the
/// whole language: the clauses and operators a statement is built from, so a
/// column that happens to share a rarer keyword's name stays plain.
const KEYWORDS: &[&str] = &[
    "all",
    "and",
    "anti",
    "any",
    "as",
    "asc",
    "asof",
    "attach",
    "between",
    "by",
    "case",
    "cast",
    "copy",
    "create",
    "cross",
    "cube",
    "delete",
    "desc",
    "describe",
    "detach",
    "distinct",
    "drop",
    "else",
    "end",
    "except",
    "exclude",
    "exists",
    "explain",
    "false",
    "filter",
    "first",
    "from",
    "full",
    "group",
    "having",
    "ilike",
    "in",
    "inner",
    "insert",
    "intersect",
    "interval",
    "into",
    "is",
    "join",
    "last",
    "lateral",
    "left",
    "like",
    "limit",
    "natural",
    "not",
    "null",
    "nulls",
    "offset",
    "on",
    "or",
    "order",
    "outer",
    "over",
    "partition",
    "pivot",
    "positional",
    "qualify",
    "recursive",
    "rename",
    "replace",
    "returning",
    "right",
    "rollup",
    "sample",
    "select",
    "semi",
    "set",
    "show",
    "summarize",
    "table",
    "then",
    "true",
    "union",
    "unpivot",
    "update",
    "using",
    "values",
    "view",
    "when",
    "where",
    "window",
    "with",
];

/// After these, a name is a table's, coloured as the grammar colours one.
const BEFORE_TABLE: &[&str] = &[
    "from",
    "join",
    "into",
    "update",
    "table",
    "describe",
    "summarize",
];

fn is_keyword(word: &str) -> bool {
    KEYWORDS.iter().any(|kw| word.eq_ignore_ascii_case(kw))
}

fn is_before_table(word: &str) -> bool {
    BEFORE_TABLE.iter().any(|kw| word.eq_ignore_ascii_case(kw))
}

/// The tokens of `sql` worth colouring, in order. Never fails: an unclosed
/// string or comment runs to the end, as it does while being typed.
fn scan(sql: &str) -> Vec<Token> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut ix = 0;
    let mut after_table_word = false;
    // Through the closing `quote`, a doubled one being an escaped quote.
    let quoted_end = |from: usize, quote: u8| {
        let mut at = from + 1;
        while at < bytes.len() {
            if bytes[at] == quote {
                if bytes.get(at + 1) == Some(&quote) {
                    at += 2;
                    continue;
                }
                return at + 1;
            }
            at += 1;
        }
        bytes.len()
    };
    while ix < bytes.len() {
        let b = bytes[ix];
        let (end, kind) = match b {
            b'-' if bytes.get(ix + 1) == Some(&b'-') => {
                let end = bytes[ix..]
                    .iter()
                    .position(|&b| b == b'\n')
                    .map_or(bytes.len(), |n| ix + n);
                (end, Some(Kind::Comment))
            }
            b'/' if bytes.get(ix + 1) == Some(&b'*') => {
                let end = sql[ix + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |n| ix + 2 + n + 2);
                (end, Some(Kind::Comment))
            }
            b'\'' => (quoted_end(ix, b'\''), Some(Kind::Str)),
            b'"' => (quoted_end(ix, b'"'), Some(Kind::Quoted)),
            b'0'..=b'9' => {
                let mut end = ix + 1;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'.')
                {
                    end += 1;
                }
                (end, Some(Kind::Number))
            }
            b if b.is_ascii_alphabetic() || b == b'_' || b >= 0x80 => {
                let mut end = ix + 1;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric()
                        || bytes[end] == b'_'
                        || bytes[end] >= 0x80)
                {
                    end += 1;
                }
                (end, Some(Kind::Word))
            }
            _ => (ix + 1, None),
        };
        if let Some(kind) = kind {
            let fallback = match kind {
                Kind::Comment => Some("comment"),
                Kind::Str => Some("string"),
                Kind::Number => Some("number"),
                Kind::Quoted => after_table_word.then_some("type"),
                Kind::Word => {
                    let word = &sql[ix..end];
                    if is_keyword(word) {
                        Some("keyword")
                    } else if after_table_word {
                        Some("type")
                    } else {
                        None
                    }
                }
            };
            after_table_word = match kind {
                Kind::Word => is_before_table(&sql[ix..end]),
                Kind::Comment => after_table_word,
                _ => false,
            };
            tokens.push(Token {
                range: ix..end,
                kind,
                fallback,
            });
        }
        ix = end;
    }
    tokens
}

/// The byte ranges the grammar could not parse.
fn error_ranges(tree: &tree_sitter::Tree) -> Vec<Range<usize>> {
    fn collect(node: tree_sitter::Node, out: &mut Vec<Range<usize>>) {
        if !node.has_error() {
            return;
        }
        if node.is_error() {
            out.push(node.byte_range());
            return;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            collect(child, out);
        }
    }
    let mut out = Vec::new();
    collect(tree.root_node(), &mut out);
    out
}

struct SqlHighlighter {
    inner: SyntaxHighlighter,
    tokens: Vec<Token>,
    errors: Vec<Range<usize>>,
}

impl SqlHighlighter {
    fn new() -> Self {
        Self {
            inner: SyntaxHighlighter::new(LANGUAGE),
            tokens: Vec::new(),
            errors: Vec::new(),
        }
    }

    fn refresh(&mut self, edit: Option<tree_sitter::InputEdit>, text: &Rope) {
        self.inner.update(edit, text, None);
        let text = text.to_string();
        self.tokens = scan(&text);
        self.errors = self.inner.tree().map(error_ranges).unwrap_or_default();
    }

    /// The styled pieces inside `range`, in order and disjoint.
    fn pieces(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        let string = resolver.style("string");
        let start_ix = self.tokens.partition_point(|t| t.range.end <= range.start);
        let end_ix =
            start_ix + self.tokens[start_ix..].partition_point(|t| t.range.start < range.end);
        let range_tokens = &self.tokens[start_ix..end_ix];

        let in_error = |piece: &Range<usize>| {
            self.errors
                .iter()
                .any(|error| error.start <= piece.start && piece.end <= error.end)
        };
        let is_quoted = |piece: &Range<usize>| {
            let ix = range_tokens.partition_point(|t| t.range.end <= piece.start);
            range_tokens.get(ix).is_some_and(|token| {
                token.kind == Kind::Quoted
                    && token.range.start <= piece.start
                    && piece.end <= token.range.end
            })
        };
        // The grammar's colours, less the string colour on a "name" and
        // anything it guessed inside what it could not parse.
        let mut pieces: Vec<(Range<usize>, HighlightStyle)> = self
            .inner
            .styles(range, resolver)
            .into_iter()
            .filter(|(piece, style)| *style != HighlightStyle::default() && piece.start < piece.end)
            .filter(|(piece, _)| !in_error(piece))
            .filter(|(piece, style)| Some(*style) != string || !is_quoted(piece))
            .collect();

        // Inside a parse error, the scanner's precomputed colours instead.
        // `token.fallback` already resolved `FROM` / `JOIN` context over the
        // whole text during `refresh()`, so `pieces()` only inspects tokens
        // overlapping `range`.
        if !self.errors.is_empty() {
            for token in range_tokens {
                if !in_error(&token.range) {
                    continue;
                }
                if let Some(style) = token.fallback.and_then(|name| resolver.style(name)) {
                    let start = token.range.start.max(range.start);
                    let end = token.range.end.min(range.end);
                    pieces.push((start..end, style));
                }
            }
        }
        pieces.sort_by_key(|(piece, _)| piece.start);
        pieces
    }
}

fn to_tree_sitter_edit(edit: InputEdit) -> tree_sitter::InputEdit {
    tree_sitter::InputEdit {
        start_byte: edit.start_byte,
        old_end_byte: edit.old_end_byte,
        new_end_byte: edit.new_end_byte,
        start_position: tree_sitter::Point::new(
            edit.start_position.row,
            edit.start_position.column,
        ),
        old_end_position: tree_sitter::Point::new(
            edit.old_end_position.row,
            edit.old_end_position.column,
        ),
        new_end_position: tree_sitter::Point::new(
            edit.new_end_position.row,
            edit.new_end_position.column,
        ),
    }
}

impl InputHighlighter for SqlHighlighter {
    fn language(&self) -> SharedString {
        LANGUAGE.into()
    }

    fn update(
        &mut self,
        edit: Option<InputEdit>,
        text: &Rope,
        _folding: bool,
        _window: &mut Window,
        _cx: &mut Context<EditorState>,
    ) {
        self.refresh(edit.map(to_tree_sitter_edit), text);
    }

    fn styles(
        &self,
        range: &Range<usize>,
        resolver: &dyn HighlightStyleResolver,
    ) -> Vec<(Range<usize>, HighlightStyle)> {
        // The editor wants the whole range covered: unstyled text in between.
        let pieces = self.pieces(range, resolver);
        let mut runs = Vec::with_capacity(pieces.len() * 2 + 1);
        let mut at = range.start;
        for (piece, style) in pieces {
            if piece.start < at {
                continue;
            }
            if piece.start > at {
                runs.push((at..piece.start, HighlightStyle::default()));
            }
            at = piece.end;
            runs.push((piece, style));
        }
        if at < range.end {
            runs.push((at..range.end, HighlightStyle::default()));
        }
        runs
    }

    /// Statements spanning three lines or more fold, as the stock SQL
    /// highlighter's do.
    fn fold_ranges(&self, _text: &Rope) -> Vec<FoldRange> {
        let Some(tree) = self.inner.tree() else {
            return Vec::new();
        };
        fn collect(node: tree_sitter::Node, ranges: &mut Vec<FoldRange>) {
            let start = node.start_position().row;
            let end = node.end_position().row;
            if end.saturating_sub(start) < 2 {
                return;
            }
            ranges.push(FoldRange::new(start, end));
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect(child, ranges);
            }
        }
        let root = tree.root_node();
        let mut ranges = Vec::new();
        let mut cursor = root.walk();
        for child in root.named_children(&mut cursor) {
            collect(child, &mut ranges);
        }
        ranges.sort_by_key(|range| range.start_line);
        ranges.dedup_by_key(|range| range.start_line);
        ranges
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{hsla, HighlightStyle};

    /// A resolver that gives each highlight name a colour of its own, so a
    /// run's colour says which name it was.
    struct Names;

    const NAMES: &[&str] = &["keyword", "string", "number", "comment", "type", "field"];

    impl HighlightStyleResolver for Names {
        fn style(&self, name: &str) -> Option<HighlightStyle> {
            let ix = NAMES
                .iter()
                .position(|n| name == *n || name.starts_with(&format!("{n}.")))?;
            Some(HighlightStyle {
                color: Some(hsla(ix as f32 / 10., 0.5, 0.5, 1.)),
                ..Default::default()
            })
        }
    }

    fn name_of(style: &HighlightStyle) -> Option<&'static str> {
        NAMES
            .iter()
            .copied()
            .find(|name| Names.style(name).as_ref() == Some(style))
    }

    /// The coloured pieces of `sql` as `(text, name)`.
    fn coloured(sql: &str) -> Vec<(String, &'static str)> {
        let mut highlighter = SqlHighlighter::new();
        highlighter.refresh(None, &Rope::from(sql));
        highlighter
            .styles(&(0..sql.len()), &Names)
            .into_iter()
            .filter_map(|(range, style)| name_of(&style).map(|name| (sql[range].to_string(), name)))
            .collect()
    }

    fn has(found: &[(String, &str)], text: &str, name: &str) -> bool {
        found.iter().any(|(t, n)| t == text && *n == name)
    }

    #[test]
    fn a_double_quoted_name_is_not_a_string() {
        let found = coloured("SELECT * FROM \"logs\" WHERE Level=\"error\" AND x = 'warn';");
        assert!(
            !found.iter().any(|(t, _)| t.contains("\"error\"")),
            "{found:?}"
        );
        assert!(has(&found, "'warn'", "string"), "{found:?}");
        assert!(has(&found, "SELECT", "keyword"), "{found:?}");
    }

    #[test]
    fn a_from_first_query_is_coloured() {
        let found = coloured("FROM \"logs-2026-11-04\" WHERE level = 'error' LIMIT 10;");
        assert!(has(&found, "FROM", "keyword"), "{found:?}");
        assert!(has(&found, "\"logs-2026-11-04\"", "type"), "{found:?}");
        assert!(has(&found, "WHERE", "keyword"), "{found:?}");
        assert!(has(&found, "'error'", "string"), "{found:?}");
        assert!(has(&found, "10", "number"), "{found:?}");
        assert!(!found.iter().any(|(t, _)| t == "level"), "{found:?}");
    }

    #[test]
    fn statements_the_grammar_reads_keep_its_colours() {
        let sql = "SELECT a FROM t;\nFROM u;\nSELECT b FROM v;";
        let found = coloured(sql);
        let selects = found
            .iter()
            .filter(|(t, n)| t == "SELECT" && *n == "keyword")
            .count();
        assert_eq!(selects, 2, "{found:?}");
        assert!(has(&found, "u", "type"), "{found:?}");
        assert!(has(&found, "v", "type"), "{found:?}");
    }

    #[test]
    fn half_typed_text_does_not_panic() {
        for sql in [
            "FROM 'unclosed",
            "FROM \"x",
            "/* open",
            "FROM t -- note",
            "é FROM ü",
        ] {
            coloured(sql);
        }
    }
}
