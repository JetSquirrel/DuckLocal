//! Semantic validation and source location model for `.dash` dashboard specs.

use std::collections::HashSet;

use super::format::{NumberFormat, FORMATS};
use super::syntax::{self, Attr, Block, File, RefSite, Value};

pub(crate) const PLOT_TYPES: &[&str] = &[
    "line", "bar", "area", "scatter", "pie", "map", "table", "card", "text",
];
const MAP_ATTRS: &[&str] = &["lat", "lng", "color", "size", "size_scale", "tooltip"];
const CARD_ATTRS: &[&str] = &[
    "value",
    "note",
    "tone",
    "delta",
    "delta_format",
    "down_is_good",
];
pub(crate) const TONES: &[&str] = &["accent", "good", "warning", "critical"];
pub(crate) const GRID_COLUMNS: u8 = 12;
pub(crate) const SIZE_SCALES: &[&str] = &["sqrt", "log"];
pub(crate) const FILTER_PLOTS: &[&str] = &["bar", "table"];

#[derive(Debug, Clone)]
pub(crate) struct Spec {
    pub sources: Vec<Source>,
    pub queries: Vec<Query>,
    pub plots: Vec<Plot>,
    pub filters: Vec<Filter>,
    sites: Vec<Site>,
}

#[derive(Debug, Clone)]
pub(crate) struct Source {
    pub name: String,
    pub path: String,
    pub line: usize,
    pub name_span: (usize, usize),
}

