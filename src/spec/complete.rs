//! Context-sensitive `.dash` completion candidates computed from source text alone.

use super::model;

pub(crate) const PLOT_ATTRS: [&str; 21] = [
    "type",
    "query",
    "x",
    "y",
    "series",
    "title",
    "width",
    "lat",
    "lng",
    "color",
    "size",
    "size_scale",
    "tooltip",
    "value",
    "note",
    "tone",
    "format",
    "delta",
    "delta_format",
    "down_is_good",
    "text",
];

const BLOCKS: [&str; 4] = ["query", "plot", "source", "filter"];

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Completion {
    pub label: String,
    pub kind: CompletionKind,
    pub detail: Option<String>,
    pub insert_text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompletionKind {
    Block,
    Attribute,
    Value,
    Reference,
}

/// Return unfiltered candidates allowed at 1-based `(line, col)` in `source`.
pub(crate) fn complete(source: &str, line: usize, col: usize) -> Vec<Completion> {
    let lines: Vec<&str> = source.lines().collect();
    let cursor_line = lines.get(line.saturating_sub(1)).copied().unwrap_or("");
    let before: String = cursor_line.chars().take(col.saturating_sub(1)).collect();

    if inside_heredoc(&lines, line) {
        return Vec::new();
    }

    for (kind, detail) in [("query", "query block"), ("plot", "plot block")] {
        if after_ref_dot(&before, kind) {
            return block_names(source, kind)
                .into_iter()
                .map(|name| Completion {
                    label: name.clone(),
                    kind: CompletionKind::Reference,
                    detail: Some(detail.to_string()),
                    insert_text: name,
                })
                .collect();
        }
    }

    let choices = [
        ("type", model::PLOT_TYPES, "plot type"),
        ("size_scale", model::SIZE_SCALES, "size scale"),
        ("tone", model::TONES, "card tone"),
        ("format", super::format::FORMATS, "number format"),
        ("delta_format", super::format::FORMATS, "number format"),
    ];
    if let Some((quoted, values, detail)) = choices
        .iter()
        .find_map(|(attr, vals, det)| after_attr_equals(&before, attr).map(|q| (q, *vals, *det)))
    {
        return values
            .iter()
            .map(|ty| Completion {
                label: (*ty).to_string(),
                kind: CompletionKind::Value,
                detail: Some(detail.to_string()),
                insert_text: if quoted {
                    (*ty).to_string()
                } else {
                    format!("\"{ty}\"")
                },
            })
            .collect();
    }

    let attrs = |names: &[&str], block: &str| {
        names
            .iter()
            .map(|&name| Completion {
                label: name.to_string(),
                kind: CompletionKind::Attribute,
                detail: Some(format!("{block} attribute")),
                insert_text: format!("{name} = "),
            })
            .collect()
    };
    match block_at(source, &lines, line, &before).as_deref() {
        Some("plot") => attrs(&PLOT_ATTRS, "plot"),
        Some("query") => attrs(&["sql"], "query"),
        Some("source") => attrs(&["path"], "source"),
        Some("filter") => attrs(&["plot", "column"], "filter"),
        Some(_) => Vec::new(),
        None => BLOCKS
            .into_iter()
            .map(|name| Completion {
                label: name.to_string(),
                kind: CompletionKind::Block,
                detail: Some("dashboard block".to_string()),
                insert_text: name.to_string(),
            })
            .collect(),
    }
}

fn inside_heredoc(lines: &[&str], line: usize) -> bool {
    let mut delimiter: Option<String> = None;
    for raw in lines.iter().take(line.saturating_sub(1)) {
        if delimiter.as_deref() == Some(raw.trim()) {
            delimiter = None;
        } else if delimiter.is_none() {
            delimiter = heredoc_delimiter(raw);
        }
    }
    delimiter.is_some()
}

fn heredoc_delimiter(line: &str) -> Option<String> {
    let (_, value) = line.split_once('=')?;
    if line.trim_start().starts_with(['#', '/']) {
        return None;
    }
    let rest = value.trim_start().strip_prefix("<<")?;
    let delim: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    (!delim.is_empty() && rest[delim.len()..].trim().is_empty()).then_some(delim)
}

fn after_ref_dot(before: &str, kind: &str) -> bool {
    let before = before.trim_end();
    let head = &before[..before.len() - trailing_ident_len(before)];
    head.strip_suffix(&format!("{kind}."))
        .and_then(|h| h.trim_end().strip_suffix('='))
        .is_some_and(|h| h.trim() == kind)
}

fn block_names(source: &str, kind: &str) -> Vec<String> {
    if let Ok(file) = model::parse(source) {
        return file
            .blocks
            .iter()
            .filter(|b| b.kind == kind)
            .map(|b| b.name.clone())
            .collect();
    }
    let mut names = Vec::new();
    for line in source.lines() {
        let trimmed = line.trim_start();
        if block_opener(trimmed).as_deref() == Some(kind) {
            let rest = trimmed[kind.len()..].trim_start();
            if let Some(name) = rest.strip_prefix('"').and_then(|r| r.split('"').next()) {
                if !names.iter().any(|n: &String| n == name) {
                    names.push(name.to_string());
                }
            }
        }
    }
    names
}

fn after_attr_equals(before: &str, attr: &str) -> Option<bool> {
    let before = before.trim_end();
    let head = &before[..before.len() - trailing_ident_len(before)];
    let (head, quoted) = head.strip_suffix('"').map_or((head, false), |h| (h, true));
    let head = head.trim_end().strip_suffix('=')?;
    (head.trim() == attr).then_some(quoted)
}

fn trailing_ident_len(text: &str) -> usize {
    text.len()
        - text
            .trim_end_matches(|c: char| c.is_alphanumeric() || c == '_')
            .len()
}

fn block_at(source: &str, lines: &[&str], line: usize, before: &str) -> Option<String> {
    if let Ok(file) = model::parse(source) {
        return file
            .blocks
            .iter()
            .find(|b| {
                let cursor = (line, before.chars().count() + 1);
                (b.line, b.col) <= cursor && cursor <= (b.end_line, b.end_col)
            })
            .map(|b| b.kind.clone());
    }
    let (mut kind, mut delim) = (None, None);
    for raw in lines.iter().take(line.saturating_sub(1)) {
        let trimmed = raw.trim();
        if let Some(open) = &delim {
            if trimmed == open {
                delim = None;
            }
            continue;
        }
        if let Some(opened) = heredoc_delimiter(raw) {
            delim = Some(opened);
        }
        if trimmed.starts_with('}') {
            kind = None;
        }
        if let Some(opened) = block_opener(trimmed) {
            kind = Some(opened);
        }
    }
    let effective = before.rsplit('}').next().unwrap_or(before);
    if let Some(opened) = block_opener(effective.trim_start()) {
        return Some(opened);
    }
    (!before.contains('}')).then_some(kind).flatten()
}

fn block_opener(trimmed: &str) -> Option<String> {
    let len = trimmed
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .count();
    (len > 0 && trimmed[len..].trim_start().starts_with('"')).then(|| trimmed[..len].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(candidates: &[Completion]) -> Vec<&str> {
        candidates.iter().map(|c| c.label.as_str()).collect()
    }

    const SPEC: &str = "query \"revenue\" {\n  sql = <<SQL\n    SELECT 1\n  SQL\n}\n\nplot \"p\" {\n  type = \"bar\"\n  query = query.revenue\n  x = channel\n}\n";

    #[test]
    fn block_types_at_the_top_level() {
        let candidates = complete("", 1, 1);
        assert_eq!(labels(&candidates), BLOCKS);
        assert!(candidates.iter().all(|c| c.kind == CompletionKind::Block));

        // Between two blocks, and past the last one.
        assert_eq!(labels(&complete(SPEC, 6, 1)), BLOCKS);
        assert_eq!(labels(&complete(SPEC, 12, 1)), BLOCKS);
    }

    #[test]
    fn attribute_names_follow_the_enclosing_block() {
        // Line 8 of SPEC is `  type = "bar"`, inside the plot block; a fresh
        // line inside it gets every plot attribute.
        let candidates = complete("plot \"p\" {\n  \n}", 2, 3);
        assert_eq!(labels(&candidates), super::PLOT_ATTRS);
        assert!(candidates
            .iter()
            .all(|c| c.kind == CompletionKind::Attribute));
        assert_eq!(candidates[0].insert_text, "type = ");

        let candidates = complete("query \"q\" {\n  s\n}", 2, 3);
        assert_eq!(labels(&candidates), ["sql"]);

        let candidates = complete("source \"orders\" {\n  \n}", 2, 3);
        assert_eq!(labels(&candidates), ["path"]);
    }

    #[test]
    fn size_scales_after_size_scale_equals() {
        let candidates = complete("plot \"p\" {\n  size_scale = \n}", 2, 16);
        assert_eq!(labels(&candidates), model::SIZE_SCALES);
        // Outside a quote the value comes quoted: it is a string.
        assert_eq!(candidates[1].insert_text, "\"log\"");
        assert_eq!(candidates[0].detail.as_deref(), Some("size scale"));
    }

    #[test]
    fn plot_types_after_type_equals() {
        // Inside an opened quote the insert text is the bare word.
        let candidates = complete("plot \"p\" {\n  type = \"li\n}", 2, 12);
        assert_eq!(labels(&candidates), model::PLOT_TYPES);
        assert!(candidates.iter().all(|c| c.kind == CompletionKind::Value));
        assert_eq!(candidates[0].insert_text, "line");

        // Without a quote the insert text brings its own.
        let candidates = complete("plot \"p\" {\n  type = \n}", 2, 11);
        assert_eq!(candidates[0].insert_text, "\"line\"");
    }

    #[test]
    fn query_names_after_query_dot() {
        let source = "query \"revenue\" {\n  sql = \"SELECT 1\"\n}\nquery \"cost\" {\n  sql = \"SELECT 2\"\n}\nplot \"p\" {\n  query = query.\n}\n";
        let candidates = complete(source, 8, 17);
        assert_eq!(labels(&candidates), ["revenue", "cost"]);
        assert!(candidates
            .iter()
            .all(|c| c.kind == CompletionKind::Reference));

        // Part-way into a name the context still holds; filtering is the
        // caller's job, so both names still come back.
        let partial = source.replace("query = query.\n", "query = query.re\n");
        let candidates = complete(&partial, 8, 19);
        assert_eq!(labels(&candidates), ["revenue", "cost"]);
    }

    #[test]
    fn filter_attributes_and_plot_names() {
        let source =
            "plot \"channels\" {\n  type = \"bar\"\n}\nfilter \"c\" {\n  plot = plot.\n}\n";
        assert_eq!(labels(&complete(source, 5, 3)), ["plot", "column"]);
        assert_eq!(labels(&complete(source, 5, 15)), ["channels"]);
    }

    #[test]
    fn a_broken_file_still_completes() {
        // Both blocks unclosed: parse fails, and the answers come from the
        // text scan instead.
        let source = "query \"q1\" {\n  sql = \"SELECT 1\"\n\nplot \"p\" {\n  query = query.\n";
        let candidates = complete(source, 5, 17);
        assert_eq!(labels(&candidates), ["q1"]);

        // The enclosing block is found by scanning backwards past the
        // unclosed query block to the plot opener.
        let source = "query \"q1\" {\n  sql = \"SELECT 1\"\n\nplot \"p\" {\n  t\n";
        assert_eq!(labels(&complete(source, 5, 3)), super::PLOT_ATTRS);
    }

    #[test]
    fn inside_a_heredoc_there_is_nothing_to_offer() {
        // Line 3 of SPEC is the SQL body.
        assert_eq!(complete(SPEC, 3, 5), Vec::new());
        // The attribute context returns on the line after the delimiter.
        let candidates = complete("query \"q\" {\n  sql = <<SQL\nx\nSQL\n  \n}", 5, 3);
        assert_eq!(labels(&candidates), ["sql"]);
    }

    #[test]
    fn an_attribute_named_query_is_not_a_query_block() {
        // The fallback scan must not read `query = "..."` as a block opener.
        let source = "query \"q1\" {\n  sql = \"SELECT 1\"\n}\nplot \"p\" {\n  query = query.\n";
        assert_eq!(labels(&complete(source, 5, 17)), ["q1"]);
    }
}