#[derive(Debug, Clone)]
pub(crate) struct Query {
    pub name: String,
    pub sql: String,
    pub line: usize,
    pub col: usize,
    pub span: (usize, usize),
    pub name_span: (usize, usize),
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Plot {
    pub name: String,
    pub kind: String,
    pub query: String,
    pub x: String,
    pub y: Option<String>,
    pub series: Option<String>,
    pub title: Option<String>,
    pub lat: Option<String>,
    pub lng: Option<String>,
    pub color: Option<String>,
    pub size: Option<String>,
    pub size_scale: Option<String>,
    pub tooltip: Option<Vec<String>>,
    pub value: Option<String>,
    pub note: Option<Note>,
    pub tone: Option<String>,
    pub format: Option<String>,
    pub delta: Option<String>,
    pub delta_format: Option<String>,
    pub down_is_good: bool,
    pub text: Option<String>,
    pub width: Option<u8>,
    pub line: usize,
    pub col: usize,
    pub span: (usize, usize),
    pub name_span: (usize, usize),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Note {
    Text(String),
    Column(String),
}

#[derive(Debug, Clone)]
pub(crate) struct Filter {
    pub name: String,
    pub plot: String,
    pub column: String,
    pub line: usize,
    pub col: usize,
    pub span: (usize, usize),
    pub name_span: (usize, usize),
}

#[derive(Debug, Clone)]
pub(crate) struct Diagnostic {
    pub line: usize,
    #[cfg_attr(not(test), allow(dead_code))]
    pub col: usize,
    pub span: (usize, usize),
    pub message: String,
}

impl Diagnostic {
    fn new(line: usize, col: usize, span: (usize, usize), message: impl Into<String>) -> Self {
        Self {
            line,
            col,
            span,
            message: message.into(),
        }
    }
    fn at_attr(attr: &Attr, message: impl Into<String>) -> Self {
        Self::new(attr.line, attr.col, attr.name_span, message)
    }
    fn at_block(block: &Block, message: impl Into<String>) -> Self {
        Self::new(block.line, block.col, block.kind_span, message)
    }
    fn at_block_attr(block: &Block, attr_name: &str, message: impl Into<String>) -> Self {
        match block.attrs.iter().find(|a| a.name == attr_name) {
            Some(attr) => Self::at_attr(attr, message),
            None => Self::at_block(block, message),
        }
    }
}

#[derive(Debug, Clone)]
struct Site {
    kind: String,
    name: String,
    name_span: (usize, usize),
    line: usize,
    col: usize,
    end_line: usize,
    end_col: usize,
    attrs: Vec<AttrSite>,
}

#[derive(Debug, Clone)]
struct AttrSite {
    name: String,
    line: usize,
    col: usize,
    refs: Vec<RefSite>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Hit {
    Ref {
        block: String,
        attr: String,
        segments: Vec<String>,
        segment: usize,
        span: (usize, usize),
    },
    Attr {
        block: String,
        name: String,
    },
    Block {
        kind: String,
        name: String,
        name_span: (usize, usize),
    },
}

impl Plot {
    pub(crate) fn width(&self) -> u8 {
        self.width
            .unwrap_or(if self.kind == "card" { 3 } else { GRID_COLUMNS })
    }
}

impl Spec {
    pub(crate) fn filters_of(&self, query: &Query) -> Vec<&Filter> {
        let mut used: Vec<&Filter> = Vec::new();
        for ph in super::filter::placeholders(&query.sql) {
            if let Some(f) = self.filters.iter().find(|f| f.name == ph.name) {
                if !used.iter().any(|u| u.name == f.name) {
                    used.push(f);
                }
            }
        }
        used
    }

    /// Innermost named thing at 1-based `(line, col)` in characters.
    pub(crate) fn locate(&self, line: usize, col: usize) -> Option<Hit> {
        let site = self
            .sites
            .iter()
            .find(|s| (s.line, s.col) <= (line, col) && (line, col) <= (s.end_line, s.end_col))?;
        for attr in &site.attrs {
            if attr.line == line && col >= attr.col && col < attr.col + attr.name.len() {
                return Some(Hit::Attr {
                    block: site.name.clone(),
                    name: attr.name.clone(),
                });
            }
            for reference in &attr.refs {
                for (index, seg) in reference.segments.iter().enumerate() {
                    if seg.line == line
                        && col >= seg.col
                        && col < seg.col + seg.name.chars().count()
                    {
                        return Some(Hit::Ref {
                            block: site.name.clone(),
                            attr: attr.name.clone(),
                            segments: reference.segments.iter().map(|s| s.name.clone()).collect(),
                            segment: index,
                            span: seg.span,
                        });
                    }
                }
            }
        }
        Some(Hit::Block {
            kind: site.kind.clone(),
            name: site.name.clone(),
            name_span: site.name_span,
        })
    }
}

pub(crate) fn validate(file: &File) -> Result<Spec, Vec<Diagnostic>> {
    let (spec, diagnostics) = validate_partial(file);
    if diagnostics.is_empty() {
        Ok(spec)
    } else {
        Err(diagnostics)
    }
}

/// Validate a parsed file, collecting all semantic diagnostics while retaining valid blocks.
pub(crate) fn validate_partial(file: &File) -> (Spec, Vec<Diagnostic>) {
    let mut diags = Vec::new();
    let (mut sources, mut queries, mut plots, mut filters, mut sites) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut source_names, mut query_names, mut plot_names, mut filter_names) = (
        HashSet::new(),
        HashSet::new(),
        HashSet::new(),
        HashSet::new(),
    );

    fn check_dup(
        set: &mut HashSet<String>,
        key: String,
        block: &Block,
        diags: &mut Vec<Diagnostic>,
    ) {
        if !set.insert(key) {
            diags.push(Diagnostic::at_block(
                block,
                format!("Duplicate {} name: {:?}", block.kind, block.name),
            ));
        }
    }

    for block in &file.blocks {
        match block.kind.as_str() {
            "source" => {
                check_dup(&mut source_names, block.name.to_ascii_lowercase(), block, &mut diags);
                let s = source(block, &mut diags);
                sites.push(site(block, s.name_span));
                sources.push(s);
            }
            "query" => {
                check_dup(&mut query_names, block.name.clone(), block, &mut diags);
                let q = query(block, &mut diags);
                sites.push(site(block, q.name_span));
                queries.push(q);
            }
            "plot" => {
                check_dup(&mut plot_names, block.name.clone(), block, &mut diags);
                let p = plot(block, &mut diags);
                sites.push(site(block, p.name_span));
                plots.push(p);
            }
            "filter" => {
                check_dup(&mut filter_names, block.name.clone(), block, &mut diags);
                let f = filter(block, &mut diags);
                sites.push(site(block, f.name_span));
                filters.push((f, block));
            }
            other if PLOT_TYPES.contains(&other) => diags.push(Diagnostic::at_block(
                block,
                format!(
                    "Unknown block: {other:?}; a {other} is a plot: plot {:?} {{ type = {other:?} … }}",
                    block.name
                ),
            )),
            other => diags.push(Diagnostic::at_block(
                block,
                format!(
                    "Unknown block: {other:?}; the file holds source, query, plot and filter blocks{}",
                    did_you_mean(other, ["source", "query", "plot", "filter"])
                ),
            )),
        }
    }

    let mut plot_iter = plots.iter();
    for block in file.blocks.iter().filter(|b| b.kind == "plot") {
        let plot = plot_iter.next().expect("one plot per plot block");
        if !plot.query.is_empty() && !query_names.contains(&plot.query) {
            let msg = format!(
                "plot {:?} draws query {:?}, which the file does not define{}",
                plot.name,
                plot.query,
                did_you_mean(&plot.query, query_names.iter().map(String::as_str))
            );
            diags.push(Diagnostic::at_block_attr(block, "query", msg));
        }
    }

    for (f, block) in &mut filters {
        if f.plot.is_empty() {
            continue;
        }
        let Some(p) = plots.iter().find(|p| p.name == f.plot) else {
            diags.push(Diagnostic::at_block_attr(
                block,
                "plot",
                format!(
                    "filter {:?} picks on plot {:?}, which the file does not define{}",
                    f.name,
                    f.plot,
                    did_you_mean(&f.plot, plots.iter().map(|p| p.name.as_str()))
                ),
            ));
            continue;
        };
        if !p.kind.is_empty() && !FILTER_PLOTS.contains(&p.kind.as_str()) {
            diags.push(Diagnostic::at_block_attr(
                block,
                "plot",
                format!(
                    "filter {:?} picks on plot {:?}, a {}; a value is picked on a {} plot",
                    f.name,
                    p.name,
                    p.kind,
                    FILTER_PLOTS.join(" or ")
                ),
            ));
            continue;
        }
        if f.column.is_empty() {
            if p.kind == "bar" {
                f.column = p.x.clone();
            } else if p.kind == "table" {
                diags.push(Diagnostic::at_block(
                    block,
                    format!(
                        "filter {:?} picks on table {:?}: name the column a row gives, column = some_column",
                        f.name, p.name
                    ),
                ));
            }
        }
    }
    let filters: Vec<Filter> = filters.into_iter().map(|(f, _)| f).collect();

    for q in &queries {
        for ph in super::filter::placeholders(&q.sql) {
            if !filters.iter().any(|f| f.name == ph.name) {
                let msg = format!(
                    "query {:?} reads ${}, but no filter block is named {:?}{}",
                    q.name,
                    ph.name,
                    ph.name,
                    did_you_mean(&ph.name, filters.iter().map(|f| f.name.as_str()))
                );
                let block = file
                    .blocks
                    .iter()
                    .find(|b| b.kind == "query" && b.name == q.name);
                diags.push(match block {
                    Some(b) => Diagnostic::at_block_attr(b, "sql", msg),
                    None => Diagnostic::new(q.line, q.col, q.span, msg),
                });
            }
        }
    }

    (
        Spec {
            sources,
            queries,
            plots,
            filters,
            sites,
        },
        diags,
    )
}

fn is_ident(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn site(block: &Block, name_span: (usize, usize)) -> Site {
    Site {
        kind: block.kind.clone(),
        name: block.name.clone(),
        name_span,
        line: block.line,
        col: block.col,
        end_line: block.end_line,
        end_col: block.end_col,
        attrs: block
            .attrs
            .iter()
            .map(|a| AttrSite {
                name: a.name.clone(),
                line: a.line,
                col: a.col,
                refs: a.refs.clone(),
            })
            .collect(),
    }
}

fn source(block: &Block, diags: &mut Vec<Diagnostic>) -> Source {
    if !is_ident(&block.name) {
        diags.push(Diagnostic::at_block(
            block,
            format!(
                "source {:?}: a source's name is how SQL reads it, so it is letters, digits and _, not starting with a digit",
                block.name
            ),
        ));
    }
    let (mut path, mut seen) = (None, false);
    for attr in &block.attrs {
        match attr.name.as_str() {
            "path" if seen => diags.push(Diagnostic::at_attr(attr, "Duplicate attribute: path")),
            "path" => {
                seen = true;
                match string(attr, diags) {
                    Some(t) if t.trim().is_empty() => diags.push(Diagnostic::at_attr(
                        attr,
                        "path names a file or a glob; it is empty",
                    )),
                    Some(t) => {
                        if let Some(msg) = super::source::unreadable(&t) {
                            diags.push(Diagnostic::at_attr(attr, msg));
                        }
                        path = Some(t);
                    }
                    None => {}
                }
            }
            other => diags.push(Diagnostic::at_attr(
                attr,
                format!(
                    "A source block holds only path; unknown attribute: {other}{}",
                    did_you_mean(other, ["path"])
                ),
            )),
        }
    }
    if !seen {
        diags.push(Diagnostic::at_block(
            block,
            format!("source block {:?} requires path", block.name),
        ));
    }
    Source {
        name: block.name.clone(),
        path: path.unwrap_or_default(),
        line: block.line,
        name_span: block.name_span,
    }
}

fn filter(block: &Block, diags: &mut Vec<Diagnostic>) -> Filter {
    if !is_ident(&block.name) {
        diags.push(Diagnostic::at_block(
            block,
            format!(
                "filter {:?}: a query reads a filter as $name, so its name is letters, digits and _, not starting with a digit",
                block.name
            ),
        ));
    }
    let (mut plot, mut col_name) = (None, None);
    let mut seen = HashSet::new();
    for attr in &block.attrs {
        if !seen.insert(attr.name.as_str()) {
            diags.push(Diagnostic::at_attr(
                attr,
                format!("Duplicate attribute: {}", attr.name),
            ));
            continue;
        }
        match attr.name.as_str() {
            "plot" => match &attr.value {
                Value::Ref(segs) if segs.len() == 2 && segs[0] == "plot" => {
                    plot = Some(segs[1].clone())
                }
                _ => diags.push(Diagnostic::at_attr(
                    attr,
                    format!(
                        "plot names the plot a value is picked on: plot = plot.{}",
                        meant_name(&attr.value, "plot")
                    ),
                )),
            },
            "column" => col_name = column(attr, diags),
            other => diags.push(Diagnostic::at_attr(
                attr,
                format!(
                    "A filter block holds plot and column; unknown attribute: {other}{}",
                    did_you_mean(other, ["plot", "column"])
                ),
            )),
        }
    }
    if !seen.contains("plot") {
        diags.push(Diagnostic::at_block(
            block,
            format!("filter block {:?} requires plot", block.name),
        ));
    }
    Filter {
        name: block.name.clone(),
        plot: plot.unwrap_or_default(),
        column: col_name.unwrap_or_default(),
        line: block.line,
        col: block.col,
        span: block.kind_span,
        name_span: block.name_span,
    }
}

fn query(block: &Block, diags: &mut Vec<Diagnostic>) -> Query {
    let (mut sql, mut seen) = (None, false);
    for attr in &block.attrs {
        match attr.name.as_str() {
            "sql" => {
                if seen {
                    diags.push(Diagnostic::at_attr(attr, "Duplicate sql attribute"));
                    continue;
                }
                seen = true;
                match &attr.value {
                    Value::Heredoc(t) | Value::Str(t) => sql = Some(t.clone()),
                    _ => diags.push(Diagnostic::at_attr(attr, "sql is a heredoc or a string")),
                }
            }
            other => diags.push(Diagnostic::at_attr(
                attr,
                format!(
                    "A query block holds only sql; unknown attribute: {other}{}",
                    did_you_mean(other, ["sql"])
                ),
            )),
        }
    }
    if !seen {
        diags.push(Diagnostic::at_block(
            block,
            format!("query block {:?} requires sql", block.name),
        ));
    }
    Query {
        name: block.name.clone(),
        sql: sql.unwrap_or_default(),
        line: block.line,
        col: block.col,
        span: block.kind_span,
        name_span: block.name_span,
    }
}

fn plot(block: &Block, diags: &mut Vec<Diagnostic>) -> Plot {
    let mut p = Plot {
        name: block.name.clone(),
        line: block.line,
        col: block.col,
        span: block.kind_span,
        name_span: block.name_span,
        ..Default::default()
    };
    let mut seen = HashSet::new();
    for attr in &block.attrs {
        if !seen.insert(attr.name.as_str()) {
            diags.push(Diagnostic::at_attr(
                attr,
                format!("Duplicate attribute: {}", attr.name),
            ));
            continue;
        }
        match attr.name.as_str() {
            "type" => {
                if let Some(t) = string(attr, diags) {
                    if PLOT_TYPES.contains(&t.as_str()) {
                        p.kind = t;
                    } else {
                        let msg = match closest(&t, PLOT_TYPES.iter().copied()) {
                            Some(m) => format!(
                                "Unknown plot type: {t:?}; did you mean {m:?}? One of {}",
                                PLOT_TYPES.join(", ")
                            ),
                            None => format!("Unknown plot type: {t:?}; one of {}", PLOT_TYPES.join(", ")),
                        };
                        diags.push(Diagnostic::at_attr(attr, msg));
                    }
                }
            }
            "query" => match &attr.value {
                Value::Ref(segs) if segs.len() == 2 && segs[0] == "query" => {
                    p.query = segs[1].clone()
                }
                _ => diags.push(Diagnostic::at_attr(
                    attr,
                    format!("query names a query block: query = query.{}", meant_name(&attr.value, "query")),
                )),
            },
            "x" => { if let Some(c) = column(attr, diags) { p.x = c; } }
            "y" => p.y = column(attr, diags),
            "series" => p.series = column(attr, diags),
            "title" => p.title = string(attr, diags),
            "lat" => p.lat = column(attr, diags),
            "lng" => p.lng = column(attr, diags),
            "color" => p.color = column(attr, diags),
            "size" => p.size = column(attr, diags),
            "size_scale" => p.size_scale = enum_attr(attr, SIZE_SCALES, false, diags),
            "tooltip" => p.tooltip = columns(attr, diags),
            "value" => p.value = column(attr, diags),
            "note" => {
                p.note = match &attr.value {
                    Value::Str(w) => Some(Note::Text(w.clone())),
                    _ => column(attr, diags).map(Note::Column),
                }
            }
            "tone" => p.tone = enum_attr(attr, TONES, false, diags),
            "format" => p.format = format_name(attr, diags),
            "delta" => p.delta = column(attr, diags),
            "delta_format" => p.delta_format = format_name(attr, diags),
            "down_is_good" => match attr.value {
                Value::Bool(flag) => p.down_is_good = flag,
                _ => diags.push(Diagnostic::at_attr(attr, "down_is_good is true or false")),
            },
            "text" => {
                p.text = match &attr.value {
                    Value::Heredoc(w) => Some(w.trim().to_string()),
                    _ => string(attr, diags),
                }
            }
            "width" => p.width = grid_width(attr, diags),
            other => diags.push(Diagnostic::at_attr(
                attr,
                format!(
                    "A plot block holds type, query, x, y, series, title, width, format, for a map lat, lng, color, size, size_scale, tooltip, for a card value, note, tone, delta, delta_format, down_is_good, and for a text panel text; unknown attribute: {other}{}",
                    did_you_mean(other, super::complete::PLOT_ATTRS)
                ),
            )),
        }
    }
    let kind = p.kind.as_str();
    let (is_map, is_card, is_text) = (kind == "map", kind == "card", kind == "text");
    for attr in &block.attrs {
        let name = attr.name.as_str();
        let misplaced = if is_text {
            (!matches!(name, "type" | "title" | "text" | "width")).then(|| {
                format!(
                    "A text panel holds a title and text, and draws no query; it takes no {name}"
                )
            })
        } else if name == "text" && !kind.is_empty() {
            Some(format!(
                "text is for text panels; this plot is a {kind} (its label is title)"
            ))
        } else if name == "format" && matches!(kind, "map" | "table") {
            Some(format!(
                "format shapes the numbers a chart or a card draws; a {kind} takes no format"
            ))
        } else if is_map {
            matches!(name, "x" | "y" | "series")
                .then(|| format!("A map plot places points by lat and lng; it takes no {name}"))
        } else if is_card && (matches!(name, "x" | "y" | "series") || MAP_ATTRS.contains(&name)) {
            Some(format!(
                "A card shows one value; it takes no {name} (name its column with value)"
            ))
        } else if !kind.is_empty() && MAP_ATTRS.contains(&name) {
            Some(format!("{name} is for map plots; this plot is a {kind}"))
        } else if !kind.is_empty() && !is_card && CARD_ATTRS.contains(&name) {
            Some(format!("{name} is for card plots; this plot is a {kind}"))
        } else if kind == "pie" && name == "series" {
            Some("A pie draws one series; it takes no series".to_string())
        } else {
            None
        };
        if let Some(msg) = misplaced {
            diags.push(Diagnostic::at_attr(attr, msg));
        }
        if name == "size_scale" && p.size.is_none() && is_map {
            diags.push(Diagnostic::at_attr(
                attr,
                "size_scale says how size scales the points; set size to a numeric column too",
            ));
        }
        if matches!(name, "delta_format" | "down_is_good") && p.delta.is_none() && is_card {
            diags.push(Diagnostic::at_attr(
                attr,
                format!("{name} shapes a card's change; set delta to the column holding it"),
            ));
        }
    }
    let required: &[&str] = if is_text {
        &["type"]
    } else if is_map || is_card || kind == "table" {
        &["type", "query"]
    } else {
        &["type", "query", "x"]
    };
    for &name in required {
        if !seen.contains(name) {
            diags.push(Diagnostic::at_block(
                block,
                format!("plot block {:?} requires {name}", block.name),
            ));
        }
    }
    if is_text && !seen.contains("title") && !seen.contains("text") {
        diags.push(Diagnostic::at_block(
            block,
            format!(
                "text panel {:?} shows nothing: give it a title, text, or both",
                block.name
            ),
        ));
    }
    if !kind.is_empty() && !matches!(kind, "table" | "map" | "card" | "text") && p.y.is_none() {
        diags.push(Diagnostic::at_block(
            block,
            format!("plot block {:?} requires y", block.name),
        ));
    }
    p
}

fn enum_attr(
    attr: &Attr,
    known: &[&str],
    suggest: bool,
    diags: &mut Vec<Diagnostic>,
) -> Option<String> {
    let val = string(attr, diags)?;
    if known.contains(&val.as_str()) {
        return Some(val);
    }
    let hint = if suggest {
        did_you_mean(&val, known.iter().copied())
    } else {
        String::new()
    };
    diags.push(Diagnostic::at_attr(
        attr,
        format!(
            "Unknown {}: {val:?}; one of {}{hint}",
            attr.name,
            known.join(", ")
        ),
    ));
    None
}

fn grid_width(attr: &Attr, diags: &mut Vec<Diagnostic>) -> Option<u8> {
    let parsed = match &attr.value {
        Value::Number(t) => t.parse::<u8>().ok(),
        _ => None,
    };
    if let Some(n) = parsed.filter(|n| (1..=GRID_COLUMNS).contains(n)) {
        return Some(n);
    }
    diags.push(Diagnostic::at_attr(
        attr,
        format!(
            "width is how many of the dashboard's {GRID_COLUMNS} columns the plot spans: a whole number from 1 to {GRID_COLUMNS}"
        ),
    ));
    None
}

fn columns(attr: &Attr, diags: &mut Vec<Diagnostic>) -> Option<Vec<String>> {
    let Value::List(items) = &attr.value else {
        diags.push(Diagnostic::at_attr(
            attr,
            format!("{} is a list of columns: [a, b, \"C d\"]", attr.name),
        ));
        return None;
    };
    let mut names = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Value::Ref(s) if s.len() == 1 => names.push(s[0].clone()),
            Value::Str(t) => names.push(t.clone()),
            _ => {
                diags.push(Diagnostic::at_attr(
                    attr,
                    format!("{} lists columns: identifiers or strings", attr.name),
                ));
                return None;
            }
        }
    }
    if names.is_empty() {
        diags.push(Diagnostic::at_attr(
            attr,
            format!(
                "{} lists at least one column; leave it out for the default",
                attr.name
            ),
        ));
        return None;
    }
    Some(names)
}

fn meant_name(value: &Value, kind: &str) -> String {
    let name = match value {
        Value::Str(t) => t.strip_prefix(&format!("{kind}.")).unwrap_or(t),
        Value::Ref(s) if s.len() == 1 => &s[0],
        _ => "",
    };
    if is_ident(name) {
        name.to_string()
    } else {
        "some_name".to_string()
    }
}

fn closest<'a>(text: &str, known: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let text = text.to_ascii_lowercase();
    known
        .into_iter()
        .map(|n| (crate::cli::edit_distance(&text, &n.to_ascii_lowercase()), n))
        .filter(|(d, _)| *d <= 2 && *d * 2 < text.chars().count())
        .min_by_key(|(d, _)| *d)
        .map(|(_, n)| n)
}

fn did_you_mean<'a>(text: &str, known: impl IntoIterator<Item = &'a str>) -> String {
    closest(text, known)
        .map(|m| format!("; did you mean {m:?}?"))
        .unwrap_or_default()
}

fn format_name(attr: &Attr, diags: &mut Vec<Diagnostic>) -> Option<String> {
    let name = string(attr, diags)?;
    if NumberFormat::parse(&name).is_some() {
        return Some(name);
    }
    diags.push(Diagnostic::at_attr(
        attr,
        format!(
            "Unknown {}: {name:?}; one of {}{}",
            attr.name,
            FORMATS.join(", "),
            did_you_mean(&name, FORMATS.iter().copied())
        ),
    ));
    None
}

fn column(attr: &Attr, diags: &mut Vec<Diagnostic>) -> Option<String> {
    match &attr.value {
        Value::Ref(s) if s.len() == 1 => Some(s[0].clone()),
        Value::Ref(_) => {
            diags.push(Diagnostic::at_attr(
                attr,
                format!(
                    "{} names a column of the plot's query, not a reference",
                    attr.name
                ),
            ));
            None
        }
        Value::Str(t) => Some(t.clone()),
        _ => {
            diags.push(Diagnostic::at_attr(
                attr,
                format!("{} names a column: an identifier or a string", attr.name),
            ));
            None
        }
    }
}

fn string(attr: &Attr, diags: &mut Vec<Diagnostic>) -> Option<String> {
    match &attr.value {
        Value::Str(t) => Some(t.clone()),
        _ => {
            diags.push(Diagnostic::at_attr(
                attr,
                format!("{} is a string in quotes", attr.name),
            ));
            None
        }
    }
}

pub(crate) type ColumnLookup<'a> = dyn Fn(&str) -> Result<Vec<(String, String)>, String> + 'a;

/// Check plot/filter column references and numeric types against live DuckDB query schemas.
pub(crate) fn check_columns(spec: &Spec, columns: &ColumnLookup) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    let col_list = |cols: &[(String, String)]| {
        cols.iter()
            .map(|(n, _)| n.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };

    for f in &spec.filters {
        let Some(p) = spec.plots.iter().find(|p| p.name == f.plot) else {
            continue;
        };
        let Ok(avail) = columns(&p.query) else {
            continue;
        };
        if !avail.iter().any(|(n, _)| n.eq_ignore_ascii_case(&f.column)) {
            diags.push(Diagnostic::new(
                f.line,
                f.col,
                f.span,
                format!(
                    "filter {:?} picks column {:?}, which query {:?} (plot {:?}) does not return; it returns: {}{}",
                    f.name,
                    f.column,
                    p.query,
                    p.name,
                    col_list(&avail),
                    did_you_mean(&f.column, avail.iter().map(|(n, _)| n.as_str()))
                ),
            ));
        }
    }

    for p in &spec.plots {
        let Some(q) = spec.queries.iter().find(|q| q.name == p.query) else {
            continue;
        };
        let avail = match columns(&q.name) {
            Ok(cols) => cols,
            Err(msg) => {
                diags.push(Diagnostic::new(
                    q.line,
                    q.col,
                    q.span,
                    format!("query {:?}: {msg}", q.name),
                ));
                continue;
            }
        };
        let find_ty = |name: &str| {
            avail
                .iter()
                .find(|(c, _)| c.eq_ignore_ascii_case(name))
                .map(|(_, ty)| ty.as_str())
        };
        let (mut lat, mut lng) = (p.lat.clone(), p.lng.clone());
        if p.kind == "map" && (lat.is_none() || lng.is_none()) {
            let (glat, glng) =
                crate::ui::geo::guess_coordinate_columns(avail.iter().map(|(n, _)| n.as_str()));
            lat = lat.or_else(|| glat.map(|i| avail[i].0.clone()));
            lng = lng.or_else(|| glng.map(|i| avail[i].0.clone()));
            for (name, found) in [("lat", &lat), ("lng", &lng)] {
                if found.is_none() {
                    diags.push(Diagnostic::new(
                        p.line,
                        p.col,
                        p.span,
                        format!(
                            "map plot {:?} names no {name}, and no column of query {:?} looks like one; set {name} to one of: {}",
                            p.name, q.name, col_list(&avail)
                        ),
                    ));
                }
            }
        }
        let x =
            (!matches!(p.kind.as_str(), "map" | "card") && !p.x.is_empty()).then_some(p.x.as_str());
        let note_col = match &p.note {
            Some(Note::Column(c)) => Some(c.as_str()),
            _ => None,
        };
        let refs = [
            ("x", x),
            ("y", p.y.as_deref()),
            ("series", p.series.as_deref()),
            ("lat", p.lat.as_deref()),
            ("lng", p.lng.as_deref()),
            ("color", p.color.as_deref()),
            ("size", p.size.as_deref()),
            ("value", p.value.as_deref()),
            ("delta", p.delta.as_deref()),
            ("note", note_col),
        ]
        .into_iter()
        .chain(
            p.tooltip
                .iter()
                .flatten()
                .map(|c| ("tooltip", Some(c.as_str()))),
        );
        for (name, col) in refs.filter_map(|(n, c)| c.map(|c| (n, c))) {
            if find_ty(col).is_none() {
                diags.push(Diagnostic::new(
                    p.line,
                    p.col,
                    p.span,
                    format!(
                        "plot {:?} uses {name} = {col:?}, which query {:?} does not return; it returns: {}{}",
                        p.name,
                        q.name,
                        col_list(&avail),
                        did_you_mean(col, avail.iter().map(|(n, _)| n.as_str()))
                    ),
                ));
            }
        }
        let numeric_checks = [
            ("map plot", "uses", "lat", lat.as_deref()),
            ("map plot", "uses", "lng", lng.as_deref()),
            ("map plot", "uses", "size", p.size.as_deref()),
            ("card", "uses", "delta", p.delta.as_deref()),
            (
                "plot",
                "draws",
                "y",
                (p.kind != "table").then_some(p.y.as_deref()).flatten(),
            ),
        ];
        for (subject, verb, attr, col) in numeric_checks {
            if let Some(col) = col {
                if let Some(ty) = find_ty(col).filter(|ty| !is_numeric(ty)) {
                    diags.push(Diagnostic::new(
                        p.line,
                        p.col,
                        p.span,
                        format!(
                            "{subject} {:?} {verb} {attr} = {col:?} ({ty}), which is not numeric",
                            p.name
                        ),
                    ));
                }
            }
        }
        if p.kind == "card" && avail.is_empty() {
            diags.push(Diagnostic::new(
                p.line,
                p.col,
                p.span,
                format!(
                    "card {:?}: query {:?} returns no columns to show",
                    p.name, q.name
                ),
            ));
        }
    }
    diags
}

fn is_numeric(ty: &str) -> bool {
    let ty = ty.to_ascii_uppercase();
    [
        "TINYINT",
        "SMALLINT",
        "INTEGER",
        "BIGINT",
        "HUGEINT",
        "UTINYINT",
        "USMALLINT",
        "UINTEGER",
        "UBIGINT",
        "UHUGEINT",
        "FLOAT",
        "DOUBLE",
        "DECIMAL",
    ]
    .iter()
    .any(|p| ty == *p || (*p == "DECIMAL" && ty.starts_with("DECIMAL(") && ty.ends_with(')')))
}

pub(crate) fn parse(source: &str) -> Result<File, syntax::SyntaxError> {
    syntax::parse(source)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate_ok(source: &str) -> Spec {
        let file = syntax::parse(source).unwrap();
        match validate(&file) {
            Ok(spec) => spec,
            Err(diagnostics) => panic!(
                "{}",
                diagnostics
                    .iter()
                    .map(|d| format!("line {}: {}", d.line, d.message))
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
        }
    }

    fn validate_err(source: &str) -> Vec<Diagnostic> {
        let file = syntax::parse(source).unwrap();
        validate(&file).expect_err("the spec should not validate")
    }

    const FILTERED: &str = r#"
query "by_channel" { sql = "SELECT channel, sum(revenue) AS revenue FROM orders GROUP BY 1" }
query "daily" { sql = "SELECT date, sum(orders) AS orders FROM orders WHERE $channel GROUP BY 1" }
query "rows" { sql = "SELECT id, channel FROM orders" }
plot "channels" {
  type = "bar"
  query = query.by_channel
  x = channel
  y = revenue
}
plot "list" {
  type = "table"
  query = query.rows
}
plot "daily" {
  type = "line"
  query = query.daily
  x = date
  y = orders
}
filter "channel" { plot = plot.channels }
filter "picked" {
  plot = plot.list
  column = id
}
"#;

    /// A misspelled block, attribute or name is answered with the one meant.
    #[test]
    fn a_misspelled_name_gets_the_one_meant() {
        let found: Vec<String> = validate_err(
            "source \"orders\" {
  pth = \"o.csv\"
}
             query \"by_day\" { sql = \"SELECT 1 AS n\" }
             plot \"daily\" {
  type = \"bar\"
  query = query.by_dya
  titel = \"T\"
  x = n
  y = n
}
             plt \"z\" { type = \"bar\" }
             filter \"f\" { plot = plot.dialy }
",
        )
        .into_iter()
        .map(|d| d.message)
        .collect();
        for wanted in [
            "unknown attribute: pth; did you mean \"path\"?",
            "unknown attribute: titel; did you mean \"title\"?",
            "Unknown block: \"plt\"; the file holds source, query, plot and filter blocks; did you mean \"plot\"?",
            "which the file does not define; did you mean \"by_day\"?",
            "which the file does not define; did you mean \"daily\"?",
        ] {
            assert!(found.iter().any(|m| m.contains(wanted)), "{wanted}: {found:?}");
        }
    }

    /// A misspelled filter or column, swapped letters included, gets the one
    /// meant; the column only once DuckDB has said what the query returns.
    #[test]
    fn a_misspelled_filter_or_column_gets_the_one_meant() {
        let found: Vec<String> = validate_err(
            "query \"q\" { sql = \"SELECT name, amount FROM t WHERE $nmae\" }
             plot \"names\" {
  type = \"bar\"
  query = query.q
  x = name
  y = amount
}
             filter \"name\" { plot = plot.names }
",
        )
        .into_iter()
        .map(|d| d.message)
        .collect();
        assert!(
            found
                .iter()
                .any(|m| m.ends_with("named \"nmae\"; did you mean \"name\"?")),
            "{found:?}"
        );

        let spec = validate_ok(
            "query \"q\" { sql = \"SELECT name, amount FROM t\" }
             plot \"p\" {
  type = \"line\"
  query = query.q
  x = name
  y = amont
}
",
        );
        let returns = |_: &str| -> Result<Vec<(String, String)>, String> {
            Ok(vec![
                ("name".to_string(), "VARCHAR".to_string()),
                ("amount".to_string(), "DOUBLE".to_string()),
            ])
        };
        let found: Vec<String> = check_columns(&spec, &returns)
            .into_iter()
            .map(|d| d.message)
            .collect();
        assert!(
            found
                .iter()
                .any(|m| m.ends_with("it returns: name, amount; did you mean \"amount\"?")),
            "{found:?}"
        );
    }

    /// A reference written as a string, or a misspelled type, is answered
    /// with the line to write rather than a placeholder to fill in.
    #[test]
    fn a_slip_is_answered_with_the_line_meant() {
        let messages = |source: &str| -> Vec<String> {
            validate_err(source)
                .into_iter()
                .map(|d| d.message)
                .collect()
        };
        let plot = |query: &str, kind: &str| {
            format!(
                "query \"rows\" {{ sql = \"SELECT 1 AS n\" }}
                 plot \"p\" {{
  type = \"{kind}\"
  query = {query}
}}
"
            )
        };
        for written in ["\"rows\"", "\"query.rows\"", "rows"] {
            let found = messages(&plot(written, "table"));
            assert!(
                found.contains(&"query names a query block: query = query.rows".to_string()),
                "{written}: {found:?}"
            );
        }
        let found = messages(&plot("\"my rows\"", "table"));
        assert!(found[0].ends_with("query = query.some_name"), "{found:?}");

        let found = messages(&plot("query.rows", "barr"));
        assert!(found[0].contains("did you mean \"bar\"?"), "{found:?}");
        let found = messages(&plot("query.rows", "histogram"));
        assert!(!found[0].contains("did you mean"), "{found:?}");

        let found = messages(
            "query \"q\" { sql = \"SELECT 1 AS n\" }
             plot \"p\" {
  type = \"bar\"
  query = query.q
  x = n
  y = n
}
             filter \"f\" { plot = \"p\" }
",
        );
        assert!(
            found.contains(&"plot names the plot a value is picked on: plot = plot.p".to_string()),
            "{found:?}"
        );
    }

    #[test]
    fn a_filter_picks_on_a_bar_or_a_table_and_queries_read_it() {
        let spec = validate_ok(FILTERED);
        assert_eq!(spec.filters.len(), 2);
        // A bar's column defaults to its x; a table's is as written.
        assert_eq!(spec.filters[0].column, "channel");
        assert_eq!(spec.filters[1].column, "id");
        let daily = spec.queries.iter().find(|q| q.name == "daily").unwrap();
        let used: Vec<&str> = spec
            .filters_of(daily)
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(used, ["channel"]);
    }

    #[test]
    fn filter_mistakes_are_named() {
        let unknown = FILTERED.replace("WHERE $channel", "WHERE $chanel");
        let messages: Vec<String> = validate_err(&unknown)
            .into_iter()
            .map(|d| d.message)
            .collect();
        assert!(
            messages
                .iter()
                .any(|m| m.contains("$chanel") && m.contains("no filter block")),
            "{messages:?}"
        );

        let on_a_line = FILTERED.replace("plot = plot.channels", "plot = plot.daily");
        let messages: Vec<String> = validate_err(&on_a_line)
            .into_iter()
            .map(|d| d.message)
            .collect();
        assert!(
            messages.iter().any(|m| m.contains("a line")),
            "{messages:?}"
        );

        let missing = FILTERED.replace("plot = plot.channels", "plot = plot.nope");
        let messages: Vec<String> = validate_err(&missing)
            .into_iter()
            .map(|d| d.message)
            .collect();
        assert!(
            messages.iter().any(|m| m.contains("does not define")),
            "{messages:?}"
        );

        let table_without_column = FILTERED.replace("  column = id\n", "");
        let messages: Vec<String> = validate_err(&table_without_column)
            .into_iter()
            .map(|d| d.message)
            .collect();
        assert!(
            messages.iter().any(|m| m.contains("name the column")),
            "{messages:?}"
        );

        let bad_name = FILTERED.replace("filter \"channel\"", "filter \"sales-channel\"");
        let messages: Vec<String> = validate_err(&bad_name)
            .into_iter()
            .map(|d| d.message)
            .collect();
        assert!(
            messages.iter().any(|m| m.contains("letters, digits")),
            "{messages:?}"
        );
    }

    #[test]
    fn a_filter_column_the_picked_query_lacks_is_caught_with_a_database() {
        let spec = validate_ok(&FILTERED.replace("column = id", "column = nope"));
        let lookup = |name: &str| -> Result<Vec<(String, String)>, String> {
            Ok(match name {
                "by_channel" => vec![
                    ("channel".into(), "VARCHAR".into()),
                    ("revenue".into(), "DOUBLE".into()),
                ],
                "rows" => vec![
                    ("id".into(), "BIGINT".into()),
                    ("channel".into(), "VARCHAR".into()),
                ],
                _ => vec![
                    ("date".into(), "DATE".into()),
                    ("orders".into(), "BIGINT".into()),
                ],
            })
        };
        let messages: Vec<String> = check_columns(&spec, &lookup)
            .into_iter()
            .map(|d| d.message)
            .collect();
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert!(messages[0].contains("\"nope\""), "{messages:?}");
    }

    const GOOD: &str = r#"
query "latency" {
  sql = <<SQL
    SELECT timestamp, service, avg(latency) AS latency FROM logs
    GROUP BY timestamp, service
  SQL
}

plot "latency" {
  type   = "line"
  query  = query.latency
  x      = timestamp
  y      = latency
  series = service
  title  = "Latency by service"
}

plot "raw" {
  type  = "table"
  query = query.latency
  x     = timestamp
}
"#;

    #[test]
    fn a_good_spec_validates() {
        let spec = validate_ok(GOOD);
        assert_eq!(spec.queries.len(), 1);
        assert_eq!(spec.plots.len(), 2);
        assert_eq!(spec.plots[0].kind, "line");
        assert_eq!(spec.plots[0].query, "latency");
        assert_eq!(spec.plots[1].y, None, "a table needs no y");

        // Blocks carry their kind keyword's position and their name's span.
        let query = &spec.queries[0];
        assert_eq!((query.line, query.col), (2, 1));
        assert_eq!(&GOOD[query.span.0..query.span.1], "query");
        assert_eq!(&GOOD[query.name_span.0..query.name_span.1], "\"latency\"");
        let raw = &spec.plots[1];
        assert_eq!(&GOOD[raw.span.0..raw.span.1], "plot");
        assert_eq!(&GOOD[raw.name_span.0..raw.name_span.1], "\"raw\"");
    }

    #[test]
    fn every_mistake_is_said_in_one_pass() {
        let source = r#"
query "a" { sql = "SELECT 1" }
query "a" { sql = "SELECT 2" }
plot "p" {
  type  = "donut"
  query = query.missing
  x     = timestamp
}
plot "q" {
  type  = "line"
  query = query.a
}
wat "huh" {}
"#;
        let diagnostics = validate_err(source);
        let messages: Vec<&str> = diagnostics.iter().map(|d| d.message.as_str()).collect();
        assert!(
            messages.iter().any(|m| m.contains("Duplicate query")),
            "{messages:?}"
        );
        assert!(
            messages.iter().any(|m| m.contains("\"donut\"")),
            "{messages:?}"
        );
        assert!(
            messages.iter().any(|m| m.contains("does not define")),
            "{messages:?}"
        );
        assert!(
            messages.iter().any(|m| m.contains("requires x")),
            "{messages:?}"
        );
        assert!(
            messages.iter().any(|m| m.contains("requires y")),
            "{messages:?}"
        );
        assert!(
            messages.iter().any(|m| m.contains("Unknown block")),
            "{messages:?}"
        );

        // Each diagnostic points: attribute mistakes at the attribute's name,
        // block mistakes at the kind keyword.
        let duplicate = diagnostics
            .iter()
            .find(|d| d.message.contains("Duplicate query"))
            .unwrap();
        assert_eq!((duplicate.line, duplicate.col), (3, 1));
        assert_eq!(&source[duplicate.span.0..duplicate.span.1], "query");

        let pie = diagnostics
            .iter()
            .find(|d| d.message.contains("\"donut\""))
            .unwrap();
        assert_eq!((pie.line, pie.col), (5, 3));
        assert_eq!(&source[pie.span.0..pie.span.1], "type");

        let missing = diagnostics
            .iter()
            .find(|d| d.message.contains("does not define"))
            .unwrap();
        assert_eq!((missing.line, missing.col), (6, 3));
        assert_eq!(&source[missing.span.0..missing.span.1], "query");

        let unknown = diagnostics
            .iter()
            .find(|d| d.message.contains("Unknown block"))
            .unwrap();
        assert_eq!((unknown.line, unknown.col), (13, 1));
        assert_eq!(&source[unknown.span.0..unknown.span.1], "wat");
    }

    #[test]
    fn diagnostics_carry_columns_and_spans_with_heredocs() {
        let source = r#"
query "q" {
  sql = <<SQL
    SELECT 1
  SQL
  bogus = 1
}
plot "p" { type = "line" query = query.q x = timestamp }
"#;
        let diagnostics = validate_err(source);
        // The unknown attribute below the heredoc points at its own name.
        let bogus = diagnostics
            .iter()
            .find(|d| d.message.contains("unknown attribute: bogus"))
            .unwrap();
        assert_eq!((bogus.line, bogus.col), (6, 3));
        assert_eq!(&source[bogus.span.0..bogus.span.1], "bogus");
        // A whole-block complaint points at the kind keyword.
        let requires_y = diagnostics
            .iter()
            .find(|d| d.message.contains("requires y"))
            .unwrap();
        assert_eq!((requires_y.line, requires_y.col), (8, 1));
        assert_eq!(&source[requires_y.span.0..requires_y.span.1], "plot");
    }

    #[test]
    fn locate_finds_blocks_attrs_and_refs() {
        // GOOD's layout, 1-based: the query block spans lines 2-7 (heredoc
        // included), plot "latency" lines 9-16, plot "raw" lines 18-22.
        let spec = validate_ok(GOOD);

        // On `latency` of `query  = query.latency` (line 11): the second
        // segment of the reference in plot "latency"'s query attribute.
        let Some(Hit::Ref {
            block,
            attr,
            segments,
            segment,
            span,
        }) = spec.locate(11, 20)
        else {
            panic!("a reference segment: {:?}", spec.locate(11, 20));
        };
        assert_eq!(
            (block.as_str(), attr.as_str(), segment),
            ("latency", "query", 1)
        );
        assert_eq!(segments, ["query", "latency"]);
        assert_eq!(&GOOD[span.0..span.1], "latency");

        // On the first segment, and on a bare single-segment reference.
        assert!(matches!(
            spec.locate(11, 14),
            Some(Hit::Ref { segment: 0, .. })
        ));
        assert!(matches!(
            spec.locate(12, 15),
            Some(Hit::Ref {
                attr,
                segment: 0,
                ..
            }) if attr == "x"
        ));

        // On an attribute name.
        assert_eq!(
            spec.locate(14, 4),
            Some(Hit::Attr {
                block: "latency".into(),
                name: "series".into(),
            })
        );

        // Inside the query's heredoc, and on the block header: the block.
        assert_eq!(
            spec.locate(4, 10),
            Some(Hit::Block {
                kind: "query".into(),
                name: "latency".into(),
                name_span: spec.queries[0].name_span,
            })
        );
        assert!(matches!(spec.locate(2, 3), Some(Hit::Block { .. })));

        // Between blocks and past the last one: nothing.
        assert_eq!(spec.locate(8, 1), None);
        assert_eq!(spec.locate(23, 1), None);
    }

    #[test]
    fn columns_check_against_a_live_query() {
        let spec = validate_ok(GOOD);
        let columns = |_: &str| -> Result<Vec<(String, String)>, String> {
            Ok(vec![
                ("timestamp".into(), "TIMESTAMP".into()),
                ("service".into(), "VARCHAR".into()),
                ("latency".into(), "DOUBLE".into()),
            ])
        };
        assert!(check_columns(&spec, &columns).is_empty());

        let bad = validate_ok(
            r#"
query "q" { sql = "SELECT 1" }
plot "p" { type = "bar" query = query.q x = nope y = service }
"#,
        );
        let diagnostics = check_columns(&bad, &columns);
        assert!(
            diagnostics.iter().any(|d| d.message.contains("\"nope\"")),
            "{diagnostics:?}"
        );
        assert!(
            diagnostics
                .iter()
                .any(|d| d.message.contains("not numeric")),
            "{diagnostics:?}"
        );
    }

    #[test]
    fn quoted_column_names_work_where_identifiers_cannot() {
        let spec = validate_ok(
            r#"
query "q" { sql = "SELECT 1" }
plot "p" { type = "line" query = query.q x = "Order Date" y = revenue }
"#,
        );
        assert_eq!(spec.plots[0].x, "Order Date");
    }

    #[test]
    fn pies_and_maps_validate() {
        let spec = validate_ok(
            r#"
query "q" { sql = "SELECT 1" }
plot "share" { type = "pie" query = query.q x = channel y = total }
plot "where" {
  type  = "map"
  query = query.q
  lat   = geo_lat
  lng   = geo_lng
  color = type
}
plot "guessed" { type = "map" query = query.q }
"#,
        );
        assert_eq!(spec.plots[0].kind, "pie");
        let map = &spec.plots[1];
        assert_eq!(map.lat.as_deref(), Some("geo_lat"));
        assert_eq!(map.lng.as_deref(), Some("geo_lng"));
        assert_eq!(map.color.as_deref(), Some("type"));
        // A map needs neither x nor y, and may leave its coordinates to the
        // column names.
        assert_eq!(spec.plots[2].lat, None);
    }

    #[test]
    fn attributes_a_type_has_no_use_for_are_mistakes() {
        let diagnostics = validate_err(
            r#"
query "q" { sql = "SELECT 1" }
plot "a" { type = "map" query = query.q x = lng y = lat }
plot "b" { type = "line" query = query.q x = t y = v lat = geo_lat }
plot "c" { type = "pie" query = query.q x = t y = v series = s }
"#,
        );
        let messages: Vec<&str> = diagnostics.iter().map(|d| d.message.as_str()).collect();
        assert!(
            messages.iter().any(|m| m.contains("takes no x")),
            "{messages:?}"
        );
        assert!(
            messages.iter().any(|m| m.contains("takes no y")),
            "{messages:?}"
        );
        assert!(
            messages.iter().any(|m| m.contains("lat is for map plots")),
            "{messages:?}"
        );
        assert!(
            messages.iter().any(|m| m.contains("takes no series")),
            "{messages:?}"
        );
        // Each points at the attribute, on its own line.
        let lat = diagnostics
            .iter()
            .find(|d| d.message.contains("lat is for map plots"))
            .unwrap();
        assert_eq!(lat.line, 4);
    }

    #[test]
    fn a_map_checks_its_coordinates_against_the_query() {
        let spec = validate_ok(
            r#"
query "q" { sql = "SELECT 1" }
plot "named" { type = "map" query = query.q lat = geo_lat lng = code }
plot "guessed" { type = "map" query = query.q }
"#,
        );
        let stations = |_: &str| -> Result<Vec<(String, String)>, String> {
            Ok(vec![
                ("code".into(), "VARCHAR".into()),
                ("geo_lat".into(), "DOUBLE".into()),
                ("geo_lng".into(), "DOUBLE".into()),
            ])
        };
        let diagnostics = check_columns(&spec, &stations);
        // A text longitude places nothing; the guessed map finds both.
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(
            diagnostics[0].message.contains("lng = \"code\""),
            "{diagnostics:?}"
        );

        let no_coordinates = |_: &str| -> Result<Vec<(String, String)>, String> {
            Ok(vec![("code".into(), "VARCHAR".into())])
        };
        let diagnostics = check_columns(&spec, &no_coordinates);
        assert!(
            diagnostics
                .iter()
                .any(|d| d.message.contains("names no lat") && d.message.contains("guessed")),
            "{diagnostics:?}"
        );
        assert!(
            diagnostics
                .iter()
                .any(|d| d.message.contains("\"geo_lat\"")),
            "a named column the query lacks is reported: {diagnostics:?}"
        );
    }

    #[test]
    fn a_map_takes_a_size_its_scale_and_tooltip_columns() {
        let spec = validate_ok(
            r#"
query "q" { sql = "SELECT 1" }
plot "m" {
  type = "map"
  query = query.q
  size = requests
  size_scale = "log"
  tooltip = [place, requests, "Unique IPs"]
}
"#,
        );
        let map = &spec.plots[0];
        assert_eq!(map.size.as_deref(), Some("requests"));
        assert_eq!(map.size_scale.as_deref(), Some("log"));
        assert_eq!(
            map.tooltip.as_deref(),
            Some(&["place".to_string(), "requests".into(), "Unique IPs".into()][..])
        );
    }

    #[test]
    fn size_tooltip_and_their_scale_are_checked() {
        let diagnostics = validate_err(
            r#"
query "q" { sql = "SELECT 1" }
plot "a" { type = "map" query = query.q size = n size_scale = "cubic" }
plot "b" { type = "map" query = query.q size_scale = "log" }
plot "c" { type = "map" query = query.q tooltip = [] }
plot "d" { type = "map" query = query.q tooltip = place }
plot "e" { type = "bar" query = query.q x = t y = v size = n }
"#,
        );
        let messages: Vec<&str> = diagnostics.iter().map(|d| d.message.as_str()).collect();
        let has = |needle: &str| messages.iter().any(|m| m.contains(needle));
        assert!(has("Unknown size_scale: \"cubic\""), "{messages:?}");
        assert!(has("set size to a numeric column too"), "{messages:?}");
        assert!(has("lists at least one column"), "{messages:?}");
        assert!(has("tooltip is a list of columns"), "{messages:?}");
        assert!(has("size is for map plots"), "{messages:?}");
    }

    #[test]
    fn size_and_tooltip_columns_must_exist_and_size_must_be_a_number() {
        let spec = validate_ok(
            r#"
query "q" { sql = "SELECT 1" }
plot "m" {
  type = "map"
  query = query.q
  lat = lat
  lng = lng
  size = place
  tooltip = [place, nope]
}
"#,
        );
        let columns = |_: &str| {
            Ok(vec![
                ("lat".to_string(), "DOUBLE".to_string()),
                ("lng".to_string(), "DOUBLE".to_string()),
                ("place".to_string(), "VARCHAR".to_string()),
            ])
        };
        let diagnostics = check_columns(&spec, &columns);
        let messages: Vec<&str> = diagnostics.iter().map(|d| d.message.as_str()).collect();
        assert!(
            messages
                .iter()
                .any(|m| m.contains("size = \"place\" (VARCHAR), which is not numeric")),
            "{messages:?}"
        );
        assert!(
            messages.iter().any(|m| m.contains("tooltip = \"nope\"")),
            "{messages:?}"
        );
    }

    #[test]
    fn sources_cards_and_widths_validate() {
        let spec = validate_ok(
            r#"
source "orders" { path = "exports/*.parquet" }
query "q" { sql = "SELECT count(*) AS n FROM orders" }
plot "n" { type = "card" query = query.q value = n title = "Orders" }
plot "first" { type = "card" query = query.q }
plot "half" { type = "bar" query = query.q x = n y = n width = 6 }
"#,
        );
        assert_eq!(spec.sources[0].name, "orders");
        assert_eq!(spec.sources[0].path, "exports/*.parquet");
        assert_eq!(spec.plots[0].value.as_deref(), Some("n"));
        assert_eq!(spec.plots[1].value, None, "a card may leave its column out");
        let widths: Vec<u8> = spec.plots.iter().map(Plot::width).collect();
        assert_eq!(widths, [3, 3, 6]);
    }

    #[test]
    fn cards_take_a_note_and_a_tone_and_text_panels_take_no_query() {
        let spec = validate_ok(
            r#"
query "q" { sql = "SELECT 2999 AS n, 'Sat, Jul 11' AS day" }
plot "head" {
  type  = "text"
  title = "System overview"
  text  = "24 stations, Oct 2025 to Sep 2026"
}
plot "busiest" { type = "card" query = query.q value = n note = day }
plot "trips" { type = "card" query = query.q note = "All riders" tone = "warning" }
plot "line" { type = "text" text = <<T
  A heading needs no title.
T
}
"#,
        );
        assert_eq!(spec.plots[0].kind, "text");
        assert_eq!(spec.plots[0].query, "", "a text panel draws no query");
        assert_eq!(spec.plots[0].width(), 12);
        assert_eq!(spec.plots[1].note, Some(Note::Column("day".into())));
        assert_eq!(spec.plots[2].note, Some(Note::Text("All riders".into())));
        assert_eq!(spec.plots[2].tone.as_deref(), Some("warning"));
        assert!(spec.plots[3].title.is_none());
    }

    #[test]
    fn a_format_is_one_of_the_named_and_only_where_numbers_are_drawn() {
        let spec = validate_ok(
            r#"
query "q" { sql = "SELECT 1 AS n" }
plot "a" { type = "card" query = query.q format = "usd" }
plot "b" { type = "line" query = query.q x = n y = n format = "pct1" }
"#,
        );
        assert_eq!(spec.plots[0].format.as_deref(), Some("usd"));
        assert_eq!(spec.plots[1].format.as_deref(), Some("pct1"));

        let diagnostics = validate_err(
            r#"
query "q" { sql = "SELECT 1 AS n, 2 AS lat, 3 AS lng" }
plot "a" { type = "card" query = query.q format = "usdd" }
plot "b" { type = "map" query = query.q format = "num0" }
plot "c" { type = "table" query = query.q format = "num0" }
"#,
        );
        let messages: Vec<&str> = diagnostics.iter().map(|d| d.message.as_str()).collect();
        let has = |needle: &str| messages.iter().any(|m| m.contains(needle));
        assert!(has("Unknown format: \"usdd\""), "{messages:?}");
        assert!(
            has("usd"),
            "a near miss names the format meant: {messages:?}"
        );
        assert!(has("a map takes no format"), "{messages:?}");
        assert!(has("a table takes no format"), "{messages:?}");
    }

    #[test]
    fn a_card_takes_a_delta_and_its_mistakes_are_said() {
        let spec = validate_ok(
            r#"
query "q" { sql = "SELECT 1 AS n, 0.1 AS growth" }
plot "a" { type = "card" query = query.q value = n delta = growth delta_format = "pct1" down_is_good = true }
"#,
        );
        assert_eq!(spec.plots[0].delta.as_deref(), Some("growth"));
        assert_eq!(spec.plots[0].delta_format.as_deref(), Some("pct1"));
        assert!(spec.plots[0].down_is_good);

        let diagnostics = validate_err(
            r#"
query "q" { sql = "SELECT 1 AS n" }
plot "a" { type = "card" query = query.q delta = n delta_format = "pctt" }
plot "b" { type = "card" query = query.q down_is_good = "yes" }
plot "c" { type = "line" query = query.q x = n y = n delta = n }
"#,
        );
        let messages: Vec<&str> = diagnostics.iter().map(|d| d.message.as_str()).collect();
        let has = |needle: &str| messages.iter().any(|m| m.contains(needle));
        assert!(has("Unknown delta_format: \"pctt\""), "{messages:?}");
        assert!(has("down_is_good is true or false"), "{messages:?}");
        assert!(
            has("down_is_good shapes a card's change; set delta"),
            "{messages:?}"
        );
        assert!(has("delta is for card plots"), "{messages:?}");
    }

    #[test]
    fn note_tone_and_text_mistakes_are_said() {
        let diagnostics = validate_err(
            r#"
query "q" { sql = "SELECT 1 AS n" }
plot "a" { type = "card" query = query.q tone = "red" }
plot "b" { type = "line" query = query.q x = n y = n note = "x" tone = "good" }
plot "c" { type = "text" query = query.q title = "T" }
plot "d" { type = "text" }
plot "e" { type = "bar" query = query.q x = n y = n text = "words" }
"#,
        );
        let messages: Vec<&str> = diagnostics.iter().map(|d| d.message.as_str()).collect();
        let has = |needle: &str| messages.iter().any(|m| m.contains(needle));
        assert!(has("Unknown tone: \"red\""), "{messages:?}");
        assert!(has("note is for card plots"), "{messages:?}");
        assert!(has("tone is for card plots"), "{messages:?}");
        assert!(
            has("A text panel holds a title and text, and draws no query; it takes no query"),
            "{messages:?}"
        );
        assert!(has("text panel \"d\" shows nothing"), "{messages:?}");
        assert!(has("text is for text panels"), "{messages:?}");
    }

    #[test]
    fn source_card_and_width_mistakes_are_said() {
        let diagnostics = validate_err(
            r#"
source "orders" { path = "o.csv" }
source "ORDERS" { path = "p.csv" }
source "has space" { path = "o.csv" }
source "nopath" { glob = "o.csv" }
source "book" { path = "b.xlsx" }
query "q" { sql = "SELECT 1" }
plot "a" { type = "card" query = query.q y = n series = s }
plot "b" { type = "line" query = query.q x = t y = v value = v }
plot "c" { type = "line" query = query.q x = t y = v width = 0 }
plot "d" { type = "line" query = query.q x = t y = v width = "6" }
"#,
        );
        let messages: Vec<&str> = diagnostics.iter().map(|d| d.message.as_str()).collect();
        let has = |needle: &str| messages.iter().any(|m| m.contains(needle));
        assert!(has("Duplicate source name: \"ORDERS\""), "{messages:?}");
        assert!(has("source \"has space\""), "{messages:?}");
        assert!(has("unknown attribute: glob"), "{messages:?}");
        assert!(has("requires path"), "{messages:?}");
        assert!(has("A workbook cannot be a source"), "{messages:?}");
        assert!(has("A card shows one value; it takes no y"), "{messages:?}");
        assert!(
            has("A card shows one value; it takes no series"),
            "{messages:?}"
        );
        assert!(has("value is for card plots"), "{messages:?}");
        assert_eq!(
            messages
                .iter()
                .filter(|m| m.starts_with("width is"))
                .count(),
            2,
            "{messages:?}"
        );
        // A card needs no x or y.
        assert!(!has("requires x") && !has("requires y"), "{messages:?}");
    }
}
