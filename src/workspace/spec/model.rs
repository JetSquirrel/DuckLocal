//! What the tree means: three block kinds, a fixed set of attributes, and
//! references that must resolve.
//!
//! The rules a `.dash` file lives by:
//!
//! * a `source` block names data files: one `path` (a file or a glob, relative
//!   to the `.dash` file), and its name is a relation every query may read;
//! * a `query` block holds one `sql` attribute — one statement, nothing else;
//! * a `plot` block holds `type`, `query`, `x` and `y`, plus an optional
//!   `series` and `title`; a `table` shows its query's every column and
//!   needs neither `x` nor `y`;
//! * a `pie` takes `x` (the slices) and `y` (their sizes), and no `series`;
//! * a `histogram` takes a numeric `x` alone, and counts the rows per range;
//! * a `map` takes `lat` and `lng` instead of `x` and `y` — either may be left
//!   out when a column's name says what it is (`geo_lat`, `longitude`) — and
//!   optionally `color`, `size` (with `size_scale`, `"sqrt"` or `"log"`) and
//!   `tooltip`, a list of the columns its tooltip shows;
//! * a `card` shows one number: its `value` column (the first column when left
//!   out) from the query's first row, and takes no `x`, `y` or `series`;
//! * a `timeline` places one event per row along `x`, a time column, at its
//!   distance in time from the others, in a swim lane per value of an optional
//!   `series`; `caption` names the column that says what happened, and
//!   `tooltip` the columns shown on hover;
//! * `width` is how many of the dashboard's twelve columns a plot spans —
//!   plots fill a row left to right and wrap; 12 unless a card, which is 3;
//! * `left` is the column a plot starts at, 0 to 11, and `height` how many
//!   grid rows it stands, 1 to 100 (see `grid.rs`): a plot that says where it
//!   stands is dropped there, under whatever already stands in its columns,
//!   rather than after the plot before it. Dragging a plot writes both;
//! * a `filter` block names a plot a click picks a value on — a `bar` (its
//!   bars) or a `table` (its rows) — and optionally the `column` whose value
//!   is picked (a bar's `x` when left out; a table must name one); a query
//!   reads it as `$name`, a predicate (see `filter.rs`); on a bar,
//!   `multiple = true` lets clicks collect several values;
//! * a `filter` block may instead take a `type` — `"time"`, `"string"` or
//!   `"number"` — and a `column`, and is typed into a box above the plots as
//!   a Malloy filter expression (`last 30 days`, `web%, -test`, `>= 10`),
//!   starting at its optional `default` (see `expression.rs`);
//! * one optional `dashboard` block holds settings for the whole file:
//!   `timezone`, the zone every `TIMESTAMPTZ` is shown in (see `zone.rs`);
//! * `query = query.latency` names a query block that exists;
//! * `x`, `y`, `series` name result columns — as bare identifiers when the
//!   column allows it, as strings when it does not (`"Revenue (USD)"`).
//!
//! Everything here is checked without a database. What a column name resolves
//! *to* — whether the query returns it, whether `y` is numeric — needs a
//! connection, and that half lives in `mod.rs` behind `--database`.

use std::collections::HashSet;

use super::format::{NumberFormat, FORMATS};
use super::syntax::{self, Attr, Block, File, RefSite, Value};

/// The plot types the format knows. Each is a promise the renderer can keep:
/// x/y for the continuous ones, `stacked_bar` (its parts the series), `pie`
/// and `heatmap` (its rows the series),
/// a numeric x alone for `histogram`, anything tabular for `table`,
/// coordinates for `map`, words and no query at all for `text`.
pub(crate) const PLOT_TYPES: &[&str] = &[
    "line",
    "bar",
    "stacked_bar",
    "area",
    "scatter",
    "pie",
    "heatmap",
    "histogram",
    "map",
    "shape",
    "timeline",
    "table",
    "card",
    "text",
];

/// The attributes a `timeline` takes besides type, query, title, description
/// and width.
const TIMELINE_ATTRS: &[&str] = &["x", "series", "caption", "tooltip"];

/// The attributes a `shape` takes besides type, query, title, description
/// and the grid's.
const SHAPE_ATTRS: &[&str] = &[
    "geometry",
    "x",
    "y",
    "color",
    "facet",
    "contours",
    "bandwidth",
    "tooltip",
];

/// The attributes only a `shape` takes.
const SHAPE_ONLY_ATTRS: &[&str] = &["geometry", "facet", "contours", "bandwidth"];

/// The attributes only a `map` takes.
const MAP_ATTRS: &[&str] = &["lat", "lng", "color", "size", "size_scale", "tooltip"];

/// The attributes only a `card` takes.
const CARD_ATTRS: &[&str] = &[
    "value",
    "note",
    "tone",
    "delta",
    "delta_format",
    "down_is_good",
];

/// What a `card`'s `tone` may say: the series accent, or a status.
pub(crate) const TONES: &[&str] = &["accent", "good", "warning", "critical"];

/// The dashboard's grid: a row is this many columns wide.
pub(crate) const GRID_COLUMNS: u8 = 12;

/// The most grid rows a plot's `height` may say.
pub(crate) const GRID_HEIGHT_MAX: u8 = 100;

/// How a map's `size` may scale its points.
pub(crate) const SIZE_SCALES: &[&str] = &["sqrt", "log"];

/// The plot types a filter can pick a value on: a bar, stacked or not, by
/// its band, a table by its row.
pub(crate) const FILTER_PLOTS: &[&str] = &["bar", "stacked_bar", "table"];

#[derive(Debug, Clone)]
pub(crate) struct Spec {
    pub sources: Vec<Source>,
    pub views: Vec<View>,
    pub queries: Vec<Query>,
    pub plots: Vec<Plot>,
    pub filters: Vec<Filter>,
    /// The `dashboard` block's `timezone`, as written and known to parse.
    pub timezone: Option<String>,
    /// The `dashboard` block's `model`: the semantic model metric queries
    /// ask, relative to the file. `None` looks for one beside it.
    pub model: Option<String>,
    /// Where every block and attribute sits in the source, in source order,
    /// for `Spec::locate`.
    sites: Vec<Site>,
}

/// Data files under a name the queries read: `source "orders" { path = ... }`.
#[derive(Debug, Clone)]
pub(crate) struct Source {
    pub name: String,
    /// As written: a file or a glob, relative to the `.dash` file's folder
    /// unless absolute or `~`-led. `source::resolve` makes it a real path.
    pub path: String,
    pub line: usize,
    /// The quoted name's span, quotes included: the definition target.
    pub name_span: (usize, usize),
}

/// A SELECT under a name the queries read, written once:
/// `view "events" { sql = ... }`. See `source::expand`.
#[derive(Debug, Clone)]
pub(crate) struct View {
    pub name: String,
    pub sql: String,
    /// Line and column of the block's kind keyword.
    pub line: usize,
    pub col: usize,
    /// The kind keyword's span: where the block starts.
    pub span: (usize, usize),
    /// The quoted name's span, quotes included: the definition target.
    pub name_span: (usize, usize),
}

#[derive(Debug, Clone)]
pub(crate) struct Query {
    pub name: String,
    /// Empty for a metric query, whose SQL the model writes.
    pub sql: String,
    /// What a query that asks the semantic model by metric name asks.
    pub metric: Option<MetricRequest>,
    /// Line and column of the block's kind keyword.
    pub line: usize,
    pub col: usize,
    /// The kind keyword's span: where the block starts.
    pub span: (usize, usize),
    /// The quoted name's span, quotes included: the definition target.
    pub name_span: (usize, usize),
}

/// A `query` block that names metrics instead of holding SQL: the request
/// `ducklocal metrics compile` takes, in the same words (see `metric.rs`).
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct MetricRequest {
    pub metrics: Vec<String>,
    /// `dataset.field`, or `dataset.field:grain`.
    pub by: Vec<String>,
    /// Conditions over `dataset.field` or metric names; they may read
    /// `$filter`s.
    pub filters: Vec<String>,
    /// An output column, and whether it is in descending order.
    pub order_by: Vec<(String, bool)>,
    pub limit: Option<u64>,
}

impl Query {
    /// The text its `$name`s are read from: its SQL, or a metric query's
    /// conditions.
    pub(crate) fn filter_text(&self) -> String {
        match &self.metric {
            Some(request) => request.filters.join("\n"),
            None => self.sql.clone(),
        }
    }

    /// What it asks, as one text: its SQL, or a metric request written out
    /// — what tells one version of the query from another.
    pub(crate) fn text(&self) -> String {
        match &self.metric {
            None => self.sql.clone(),
            Some(request) => {
                let mut text = format!("metrics {}", request.metrics.join(", "));
                if !request.by.is_empty() {
                    text.push_str(&format!(" by {}", request.by.join(", ")));
                }
                for filter in &request.filters {
                    text.push_str(&format!(" where {filter}"));
                }
                for (name, descending) in &request.order_by {
                    text.push_str(&format!(
                        " order by {name}{}",
                        if *descending { " desc" } else { "" }
                    ));
                }
                if let Some(limit) = request.limit {
                    text.push_str(&format!(" limit {limit}"));
                }
                text
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Plot {
    pub name: String,
    pub kind: String,
    /// The name of the query block this plot draws.
    pub query: String,
    pub x: String,
    pub y: Option<String>,
    pub series: Option<String>,
    pub title: Option<String>,
    /// What the plot shows and how to read it: behind an info mark beside
    /// the title, shown on hover, as a Grafana panel's description is.
    pub description: Option<String>,
    /// A `map`'s coordinate columns; `None` finds them by name.
    pub lat: Option<String>,
    pub lng: Option<String>,
    /// The column a `map` colors its points by; `None` picks one.
    pub color: Option<String>,
    /// The numeric column a `map` sizes its points by, and the scale:
    /// `"sqrt"` (the default, area follows value) or `"log"`.
    pub size: Option<String>,
    pub size_scale: Option<String>,
    /// The columns a `map`'s tooltip lists; `None` picks the numbers.
    pub tooltip: Option<Vec<String>>,
    /// A `shape`'s WKT column; without it, `x` and `y` place points.
    pub geometry: Option<String>,
    /// The column a `shape` splits into small multiples by.
    pub facet: Option<String>,
    /// How many density bands a `shape` draws under its points; 0 for none.
    pub contours: Option<u32>,
    /// The density's smoothing, in the geometry's own units.
    pub bandwidth: Option<f64>,
    /// The column a `card` shows; `None` shows the first.
    pub value: Option<String>,
    /// The line under a `card`'s value.
    pub note: Option<Note>,
    /// A `card`'s colour, one of [`TONES`]; `None` is plain ink.
    pub tone: Option<String>,
    /// How the plot's numbers read, one of [`FORMATS`]; `None` is as before.
    pub format: Option<String>,
    /// The column in a `card`'s row that holds its change: drawn under the
    /// value with an arrow, green when the change is good.
    pub delta: Option<String>,
    /// How the change reads, one of [`FORMATS`]; `None` takes `format`.
    pub delta_format: Option<String>,
    /// A fall is the good direction: costs, latency, churn.
    pub down_is_good: bool,
    /// A `text` panel's words under its title.
    pub text: Option<String>,
    /// The column saying what each of a `timeline`'s events was.
    pub caption: Option<String>,
    /// Grid columns spanned as written; `Plot::width` applies the default.
    pub width: Option<u8>,
    /// The grid column the plot starts at, as written; `None` follows the
    /// plot before it.
    pub left: Option<u8>,
    /// Grid rows the plot stands, as written; `None` takes its kind's height.
    pub height: Option<u8>,
    /// Line and column of the block's kind keyword.
    pub line: usize,
    pub col: usize,
    /// The kind keyword's span: where the block starts.
    pub span: (usize, usize),
    /// The quoted name's span, quotes included: the definition target.
    pub name_span: (usize, usize),
}

/// A `card`'s note: words as written, or a column's value from the row the
/// card shows — so "Sat, Jul 11" can come from the same query as its number.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Note {
    Text(String),
    Column(String),
}

/// A value a click on one plot picks, or a person types, for the queries
/// that read `$name`.
#[derive(Debug, Clone)]
pub(crate) struct Filter {
    pub name: String,
    /// The plot block the value is picked on; empty for a typed filter.
    pub plot: String,
    /// The relation `column` is compared in, written `column = orders.day`:
    /// what a metric query needs, since the model names every field by its
    /// dataset. A click still picks the bare column from its plot's row.
    pub qualifier: Option<String>,
    /// What a typed filter compares and starts at; `None` for one picked on
    /// a plot.
    pub typed: Option<Typed>,
    /// The column picked and compared: as written, or the bar's `x`. Empty
    /// only while the file has diagnostics.
    pub column: String,
    /// Each click adds its value to the pick or takes it out, and a query
    /// reads any of them: `$name` is `IN (...)`.
    pub multiple: bool,
    pub line: usize,
    pub col: usize,
    pub span: (usize, usize),
    pub name_span: (usize, usize),
}

/// A filter a person types into a box above the plots, read as a Malloy
/// filter expression (see `expression.rs`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Typed {
    pub kind: super::expression::Kind,
    /// The text in force until someone types another; shown to parse.
    pub default: Option<String>,
}

impl Filter {
    /// The column as a predicate compares it: quoted, and after its relation
    /// when it names one.
    pub(crate) fn column_sql(&self) -> String {
        match &self.qualifier {
            Some(relation) => format!(
                "{}.{}",
                crate::sql::ident(relation),
                crate::sql::ident(&self.column)
            ),
            None => crate::sql::ident(&self.column),
        }
    }
}

impl Spec {
    /// The filters a query reads, by name, in the order its SQL names them.
    pub(crate) fn filters_of(&self, query: &Query) -> Vec<&Filter> {
        let mut used: Vec<&Filter> = Vec::new();
        for placeholder in super::filter::placeholders(&query.filter_text()) {
            if let Some(filter) = self.filters.iter().find(|f| f.name == placeholder.name) {
                if !used.iter().any(|f| f.name == filter.name) {
                    used.push(filter);
                }
            }
        }
        used
    }
}

/// One thing wrong with the file, with its line, column, and span. Semantic
/// checking collects rather than fails fast: a dashboard being written has
/// all its mistakes worth saying in one pass.
#[derive(Debug, Clone)]
pub(crate) struct Diagnostic {
    pub line: usize,
    // Only tests read it: the text output and the LSP use line and span.
    #[cfg_attr(not(test), allow(dead_code))]
    pub col: usize,
    pub span: (usize, usize),
    pub message: String,
}

impl Diagnostic {
    fn at_block_attr(block: &Block, attr_name: &str, message: impl Into<String>) -> Self {
        match block.attrs.iter().find(|a| a.name == attr_name) {
            Some(attr) => Self::at_attr(attr, message),
            None => Self::at_block(block, message),
        }
    }

    /// At an attribute's name: the precise thing that is wrong.
    fn at_attr(attr: &Attr, message: impl Into<String>) -> Self {
        Self {
            line: attr.line,
            col: attr.col,
            span: attr.name_span,
            message: message.into(),
        }
    }

    /// At a block's kind keyword: the fallback when the block as a whole is
    /// to blame and nothing inside it can be pointed at.
    fn at_block(block: &Block, message: impl Into<String>) -> Self {
        Self {
            line: block.line,
            col: block.col,
            span: block.kind_span,
            message: message.into(),
        }
    }
}

/// Where one block and its attributes sit in the source: the data
/// `Spec::locate` scans. Built from the syntax tree, kept in source order.
#[derive(Debug, Clone)]
struct Site {
    kind: String,
    name: String,
    name_span: (usize, usize),
    /// Line and column of the kind keyword.
    line: usize,
    col: usize,
    /// Line of the closing brace: with `line`, the block's extent.
    end_line: usize,
    end_col: usize,
    attrs: Vec<AttrSite>,
}

#[derive(Debug, Clone)]
struct AttrSite {
    name: String,
    /// Line and column of the attribute's name: its column range is
    /// `col .. col + name.len()` (names are ASCII identifiers).
    line: usize,
    col: usize,
    refs: Vec<RefSite>,
}

/// What a position in the source points at: the innermost named thing under
/// the cursor, for the editor features (hover, definition, completion) that
/// build on this.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Hit {
    /// On one segment of a reference like `query.latency`: the block and
    /// attribute holding it, every segment's name, which segment the cursor
    /// is on, and that segment's byte span.
    Ref {
        block: String,
        attr: String,
        segments: Vec<String>,
        segment: usize,
        span: (usize, usize),
    },
    /// On an attribute's name.
    Attr { block: String, name: String },
    /// Anywhere else inside a block — header, values, heredocs, whitespace.
    /// The name span is the block's definition target.
    Block {
        kind: String,
        name: String,
        name_span: (usize, usize),
    },
}

impl Plot {
    fn diagnostic(&self, message: String) -> Diagnostic {
        Diagnostic {
            line: self.line,
            col: self.col,
            span: self.span,
            message,
        }
    }

    /// How many of the grid's columns this plot spans: as written, or a
    /// quarter row for a card and the whole row for everything else.
    pub(crate) fn width(&self) -> u8 {
        self.width
            .unwrap_or(if self.kind == "card" { 3 } else { GRID_COLUMNS })
    }
}

impl Spec {
    /// The innermost named thing at `(line, col)` — both 1-based, columns in
    /// characters — or `None` outside every block. A linear scan; spec files
    /// are small. Usage:
    ///
    /// ```text
    /// // cursor on `latency` of `query = query.latency` inside plot "p":
    /// spec.locate(11, 20)
    /// // → Some(Hit::Ref { block: "p", attr: "query",
    /// //      segments: ["query", "latency"], segment: 1, span })
    /// // cursor on an attribute name:        Some(Hit::Attr { .. })
    /// // elsewhere inside a block:           Some(Hit::Block { .. })
    /// // between or outside blocks:          None
    /// ```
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
                for (index, segment) in reference.segments.iter().enumerate() {
                    if segment.line == line
                        && col >= segment.col
                        && col < segment.col + segment.name.chars().count()
                    {
                        return Some(Hit::Ref {
                            block: site.name.clone(),
                            attr: attr.name.clone(),
                            segments: reference.segments.iter().map(|s| s.name.clone()).collect(),
                            segment: index,
                            span: segment.span,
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

/// The spec as far as it goes, with what is wrong with it: each flawed block
/// left out, every other block kept. `check` goes on to run the queries that
/// made it in and check their plots' columns, so one run lists every mistake
/// rather than one stage of them at a time.
pub(crate) fn validate_partial(file: &File) -> (Spec, Vec<Diagnostic>) {
    let mut diagnostics = Vec::new();
    let mut queries = Vec::new();
    let mut plots = Vec::new();
    let mut sources = Vec::new();
    let mut views = Vec::new();
    let mut sites = Vec::new();
    let mut query_names: HashSet<String> = HashSet::new();
    let mut plot_names: HashSet<String> = HashSet::new();
    let mut source_names: HashSet<String> = HashSet::new();
    let mut filters = Vec::new();
    let mut filter_names: HashSet<String> = HashSet::new();
    let mut timezone = None;
    let mut model = None;
    let mut dashboard_seen = false;

    for block in &file.blocks {
        match block.kind.as_str() {
            "source" => {
                // SQL names are case-insensitive, so `Orders` and `orders`
                // would be one relation.
                if !source_names.insert(block.name.to_ascii_lowercase()) {
                    diagnostics.push(Diagnostic::at_block(
                        block,
                        if views.iter().any(|v: &View| v.name.eq_ignore_ascii_case(&block.name)) {
                            format!(
                                "Duplicate name: {:?}; sources and views share their names",
                                block.name
                            )
                        } else {
                            format!("Duplicate source name: {:?}", block.name)
                        },
                    ));
                }
                let s = source(block, &mut diagnostics);
                sites.push(site(block, s.name_span));
                sources.push(s);
            }
            "view" => {
                // A view and a source are both relations a query reads by
                // name, so the two share one set of names.
                if !source_names.insert(block.name.to_ascii_lowercase()) {
                    diagnostics.push(Diagnostic::at_block(
                        block,
                        format!(
                            "Duplicate name: {:?}; sources and views share their names",
                            block.name
                        ),
                    ));
                }
                let v = view(block, &mut diagnostics);
                sites.push(site(block, v.name_span));
                views.push(v);
            }
            "query" => {
                if !query_names.insert(block.name.clone()) {
                    diagnostics.push(Diagnostic::at_block(
                        block,
                        format!("Duplicate query name: {:?}", block.name),
                    ));
                }
                let q = query(block, &mut diagnostics);
                sites.push(site(block, q.name_span));
                queries.push(q);
            }
            "plot" => {
                if !plot_names.insert(block.name.clone()) {
                    diagnostics.push(Diagnostic::at_block(
                        block,
                        format!("Duplicate plot name: {:?}", block.name),
                    ));
                }
                let p = plot(block, &mut diagnostics);
                sites.push(site(block, p.name_span));
                plots.push(p);
            }
            "filter" => {
                if !filter_names.insert(block.name.clone()) {
                    diagnostics.push(Diagnostic::at_block(
                        block,
                        format!("Duplicate filter name: {:?}", block.name),
                    ));
                }
                let f = filter(block, &mut diagnostics);
                sites.push(site(block, f.name_span));
                filters.push((f, block));
            }
            "dashboard" => {
                if std::mem::replace(&mut dashboard_seen, true) {
                    diagnostics.push(Diagnostic::at_block(
                        block,
                        "A file holds one dashboard block",
                    ));
                }
                sites.push(site(block, block.name_span));
                (timezone, model) = dashboard(block, &mut diagnostics);
            }
            // `card "total" { … }` reads naturally, but a card is a plot.
            other if PLOT_TYPES.contains(&other) => diagnostics.push(Diagnostic::at_block(
                block,
                format!(
                    "Unknown block: {other:?}; a {other} is a plot: plot {:?} {{ type = {other:?} … }}",
                    block.name
                ),
            )),
            other => diagnostics.push(Diagnostic::at_block(
                block,
                format!(
                    "Unknown block: {other:?}; the file holds source, view, query, plot and filter blocks, and one dashboard block{}",
                    did_you_mean(other, ["source", "view", "query", "plot", "filter", "dashboard"])
                ),
            )),
        }
    }

    // References resolve against the names collected above — including a query
    // that was itself flawed, so one mistake does not cascade into another.
    // Plots were built in block order, one per plot block: walking the blocks
    // again pairs each plot with its own `query` attribute to point at.
    let mut plot_iter = plots.iter();
    for block in &file.blocks {
        if block.kind != "plot" {
            continue;
        }
        let plot = plot_iter.next().expect("one plot per plot block");
        if !plot.query.is_empty() && !query_names.contains(&plot.query) {
            let message = format!(
                "plot {:?} draws query {:?}, which the file does not define{}",
                plot.name,
                plot.query,
                did_you_mean(&plot.query, query_names.iter().map(String::as_str))
            );
            diagnostics.push(Diagnostic::at_block_attr(block, "query", message));
        }
    }

    // A filter picks on a plot that exists and can be picked on; a bar's
    // column defaults to its x, a table has no such default.
    for (filter, block) in filters.iter_mut() {
        let at_plot = |message: String| Diagnostic::at_block_attr(block, "plot", message);
        if filter.plot.is_empty() {
            continue; // its own diagnostic already says so
        }
        let Some(plot) = plots.iter().find(|p| p.name == filter.plot) else {
            diagnostics.push(at_plot(format!(
                "filter {:?} picks on plot {:?}, which the file does not define{}",
                filter.name,
                filter.plot,
                did_you_mean(&filter.plot, plots.iter().map(|p| p.name.as_str()))
            )));
            continue;
        };
        // A table's selection is one row, and a sort or an arrow key selects
        // again: a toggle there would drop values nobody clicked.
        if filter.multiple && plot.kind == "table" {
            diagnostics.push(at_plot(format!(
                "filter {:?} takes multiple, and a table selects one row; pick several values on a bar or stacked_bar plot",
                filter.name
            )));
        }
        if !plot.kind.is_empty() && !FILTER_PLOTS.contains(&plot.kind.as_str()) {
            diagnostics.push(at_plot(format!(
                "filter {:?} picks on plot {:?}, a {}; a value is picked on a {} plot",
                filter.name,
                plot.name,
                plot.kind,
                FILTER_PLOTS.join(" or ")
            )));
            continue;
        }
        if filter.column.is_empty() {
            if matches!(plot.kind.as_str(), "bar" | "stacked_bar") {
                filter.column = plot.x.clone();
            } else if plot.kind == "table" {
                diagnostics.push(Diagnostic::at_block(
                    block,
                    format!(
                        "filter {:?} picks on table {:?}: name the column a row gives, column = some_column",
                        filter.name, plot.name
                    ),
                ));
            }
        }
    }
    let filters: Vec<Filter> = filters.into_iter().map(|(f, _)| f).collect();

    // Every `$name` a query reads is a filter the file defines.
    for query in &queries {
        for placeholder in super::filter::placeholders(&query.filter_text()) {
            if !filters.iter().any(|f| f.name == placeholder.name) {
                let block = file
                    .blocks
                    .iter()
                    .find(|b| b.kind == "query" && b.name == query.name);
                let message = format!(
                    "query {:?} reads ${}, but no filter block is named {:?}{}",
                    query.name,
                    placeholder.name,
                    placeholder.name,
                    did_you_mean(&placeholder.name, filters.iter().map(|f| f.name.as_str()))
                );
                diagnostics.push(
                    match block.and_then(|b| {
                        b.attrs
                            .iter()
                            .find(|a| a.name == "sql" || a.name == "where")
                    }) {
                        Some(attr) => Diagnostic::at_attr(attr, message),
                        None => Diagnostic {
                            line: query.line,
                            col: query.col,
                            span: query.span,
                            message,
                        },
                    },
                );
            }
        }
    }

    (
        Spec {
            sources,
            views,
            queries,
            plots,
            filters,
            timezone,
            model,
            sites,
        },
        diagnostics,
    )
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
            .map(|attr| AttrSite {
                name: attr.name.clone(),
                line: attr.line,
                col: attr.col,
                refs: attr.refs.clone(),
            })
            .collect(),
    }
}

fn source(block: &Block, diagnostics: &mut Vec<Diagnostic>) -> Source {
    // The name is written into SQL bare, so it must read as one identifier.
    if !is_identifier(&block.name) {
        diagnostics.push(Diagnostic::at_block(
            block,
            format!(
                "source {:?}: a source's name is how SQL reads it, so it is letters, digits and _, not starting with a digit",
                block.name
            ),
        ));
    }
    let mut path = None;
    let mut seen = false;
    for attr in &block.attrs {
        match attr.name.as_str() {
            "path" if seen => {
                diagnostics.push(Diagnostic::at_attr(attr, "Duplicate attribute: path"))
            }
            "path" => {
                seen = true;
                match string(attr, diagnostics) {
                    Some(text) if text.trim().is_empty() => diagnostics.push(Diagnostic::at_attr(
                        attr,
                        "path names a file or a glob; it is empty",
                    )),
                    Some(text) => {
                        if let Some(message) = super::source::unreadable(&text) {
                            diagnostics.push(Diagnostic::at_attr(attr, message));
                        }
                        path = Some(text);
                    }
                    None => {}
                }
            }
            other => diagnostics.push(Diagnostic::at_attr(
                attr,
                format!(
                    "A source block holds only path; unknown attribute: {other}{}",
                    did_you_mean(other, ["path"])
                ),
            )),
        }
    }
    if !seen {
        diagnostics.push(Diagnostic::at_block(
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

fn filter(block: &Block, diagnostics: &mut Vec<Diagnostic>) -> Filter {
    // `$name` in SQL ends at the first character that is not a letter, digit
    // or underscore, so the name must be made of nothing else.
    if !is_identifier(&block.name) {
        diagnostics.push(Diagnostic::at_block(
            block,
            format!(
                "filter {:?}: a query reads a filter as $name, so its name is letters, digits and _, not starting with a digit",
                block.name
            ),
        ));
    }
    let mut plot = None;
    let mut column_name = None;
    let mut multiple = false;
    let mut kind = None;
    let mut default = None;
    let mut qualifier = None;
    let mut seen: HashSet<&str> = HashSet::new();
    for attr in &block.attrs {
        if !seen.insert(attr.name.as_str()) {
            diagnostics.push(Diagnostic::at_attr(
                attr,
                format!("Duplicate attribute: {}", attr.name),
            ));
            continue;
        }
        match attr.name.as_str() {
            "plot" => match &attr.value {
                Value::Ref(segments) if segments.len() == 2 && segments[0] == "plot" => {
                    plot = Some(segments[1].clone())
                }
                _ => diagnostics.push(Diagnostic::at_attr(
                    attr,
                    format!(
                        "plot names the plot a value is picked on: plot = plot.{}",
                        meant_name(&attr.value, "plot")
                    ),
                )),
            },
            "column" => match &attr.value {
                Value::Ref(segments) if segments.len() == 2 => {
                    qualifier = Some(segments[0].clone());
                    column_name = Some(segments[1].clone());
                }
                _ => column_name = column(attr, diagnostics),
            },
            "multiple" => match attr.value {
                Value::Bool(flag) => multiple = flag,
                _ => diagnostics.push(Diagnostic::at_attr(attr, "multiple is true or false")),
            },
            "type" => match &attr.value {
                Value::Str(name) => match super::expression::Kind::parse(name) {
                    Some(parsed) => kind = Some(parsed),
                    None => diagnostics.push(Diagnostic::at_attr(
                        attr,
                        format!(
                            "A typed filter's type is {}; not {name:?}{}",
                            super::expression::KINDS.join(", "),
                            did_you_mean(name, super::expression::KINDS.iter().copied())
                        ),
                    )),
                },
                _ => diagnostics.push(Diagnostic::at_attr(
                    attr,
                    format!(
                        "type is a string: {}",
                        super::expression::KINDS.join(", ")
                    ),
                )),
            },
            "default" => match &attr.value {
                Value::Str(text) => default = Some((text.clone(), attr)),
                _ => diagnostics.push(Diagnostic::at_attr(
                    attr,
                    "default is a string: the filter as a person would type it, default = \"last 30 days\"",
                )),
            },
            other => diagnostics.push(Diagnostic::at_attr(
                attr,
                format!(
                    "A filter block holds plot, column and multiple, or type, column and default; unknown attribute: {other}{}",
                    did_you_mean(other, ["plot", "column", "multiple", "type", "default"])
                ),
            )),
        }
    }
    let typed_filter = seen.contains("type");
    // Picked on a plot, or typed: the two read their value from different
    // places, so a filter is one or the other.
    match (seen.contains("plot"), typed_filter) {
        (false, false) => diagnostics.push(Diagnostic::at_block(
            block,
            format!(
                "filter block {:?} requires plot (a click on it picks the value) or type (a person types it)",
                block.name
            ),
        )),
        (true, true) => diagnostics.push(Diagnostic::at_block_attr(
            block,
            "type",
            format!(
                "filter {:?} is picked on a plot or typed, not both: keep plot or type",
                block.name
            ),
        )),
        _ => {}
    }
    if typed_filter {
        if !seen.contains("column") {
            diagnostics.push(Diagnostic::at_block(
                block,
                format!(
                    "filter {:?} is typed: name the column it compares, column = some_column",
                    block.name
                ),
            ));
        }
        if seen.contains("multiple") {
            diagnostics.push(Diagnostic::at_block_attr(
                block,
                "multiple",
                format!(
                    "filter {:?} is typed, and multiple is for clicks; type several values separated by commas",
                    block.name
                ),
            ));
        }
    } else if seen.contains("default") {
        diagnostics.push(Diagnostic::at_block_attr(
            block,
            "default",
            format!(
                "filter {:?}: default is what a typed filter starts at; give it a type",
                block.name
            ),
        ));
    }
    // A default that does not parse would fail every query that reads it on
    // open: said here, with its line.
    if let (Some(kind), Some((text, attr))) = (kind, &default) {
        if let Err(message) = super::expression::check(kind, text) {
            diagnostics.push(Diagnostic::at_attr(
                attr,
                format!("filter {:?}: default {message}", block.name),
            ));
        }
    }
    Filter {
        name: block.name.clone(),
        plot: plot.unwrap_or_default(),
        qualifier,
        typed: kind.map(|kind| Typed {
            kind,
            default: default.map(|(text, _)| text),
        }),
        column: column_name.unwrap_or_default(),
        multiple,
        line: block.line,
        col: block.col,
        span: block.kind_span,
        name_span: block.name_span,
    }
}

/// The `dashboard` block: settings for the whole file. Its name is a title
/// for whoever reads the file. Returns the `timezone` and the `model`.
fn dashboard(block: &Block, diagnostics: &mut Vec<Diagnostic>) -> (Option<String>, Option<String>) {
    let mut timezone = None;
    let mut model = None;
    for attr in &block.attrs {
        match attr.name.as_str() {
            "model" => model = string(attr, diagnostics),
            "timezone" => match string(attr, diagnostics) {
                Some(zone) if super::zone::Zone::parse(&zone).is_some() => timezone = Some(zone),
                Some(zone) => diagnostics.push(Diagnostic::at_attr(
                    attr,
                    format!(
                        "Unknown timezone {zone:?}: one of {}",
                        super::zone::ZONES_HELP
                    ),
                )),
                None => {}
            },
            other => diagnostics.push(Diagnostic::at_attr(
                attr,
                format!(
                    "A dashboard block holds timezone and model; unknown attribute: {other}{}",
                    did_you_mean(other, ["timezone", "model"])
                ),
            )),
        }
    }
    (timezone, model)
}

/// Whether `name` can be written bare into SQL as one identifier.
fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn view(block: &Block, diagnostics: &mut Vec<Diagnostic>) -> View {
    if !is_identifier(&block.name) {
        diagnostics.push(Diagnostic::at_block(
            block,
            format!(
                "view {:?}: a view's name is how SQL reads it, so it is letters, digits and _, not starting with a digit",
                block.name
            ),
        ));
    }
    let mut sql = None;
    let mut seen = false;
    for attr in &block.attrs {
        match attr.name.as_str() {
            "sql" if seen => {
                diagnostics.push(Diagnostic::at_attr(attr, "Duplicate attribute: sql"))
            }
            "sql" => {
                seen = true;
                match &attr.value {
                    Value::Heredoc(text) | Value::Str(text) => {
                        // A pick narrows what one query shows. A view is
                        // shared, and which of its readers a pick should
                        // reach is not the view's to say.
                        if let Some(placeholder) = super::filter::placeholders(text).first() {
                            diagnostics.push(Diagnostic::at_attr(
                                attr,
                                format!(
                                    "view {:?} reads ${}, and a view takes no filter; read ${} in the queries that read the view",
                                    block.name, placeholder.name, placeholder.name
                                ),
                            ));
                        }
                        sql = Some(text.clone());
                    }
                    _ => {
                        diagnostics.push(Diagnostic::at_attr(attr, "sql is a heredoc or a string"))
                    }
                }
            }
            other => diagnostics.push(Diagnostic::at_attr(
                attr,
                format!(
                    "A view block holds only sql; unknown attribute: {other}{}",
                    did_you_mean(other, ["sql"])
                ),
            )),
        }
    }
    if !seen {
        diagnostics.push(Diagnostic::at_block(
            block,
            format!("view block {:?} requires sql", block.name),
        ));
    }
    // As a flawed query does, a flawed view still joins the model: nothing
    // runs while diagnostics are pending.
    View {
        name: block.name.clone(),
        sql: sql.unwrap_or_default(),
        line: block.line,
        col: block.col,
        span: block.kind_span,
        name_span: block.name_span,
    }
}

/// The attributes a metric query takes in place of `sql`.
const METRIC_ATTRS: &[&str] = &["metrics", "by", "where", "order_by", "limit"];

fn query(block: &Block, diagnostics: &mut Vec<Diagnostic>) -> Query {
    let mut sql = None;
    let mut request = MetricRequest::default();
    let mut seen: HashSet<&str> = HashSet::new();
    for attr in &block.attrs {
        if !seen.insert(attr.name.as_str()) {
            diagnostics.push(Diagnostic::at_attr(
                attr,
                format!("Duplicate attribute: {}", attr.name),
            ));
            continue;
        }
        match attr.name.as_str() {
            "sql" => match &attr.value {
                Value::Heredoc(text) | Value::Str(text) => sql = Some(text.clone()),
                _ => diagnostics.push(Diagnostic::at_attr(attr, "sql is a heredoc or a string")),
            },
            "metrics" => {
                request.metrics = names(attr, 2, "metrics names the model's metrics: metrics = [revenue, orders]", diagnostics)
            }
            "by" => {
                request.by = names(attr, 2, "by names fields to break the metrics down by: by = [orders.channel, \"orders.day:month\"]", diagnostics)
            }
            "where" => match &attr.value {
                Value::Str(text) | Value::Heredoc(text) => request.filters = vec![text.clone()],
                Value::List(items)
                    if items
                        .iter()
                        .all(|item| matches!(item, Value::Str(_) | Value::Heredoc(_))) =>
                {
                    request.filters = items
                        .iter()
                        .filter_map(|item| match item {
                            Value::Str(text) | Value::Heredoc(text) => Some(text.clone()),
                            _ => None,
                        })
                        .collect()
                }
                _ => diagnostics.push(Diagnostic::at_attr(
                    attr,
                    "where is a condition over dataset.field or metric names, as a string or a list of strings: where = \"$period AND orders.amount > 0\"",
                )),
            },
            "order_by" => {
                for name in names(attr, 1, "order_by names output columns, :desc for descending: order_by = [\"revenue:desc\"]", diagnostics) {
                    let (column, descending) = match name.rsplit_once(':') {
                        Some((column, dir)) if dir.eq_ignore_ascii_case("desc") => (column, true),
                        Some((column, dir)) if dir.eq_ignore_ascii_case("asc") => (column, false),
                        _ => (name.as_str(), false),
                    };
                    request.order_by.push((column.to_string(), descending));
                }
            }
            "limit" => match &attr.value {
                Value::Number(text) => match text.parse::<u64>() {
                    Ok(n) if n >= 1 => request.limit = Some(n),
                    _ => diagnostics.push(Diagnostic::at_attr(attr, "limit is a whole number of rows, 1 or more")),
                },
                _ => diagnostics.push(Diagnostic::at_attr(attr, "limit is a whole number of rows, 1 or more")),
            },
            other => diagnostics.push(Diagnostic::at_attr(
                attr,
                format!(
                    "A query block holds sql, or metrics with by, where, order_by and limit; unknown attribute: {other}{}",
                    did_you_mean(other, ["sql", "metrics", "by", "where", "order_by", "limit"])
                ),
            )),
        }
    }
    let asks_metrics = METRIC_ATTRS.iter().any(|name| seen.contains(name));
    match (seen.contains("sql"), asks_metrics) {
        (false, false) => diagnostics.push(Diagnostic::at_block(
            block,
            format!(
                "query block {:?} requires sql, or metrics to ask the semantic model",
                block.name
            ),
        )),
        (true, true) => {
            let extra = METRIC_ATTRS
                .iter()
                .find(|name| seen.contains(*name))
                .copied()
                .unwrap_or("metrics");
            diagnostics.push(Diagnostic::at_block_attr(
                block,
                extra,
                format!(
                    "query {:?} holds sql or asks for metrics, not both: {extra} is for a metric query",
                    block.name
                ),
            ))
        }
        (false, true) if !seen.contains("metrics") => diagnostics.push(Diagnostic::at_block(
            block,
            format!(
                "query {:?} asks the semantic model: name the metrics, metrics = [some_metric]",
                block.name
            ),
        )),
        _ => {}
    }
    // A flawed block still joins the model — with an empty sql — so that one
    // mistake does not cascade into every plot that references it. Nothing
    // runs while diagnostics are pending.
    Query {
        name: block.name.clone(),
        sql: sql.unwrap_or_default(),
        metric: (asks_metrics && !seen.contains("sql")).then_some(request),
        line: block.line,
        col: block.col,
        span: block.kind_span,
        name_span: block.name_span,
    }
}

/// A name or a list of names: bare identifiers, references of at most
/// `segments` parts (`orders.channel`), or strings for what neither can
/// spell (`"orders.day:month"`). `usage` says how, when it is something else.
fn names(
    attr: &Attr,
    segments: usize,
    usage: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Vec<String> {
    let one = |value: &Value| match value {
        Value::Str(text) if !text.trim().is_empty() => Some(text.trim().to_string()),
        Value::Ref(parts) if parts.len() <= segments => Some(parts.join(".")),
        _ => None,
    };
    let found: Option<Vec<String>> = match &attr.value {
        Value::List(items) if !items.is_empty() => items.iter().map(one).collect(),
        value => one(value).map(|name| vec![name]),
    };
    found.unwrap_or_else(|| {
        diagnostics.push(Diagnostic::at_attr(attr, usage));
        Vec::new()
    })
}

fn plot(block: &Block, diagnostics: &mut Vec<Diagnostic>) -> Plot {
    let mut kind = None;
    let mut query = None;
    let mut x = None;
    let mut y = None;
    let mut series = None;
    let mut title = None;
    let mut description = None;
    let mut lat = None;
    let mut lng = None;
    let mut color = None;
    let mut size = None;
    let mut size_scale = None;
    let mut tooltip = None;
    let mut value = None;
    let mut note = None;
    let mut tone = None;
    let mut format = None;
    let mut delta = None;
    let mut delta_format = None;
    let mut down_is_good = false;
    let mut text = None;
    let mut caption = None;
    let mut geometry = None;
    let mut facet = None;
    let mut contours = None;
    let mut bandwidth = None;
    let mut width = None;
    let mut left = None;
    let mut height = None;
    let mut seen: HashSet<&str> = HashSet::new();
    for attr in &block.attrs {
        if !seen.insert(attr.name.as_str()) {
            diagnostics.push(Diagnostic::at_attr(
                attr,
                format!("Duplicate attribute: {}", attr.name),
            ));
            continue;
        }
        match attr.name.as_str() {
            "type" => match string(attr, diagnostics) {
                Some(text) if PLOT_TYPES.contains(&text.as_str()) => kind = Some(text),
                Some(text) => diagnostics.push(Diagnostic::at_attr(
                    attr,
                    match closest(&text, PLOT_TYPES.iter().copied()) {
                        Some(meant) => format!(
                            "Unknown plot type: {text:?}; did you mean {meant:?}? One of {}",
                            PLOT_TYPES.join(", ")
                        ),
                        None => format!(
                            "Unknown plot type: {text:?}; one of {}",
                            PLOT_TYPES.join(", ")
                        ),
                    },
                )),
                None => {}
            },
            "query" => match &attr.value {
                Value::Ref(segments)
                    if segments.len() == 2 && segments[0] == "query" =>
                {
                    query = Some(segments[1].clone())
                }
                _ => diagnostics.push(Diagnostic::at_attr(
                    attr,
                    format!(
                        "query names a query block: query = query.{}",
                        meant_name(&attr.value, "query")
                    ),
                )),
            },
            "x" => x = column(attr, diagnostics),
            "y" => y = column(attr, diagnostics),
            "series" => series = column(attr, diagnostics),
            "title" => title = string(attr, diagnostics),
            "lat" => lat = column(attr, diagnostics),
            "lng" => lng = column(attr, diagnostics),
            "color" => color = column(attr, diagnostics),
            "size" => size = column(attr, diagnostics),
            "size_scale" => match string(attr, diagnostics) {
                Some(text) if SIZE_SCALES.contains(&text.as_str()) => size_scale = Some(text),
                Some(text) => diagnostics.push(Diagnostic::at_attr(
                    attr,
                    format!(
                        "Unknown size_scale: {text:?}; one of {}",
                        SIZE_SCALES.join(", ")
                    ),
                )),
                None => {}
            },
            "tooltip" => tooltip = columns(attr, diagnostics),
            "value" => value = column(attr, diagnostics),
            // A string is the note itself; a bare identifier names a column.
            "note" => match &attr.value {
                Value::Str(words) => note = Some(Note::Text(words.clone())),
                _ => note = column(attr, diagnostics).map(Note::Column),
            },
            "tone" => match string(attr, diagnostics) {
                Some(word) if TONES.contains(&word.as_str()) => tone = Some(word),
                Some(word) => diagnostics.push(Diagnostic::at_attr(
                    attr,
                    format!("Unknown tone: {word:?}; one of {}", TONES.join(", ")),
                )),
                None => {}
            },
            "format" => format = format_name(attr, diagnostics),
            "delta" => delta = column(attr, diagnostics),
            "delta_format" => delta_format = format_name(attr, diagnostics),
            "down_is_good" => match attr.value {
                Value::Bool(flag) => down_is_good = flag,
                _ => diagnostics.push(Diagnostic::at_attr(
                    attr,
                    "down_is_good is true or false",
                )),
            },
            // A paragraph reads better as a heredoc; its lines are kept.
            "text" => match &attr.value {
                Value::Heredoc(words) => text = Some(words.trim().to_string()),
                _ => text = string(attr, diagnostics),
            },
            "caption" => caption = column(attr, diagnostics),
            "geometry" => geometry = column(attr, diagnostics),
            "facet" => facet = column(attr, diagnostics),
            "contours" => match &attr.value {
                Value::Number(text)
                    if text
                        .parse::<u32>()
                        .is_ok_and(|n| n <= super::shape::MAX_CONTOURS) =>
                {
                    contours = text.parse::<u32>().ok()
                }
                _ => diagnostics.push(Diagnostic::at_attr(
                    attr,
                    format!(
                        "contours is how many density bands to draw: a whole number from 0 to {}",
                        super::shape::MAX_CONTOURS
                    ),
                )),
            },
            "bandwidth" => match &attr.value {
                Value::Number(text) if text.parse::<f64>().is_ok_and(|h| h > 0.) => {
                    bandwidth = text.parse::<f64>().ok()
                }
                _ => diagnostics.push(Diagnostic::at_attr(
                    attr,
                    "bandwidth is how far the density smooths each point, a positive number in the geometry's units",
                )),
            },
            "width" => width = grid_width(attr, diagnostics),
            "left" => {
                left = grid_number(attr, 0, GRID_COLUMNS - 1, diagnostics, || {
                    format!(
                        "left is the grid column the plot starts at: a whole number from 0 to {}",
                        GRID_COLUMNS - 1
                    )
                })
            }
            "height" => {
                height = grid_number(attr, 1, GRID_HEIGHT_MAX, diagnostics, || {
                    format!(
                        "height is how many grid rows the plot stands: a whole number from 1 to {GRID_HEIGHT_MAX}"
                    )
                })
            }
            "description" => match &attr.value {
                Value::Heredoc(words) => description = Some(words.trim().to_string()),
                _ => description = string(attr, diagnostics),
            },
            other => diagnostics.push(Diagnostic::at_attr(
                attr,
                format!(
                    "A plot block holds type, query, x, y, series, title, description, width, left, height, format, for a map lat, lng, color, size, size_scale, tooltip, for a card value, note, tone, delta, delta_format, down_is_good, for a timeline caption, for a shape geometry, facet, contours, bandwidth, and for a text panel text; unknown attribute: {other}{}",
                    did_you_mean(other, super::complete::PLOT_ATTRS)
                ),
            )),
        }
    }
    let kind_name = kind.clone().unwrap_or_default();
    let is_map = kind_name == "map";
    let is_card = kind_name == "card";
    let is_text = kind_name == "text";
    let is_timeline = kind_name == "timeline";
    let is_shape = kind_name == "shape";
    // Attributes the type has no use for are mistakes, not no-ops: a map's
    // `x` or a line's `lat` says the author expects something that will not
    // happen.
    for attr in &block.attrs {
        let name = attr.name.as_str();
        let misplaced = if is_text {
            (!matches!(
                name,
                "type" | "title" | "text" | "width" | "left" | "height"
            ))
            .then(|| {
                format!(
                    "A text panel holds a title and text, and draws no query; it takes no {name}"
                )
            })
        } else if name == "text" && !kind_name.is_empty() {
            Some(format!(
                "text is for text panels; this plot is a {kind_name} (its label is title)"
            ))
        } else if is_timeline {
            (!matches!(
                name,
                "type" | "query" | "title" | "description" | "width" | "left" | "height"
            ) && !TIMELINE_ATTRS.contains(&name))
            .then(|| {
                format!(
                    "A timeline places events by x (a time column), in lanes by series, captioned by caption, with tooltip columns; it takes no {name}"
                )
            })
        } else if is_shape {
            (!matches!(
                name,
                "type" | "query" | "title" | "description" | "width" | "left" | "height"
            ) && !SHAPE_ATTRS.contains(&name))
            .then(|| {
                format!(
                    "A shape draws geometry (or x and y points), coloured by color, split by facet, with contours and tooltip columns; it takes no {name}"
                )
            })
        } else if !kind_name.is_empty() && SHAPE_ONLY_ATTRS.contains(&name) {
            Some(format!(
                "{name} is for shape plots; this plot is a {kind_name}"
            ))
        } else if name == "caption" && !kind_name.is_empty() {
            Some(format!(
                "caption is for timeline plots; this plot is a {kind_name}"
            ))
        } else if name == "format" && matches!(kind_name.as_str(), "map" | "table") {
            Some(format!(
                "format shapes the numbers a chart or a card draws; a {kind_name} takes no format"
            ))
        } else if is_map {
            matches!(name, "x" | "y" | "series")
                .then(|| format!("A map plot places points by lat and lng; it takes no {name}"))
        } else if is_card && (matches!(name, "x" | "y" | "series") || MAP_ATTRS.contains(&name)) {
            Some(format!(
                "A card shows one value; it takes no {name} (name its column with value)"
            ))
        } else if !kind_name.is_empty() && MAP_ATTRS.contains(&name) {
            Some(format!(
                "{name} is for map plots; this plot is a {kind_name}"
            ))
        } else if !kind_name.is_empty() && !is_card && CARD_ATTRS.contains(&name) {
            Some(format!(
                "{name} is for card plots; this plot is a {kind_name}"
            ))
        } else if kind_name == "pie" && name == "series" {
            Some("A pie draws one series; it takes no series".to_string())
        } else if kind_name == "histogram" && matches!(name, "y" | "series") {
            Some(format!(
                "A histogram counts the rows in each range of x; it takes no {name}"
            ))
        } else {
            None
        };
        if let Some(message) = misplaced {
            diagnostics.push(Diagnostic::at_attr(attr, message));
        }
        if name == "size_scale" && size.is_none() && is_map {
            diagnostics.push(Diagnostic::at_attr(
                attr,
                "size_scale says how size scales the points; set size to a numeric column too",
            ));
        }
        if matches!(name, "delta_format" | "down_is_good") && delta.is_none() && is_card {
            diagnostics.push(Diagnostic::at_attr(
                attr,
                format!("{name} shapes a card's change; set delta to the column holding it"),
            ));
        }
    }
    if let (Some(start), Some(attr)) = (left, block.attrs.iter().find(|a| a.name == "left")) {
        let span = width.unwrap_or(if is_card { 3 } else { GRID_COLUMNS });
        if start + span > GRID_COLUMNS {
            diagnostics.push(Diagnostic::at_attr(
                attr,
                format!(
                    "left {start} and width {span} run past the grid's {GRID_COLUMNS} columns: left plus width is at most {GRID_COLUMNS}"
                ),
            ));
        }
    }
    // A table shows every column its query returns: it has no axis to name.
    let required: &[&str] = if is_text {
        &["type"]
    } else if is_map || is_card || is_shape || kind_name == "table" {
        &["type", "query"]
    } else {
        &["type", "query", "x"]
    };
    for &name in required {
        if !seen.contains(name) {
            diagnostics.push(Diagnostic::at_block(
                block,
                format!("plot block {:?} requires {name}", block.name),
            ));
        }
    }
    if is_shape && !seen.contains("geometry") && !(seen.contains("x") && seen.contains("y")) {
        diagnostics.push(Diagnostic::at_block(
            block,
            format!(
                "shape plot {:?} draws nothing: set geometry to a WKT column, or x and y to numeric columns",
                block.name
            ),
        ));
    }
    if is_shape && seen.contains("geometry") && (seen.contains("x") || seen.contains("y")) {
        diagnostics.push(Diagnostic::at_block(
            block,
            format!(
                "shape plot {:?} sets both geometry and x/y: geometry places every row, so drop x and y",
                block.name
            ),
        ));
    }
    if is_shape && seen.contains("bandwidth") && contours.unwrap_or(0) == 0 {
        if let Some(attr) = block.attrs.iter().find(|a| a.name == "bandwidth") {
            diagnostics.push(Diagnostic::at_attr(
                attr,
                "bandwidth smooths the density contours draw; set contours too",
            ));
        }
    }
    if is_text && !seen.contains("title") && !seen.contains("text") {
        diagnostics.push(Diagnostic::at_block(
            block,
            format!(
                "text panel {:?} shows nothing: give it a title, text, or both",
                block.name
            ),
        ));
    }
    // A present-but-invalid type already earned its own diagnostic; "requires"
    // is only for attributes never written. y is required once the type is
    // known to need one.
    let kind = kind.unwrap_or_default();
    if !kind.is_empty()
        && !matches!(
            kind.as_str(),
            "table" | "map" | "card" | "text" | "histogram" | "timeline" | "shape"
        )
        && y.is_none()
    {
        diagnostics.push(Diagnostic::at_block(
            block,
            format!("plot block {:?} requires y", block.name),
        ));
    }
    Plot {
        name: block.name.clone(),
        kind,
        query: query.unwrap_or_default(),
        x: x.unwrap_or_default(),
        y,
        series,
        title,
        description,
        lat,
        lng,
        color,
        size,
        size_scale,
        tooltip,
        value,
        note,
        tone,
        format,
        delta,
        delta_format,
        down_is_good,
        text,
        caption,
        geometry,
        facet,
        contours,
        bandwidth,
        width,
        left,
        height,
        line: block.line,
        col: block.col,
        span: block.kind_span,
        name_span: block.name_span,
    }
}

/// A plot's `width`: a whole number of grid columns, 1 to 12.
fn grid_width(attr: &Attr, diagnostics: &mut Vec<Diagnostic>) -> Option<u8> {
    let parsed = match &attr.value {
        Value::Number(text) => text.parse::<u8>().ok(),
        _ => None,
    };
    match parsed {
        Some(n) if (1..=GRID_COLUMNS).contains(&n) => Some(n),
        _ => {
            diagnostics.push(Diagnostic::at_attr(
                attr,
                format!(
                    "width is how many of the dashboard's {GRID_COLUMNS} columns the plot spans: a whole number from 1 to {GRID_COLUMNS}"
                ),
            ));
            None
        }
    }
}

/// A whole number from `min` to `max`, or `None` and `message` said at the
/// attribute.
fn grid_number(
    attr: &Attr,
    min: u8,
    max: u8,
    diagnostics: &mut Vec<Diagnostic>,
    message: impl FnOnce() -> String,
) -> Option<u8> {
    let parsed = match &attr.value {
        Value::Number(text) => text.parse::<u8>().ok(),
        _ => None,
    };
    match parsed {
        Some(n) if (min..=max).contains(&n) => Some(n),
        _ => {
            diagnostics.push(Diagnostic::at_attr(attr, message()));
            None
        }
    }
}

/// A list of column names: `[place, requests, "Unique IPs"]`, not empty.
fn columns(attr: &Attr, diagnostics: &mut Vec<Diagnostic>) -> Option<Vec<String>> {
    let Value::List(items) = &attr.value else {
        diagnostics.push(Diagnostic::at_attr(
            attr,
            format!("{} is a list of columns: [a, b, \"C d\"]", attr.name),
        ));
        return None;
    };
    let mut names = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Value::Ref(segments) if segments.len() == 1 => names.push(segments[0].clone()),
            Value::Str(text) => names.push(text.clone()),
            _ => {
                diagnostics.push(Diagnostic::at_attr(
                    attr,
                    format!("{} lists columns: identifiers or strings", attr.name),
                ));
                return None;
            }
        }
    }
    if names.is_empty() {
        diagnostics.push(Diagnostic::at_attr(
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

/// The block name a reference written the wrong way most likely meant —
/// `"latency"`, `"query.latency"` or a bare `latency` for `query.latency` —
/// so the message shows the line to write; `some_name` when there is no
/// telling, or the name could not stand in a reference.
fn meant_name(value: &Value, kind: &str) -> String {
    let name = match value {
        Value::Str(text) => text.strip_prefix(&format!("{kind}.")).unwrap_or(text),
        Value::Ref(segments) if segments.len() == 1 => &segments[0],
        _ => "",
    };
    let mut chars = name.chars();
    let identifier = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if identifier {
        name.to_string()
    } else {
        "some_name".to_string()
    }
}

/// The one of `known` that `text` is a slip of: one or two edits away.
fn closest<'a>(text: &str, known: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let text = text.to_ascii_lowercase();
    known
        .into_iter()
        .map(|name| {
            (
                crate::text::edit_distance(&text, &name.to_ascii_lowercase()),
                name,
            )
        })
        .filter(|(distance, _)| *distance <= 2 && *distance * 2 < text.chars().count())
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, name)| name)
}

/// `; did you mean "title"?` when `text` is a slip of one of `known`, to end
/// a message naming what was not found; nothing otherwise.
pub(crate) fn did_you_mean<'a>(text: &str, known: impl IntoIterator<Item = &'a str>) -> String {
    closest(text, known)
        .map(|meant| format!("; did you mean {meant:?}?"))
        .unwrap_or_default()
}

/// A number format's name, one of [`FORMATS`].
fn format_name(attr: &Attr, diagnostics: &mut Vec<Diagnostic>) -> Option<String> {
    let name = string(attr, diagnostics)?;
    if NumberFormat::parse(&name).is_some() {
        return Some(name);
    }
    diagnostics.push(Diagnostic::at_attr(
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

/// A column name, written as a bare identifier or — for the names SQL quoting
/// exists for — a string.
fn column(attr: &Attr, diagnostics: &mut Vec<Diagnostic>) -> Option<String> {
    match &attr.value {
        Value::Ref(segments) if segments.len() == 1 => Some(segments[0].clone()),
        Value::Ref(_) => {
            diagnostics.push(Diagnostic::at_attr(
                attr,
                format!(
                    "{} names a column of the plot's query, not a reference",
                    attr.name
                ),
            ));
            None
        }
        Value::Str(text) => Some(text.clone()),
        _ => {
            diagnostics.push(Diagnostic::at_attr(
                attr,
                format!("{} names a column: an identifier or a string", attr.name),
            ));
            None
        }
    }
}

fn string(attr: &Attr, diagnostics: &mut Vec<Diagnostic>) -> Option<String> {
    match &attr.value {
        Value::Str(text) => Some(text.clone()),
        _ => {
            diagnostics.push(Diagnostic::at_attr(
                attr,
                format!("{} is a string in quotes", attr.name),
            ));
            None
        }
    }
}

/// What a valid spec holds that does nothing: a query no plot draws, and a
/// filter that narrows nothing. Neither stops the dashboard from
/// drawing, so neither is a [`validate`] error; `check` lists them as
/// warnings and the language server marks them as such, since each is
/// usually a slip (a plot pointed at the wrong query, a `$name` left out).
///
/// Sources and views are not judged: a semantic model can read them through
/// `ducklocal metrics --views`, so one no query names may still be used.
pub(crate) fn warnings(spec: &Spec) -> Vec<Diagnostic> {
    let mut warnings = Vec::new();
    for query in &spec.queries {
        if !spec.plots.iter().any(|plot| plot.query == query.name) {
            warnings.push(Diagnostic {
                line: query.line,
                col: query.col,
                span: query.name_span,
                message: format!(
                    "query {:?}: no plot draws it; point a plot's `query` at it or remove it",
                    query.name
                ),
            });
        }
    }
    // A typed filter narrows each query that reads `$name`. A pick narrows
    // each one except those the picking plot draws, which see TRUE (see
    // `filter.rs`): so a filter read only there, or nowhere, does nothing.
    // A metric query reads one in its `where` (`Query::filter_text`).
    for filter in &spec.filters {
        let readers: Vec<&Query> = spec
            .queries
            .iter()
            .filter(|query| spec.filters_of(query).iter().any(|f| f.name == filter.name))
            .collect();
        let message = if filter.typed.is_some() {
            if !readers.is_empty() {
                continue;
            }
            format!(
                "filter {:?}: no query reads ${}, so typing in its box narrows nothing; \
                 write `WHERE ${}` in the queries it should narrow",
                filter.name, filter.name, filter.name
            )
        } else {
            let Some(picking) = spec.plots.iter().find(|plot| plot.name == filter.plot) else {
                continue;
            };
            if readers.iter().any(|query| query.name != picking.query) {
                continue;
            }
            if readers.is_empty() {
                format!(
                    "filter {:?}: no query reads ${}, so a pick narrows nothing; \
                     write `WHERE ${}` in the queries it should narrow",
                    filter.name, filter.name, filter.name
                )
            } else {
                format!(
                    "filter {:?}: only query {:?} reads ${}, and that is plot {:?}'s own query, \
                     which a filter picked on it never narrows; so a pick narrows nothing",
                    filter.name, picking.query, filter.name, picking.name
                )
            }
        };
        warnings.push(Diagnostic {
            line: filter.line,
            col: filter.col,
            span: filter.name_span,
            message,
        });
    }
    warnings.sort_by_key(|w| (w.line, w.col));
    warnings
}

/// A query's result columns as DuckDB describes them: `(name, type)` per
/// column, or why the describe failed.
pub(crate) type ColumnLookup<'a> = dyn Fn(&str) -> Result<Vec<(String, String)>, String> + 'a;

/// Column names DuckDB reports for a query, checked against what the plots
/// ask for. This is the half of checking that needs a live connection.
pub(crate) fn check_columns(spec: &Spec, columns: &ColumnLookup) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    // A filter picks its column's value from the row the click lands on, so
    // the picked plot's query must return it.
    for filter in &spec.filters {
        let Some(plot) = spec.plots.iter().find(|p| p.name == filter.plot) else {
            continue;
        };
        let Ok(available) = columns(&plot.query) else {
            continue; // the plot's own check reports the query
        };
        if !available
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(&filter.column))
        {
            diagnostics.push(Diagnostic {
                line: filter.line,
                col: filter.col,
                span: filter.span,
                message: format!(
                    "filter {:?} picks column {:?}, which query {:?} (plot {:?}) does not return; it returns: {}{}",
                    filter.name,
                    filter.column,
                    plot.query,
                    plot.name,
                    available
                        .iter()
                        .map(|(name, _)| name.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    did_you_mean(&filter.column, available.iter().map(|(name, _)| name.as_str()))
                ),
            });
        }
    }
    for plot in &spec.plots {
        let Some(query) = spec.queries.iter().find(|q| q.name == plot.query) else {
            continue; // already reported by validate()
        };
        let available = match columns(&query.name) {
            Ok(columns) => columns,
            Err(message) => {
                diagnostics.push(Diagnostic {
                    line: query.line,
                    col: query.col,
                    span: query.span,
                    message: format!("query {:?}: {message}", query.name),
                });
                continue;
            }
        };
        let has = |name: &str| {
            available
                .iter()
                .any(|(column, _)| column.eq_ignore_ascii_case(name))
        };
        let returns = || {
            available
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        // A map may leave its coordinates to the column names; if the names
        // do not say, the plot has nothing to place.
        let (mut lat, mut lng) = (plot.lat.clone(), plot.lng.clone());
        if plot.kind == "map" && (lat.is_none() || lng.is_none()) {
            let (guess_lat, guess_lng) = crate::workspace::ui::geo::guess_coordinate_columns(
                available.iter().map(|(name, _)| name.as_str()),
            );
            let guessed = |ix: Option<usize>| ix.map(|ix| available[ix].0.clone());
            lat = lat.or_else(|| guessed(guess_lat));
            lng = lng.or_else(|| guessed(guess_lng));
            for (name, found) in [("lat", &lat), ("lng", &lng)] {
                if found.is_none() {
                    diagnostics.push(plot.diagnostic(format!(
                            "map plot {:?} names no {name}, and no column of query {:?} looks like one; set {name} to one of: {}",
                            plot.name,
                            query.name,
                            returns()
                        )));
                }
            }
        }
        let x = !matches!(plot.kind.as_str(), "map" | "card") && !plot.x.is_empty();
        let x = x.then_some(plot.x.as_str());
        for (name, column) in [
            ("x", x),
            ("y", plot.y.as_deref()),
            ("series", plot.series.as_deref()),
            ("lat", plot.lat.as_deref()),
            ("lng", plot.lng.as_deref()),
            ("color", plot.color.as_deref()),
            ("size", plot.size.as_deref()),
            ("value", plot.value.as_deref()),
            ("delta", plot.delta.as_deref()),
            ("caption", plot.caption.as_deref()),
            ("geometry", plot.geometry.as_deref()),
            ("facet", plot.facet.as_deref()),
            (
                "note",
                match &plot.note {
                    Some(Note::Column(column)) => Some(column.as_str()),
                    _ => None,
                },
            ),
        ]
        .into_iter()
        .chain(
            plot.tooltip
                .iter()
                .flatten()
                .map(|column| ("tooltip", Some(column.as_str()))),
        )
        .filter_map(|(name, column)| column.map(|c| (name, c)))
        {
            if !has(column) {
                diagnostics.push(plot.diagnostic(format!(
                        "plot {:?} uses {name} = {column:?}, which query {:?} does not return; it returns: {}{}",
                        plot.name,
                        query.name,
                        available
                            .iter()
                            .map(|(name, _)| name.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                        did_you_mean(column, available.iter().map(|(name, _)| name.as_str()))
                    )));
            }
        }
        // Coordinates that are not numbers place nothing, and a size that is
        // not one sizes nothing.
        for (name, column) in [("lat", &lat), ("lng", &lng), ("size", &plot.size)] {
            let Some(column) = column else { continue };
            if let Some((_, ty)) = available
                .iter()
                .find(|(c, _)| c.eq_ignore_ascii_case(column))
            {
                if !is_numeric(ty) {
                    diagnostics.push(plot.diagnostic(format!(
                        "map plot {:?} uses {name} = {column:?} ({ty}), which is not numeric",
                        plot.name
                    )));
                }
            }
        }
        // A change that is not a number points neither up nor down.
        if let Some(column) = &plot.delta {
            if let Some((_, ty)) = available
                .iter()
                .find(|(c, _)| c.eq_ignore_ascii_case(column))
            {
                if !is_numeric(ty) {
                    diagnostics.push(plot.diagnostic(format!(
                        "card {:?} uses delta = {column:?} ({ty}), which is not numeric",
                        plot.name
                    )));
                }
            }
        }
        // Ranges of something that is not a number are not ranges.
        if plot.kind == "histogram" {
            if let Some((_, ty)) = available
                .iter()
                .find(|(column, _)| column.eq_ignore_ascii_case(&plot.x))
            {
                if !is_numeric(ty) {
                    diagnostics.push(plot.diagnostic(format!(
                        "histogram {:?} bins x = {:?} ({ty}), which is not numeric",
                        plot.name, plot.x
                    )));
                }
            }
        }
        // A shape reads WKT text, or two numbers per point.
        if plot.kind == "shape" {
            if let Some(column) = &plot.geometry {
                if let Some((_, ty)) = available
                    .iter()
                    .find(|(c, _)| c.eq_ignore_ascii_case(column))
                {
                    let upper = ty.to_ascii_uppercase();
                    if upper.contains("GEOMETRY") || upper == "BLOB" || upper == "WKB_BLOB" {
                        diagnostics.push(plot.diagnostic(format!(
                            "shape {:?} reads geometry = {column:?} ({ty}) as WKT text; return ST_AsText({column}) AS {column}",
                            plot.name
                        )));
                    } else if is_numeric(ty) {
                        diagnostics.push(plot.diagnostic(format!(
                            "shape {:?} reads geometry = {column:?} ({ty}), a number; geometry is WKT text such as 'POLYGON ((0 0, 1 0, 1 1, 0 0))'",
                            plot.name
                        )));
                    }
                }
            }
            if !plot.x.is_empty() {
                if let Some((_, ty)) = available
                    .iter()
                    .find(|(c, _)| c.eq_ignore_ascii_case(&plot.x))
                {
                    if !is_numeric(ty) {
                        diagnostics.push(plot.diagnostic(format!(
                            "shape {:?} places points by x = {:?} ({ty}), which is not numeric",
                            plot.name, plot.x
                        )));
                    }
                }
            }
        }
        // A number is not a time, and every row would be left off the track.
        if plot.kind == "timeline" {
            if let Some((_, ty)) = available
                .iter()
                .find(|(column, _)| column.eq_ignore_ascii_case(&plot.x))
            {
                if is_numeric(ty) {
                    diagnostics.push(plot.diagnostic(format!(
                            "timeline {:?} places events by x = {:?} ({ty}), a number; x is a date, a time, or text holding one",
                            plot.name, plot.x
                        )));
                }
            }
        }
        // A plotted y that is not a number draws nothing worth looking at.
        if plot.kind == "card" && available.is_empty() {
            diagnostics.push(plot.diagnostic(format!(
                "card {:?}: query {:?} returns no columns to show",
                plot.name, query.name
            )));
        }
        if plot.kind != "table" {
            if let Some(y) = &plot.y {
                if let Some((_, ty)) = available
                    .iter()
                    .find(|(column, _)| column.eq_ignore_ascii_case(y))
                {
                    if !is_numeric(ty) {
                        diagnostics.push(plot.diagnostic(format!(
                            "plot {:?} draws y = {y:?} ({ty}), which is not numeric",
                            plot.name
                        )));
                    }
                }
            }
        }
    }
    diagnostics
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

/// Keep the syntax module's types reachable as one tree for callers.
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

    #[test]
    fn duplicate_query_sql_and_nested_numeric_types_are_rejected() {
        let diagnostics = validate_err(r#"query "q" { sql = "SELECT 1" sql = "SELECT 2" }"#);
        assert!(diagnostics
            .iter()
            .any(|d| d.message == "Duplicate attribute: sql"));
        for ty in ["INTEGER[]", "DECIMAL(12,2)[]", "STRUCT(x INTEGER)"] {
            assert!(!is_numeric(ty), "{ty}");
        }
        assert!(is_numeric("DECIMAL(12,2)"));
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

    fn warning_messages(source: &str) -> Vec<(usize, String)> {
        warnings(&validate_ok(source))
            .into_iter()
            .map(|w| (w.line, w.message))
            .collect()
    }

    #[test]
    fn a_filter_no_query_reads_is_a_warning() {
        // `channel` narrows `daily`; nothing reads `$picked`.
        let found = warning_messages(FILTERED);
        assert_eq!(found.len(), 1, "{found:?}");
        let (line, message) = &found[0];
        assert_eq!(*line, 22, "on the filter block");
        assert!(
            message.starts_with("filter \"picked\": no query reads $picked"),
            "{message}"
        );
    }

    #[test]
    fn a_filter_read_only_by_its_own_plot_is_a_warning() {
        let found = warning_messages(
            r#"
query "by_channel" { sql = "SELECT channel, sum(revenue) AS revenue FROM orders WHERE $channel GROUP BY 1" }
plot "channels" { type = "bar" query = query.by_channel x = channel y = revenue }
filter "channel" { plot = plot.channels }
"#,
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0]
                .1
                .contains("only query \"by_channel\" reads $channel")
                && found[0].1.contains("plot \"channels\"'s own query"),
            "{}",
            found[0].1
        );
    }

    #[test]
    fn a_typed_filter_no_query_reads_is_a_warning() {
        let found = warning_messages(
            r#"
query "daily" { sql = "SELECT day, sum(n) AS n FROM t GROUP BY 1" }
plot "daily" { type = "line" query = query.daily x = day y = n }
filter "period" {
  type   = "time"
  column = day
}
"#,
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, 4);
        assert!(
            found[0]
                .1
                .starts_with("filter \"period\": no query reads $period, so typing"),
            "{}",
            found[0].1
        );
        // Read, even by the one plot's own query, it narrows: no warning.
        let found = warning_messages(
            r#"
query "daily" { sql = "SELECT day, sum(n) AS n FROM t WHERE $period GROUP BY 1" }
plot "daily" { type = "line" query = query.daily x = day y = n }
filter "period" {
  type   = "time"
  column = day
}
"#,
        );
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn a_metric_query_reading_a_filter_in_where_counts() {
        let found = warning_messages(
            r#"
query "by_channel" { metrics = [revenue] by = [orders.channel] where = "$period" }
plot "channels" { type = "bar" query = query.by_channel x = channel y = revenue }
filter "period" {
  type   = "time"
  column = orders.day
}
"#,
        );
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn a_query_no_plot_draws_is_a_warning() {
        let found = warning_messages(
            r#"
query "drawn" { sql = "SELECT 1 AS n" }
query "spare" { sql = "SELECT 2 AS n" }
plot "n" { type = "card" query = query.drawn }
"#,
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, 3);
        assert!(
            found[0].1.starts_with("query \"spare\": no plot draws it"),
            "{}",
            found[0].1
        );
    }

    #[test]
    fn a_spec_that_uses_everything_has_no_warnings() {
        // An unread source is not judged: a semantic model may read it.
        let found = warning_messages(
            r#"
source "orders" { path = "orders.csv" }
source "spare" { path = "spare.csv" }
query "by_channel" { sql = "SELECT channel, sum(revenue) AS revenue FROM orders GROUP BY 1" }
query "daily" { sql = "SELECT date, sum(orders) AS orders FROM orders WHERE $channel GROUP BY 1" }
plot "intro" { type = "text" text = "Orders" }
plot "channels" { type = "bar" query = query.by_channel x = channel y = revenue }
plot "daily" { type = "line" query = query.daily x = date y = orders }
filter "channel" { plot = plot.channels }
"#,
        );
        assert!(found.is_empty(), "{found:?}");
    }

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
            "Unknown block: \"plt\"; the file holds source, view, query, plot and filter blocks, and one dashboard block; did you mean \"plot\"?",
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

    const TYPED: &str = r#"
query "q" { sql = "SELECT day, n FROM t WHERE $period" }
plot "p" { type = "line" query = query.q x = day y = n }
filter "period" {
  type    = "time"
  column  = day
  default = "last 30 days"
}
"#;

    #[test]
    fn a_typed_filter_reads_its_type_column_and_default() {
        let spec = validate_ok(TYPED);
        let filter = &spec.filters[0];
        assert_eq!(filter.plot, "");
        assert_eq!(filter.column, "day");
        assert_eq!(
            filter.typed,
            Some(Typed {
                kind: super::super::expression::Kind::Time,
                default: Some("last 30 days".into()),
            })
        );
        // No default: the box starts empty, and `$period` is TRUE.
        let spec = validate_ok(&TYPED.replace("  default = \"last 30 days\"\n", ""));
        assert_eq!(spec.filters[0].typed.as_ref().unwrap().default, None);
    }

    #[test]
    fn a_metric_query_reads_its_request() {
        let spec = validate_ok(
            r#"
dashboard "d" { model = "../model.ossie.yaml" }
query "q" {
  metrics  = [event_count, events.errors]
  by       = [events.service, "events.event_time:day"]
  where    = ["$period", "events.ip <> '10.0.0.1'"]
  order_by = ["event_count:desc", day]
  limit    = 5
}
plot "p" { type = "table" query = query.q }
filter "period" {
  type   = "time"
  column = events.event_time
}
"#,
        );
        assert_eq!(spec.model.as_deref(), Some("../model.ossie.yaml"));
        let query = &spec.queries[0];
        assert_eq!(query.sql, "");
        assert_eq!(
            query.metric,
            Some(MetricRequest {
                metrics: vec!["event_count".into(), "events.errors".into()],
                by: vec!["events.service".into(), "events.event_time:day".into()],
                filters: vec!["$period".into(), "events.ip <> '10.0.0.1'".into()],
                order_by: vec![("event_count".into(), true), ("day".into(), false)],
                limit: Some(5),
            })
        );
        assert_eq!(spec.filters_of(query)[0].name, "period");
        let filter = &spec.filters[0];
        assert_eq!(filter.qualifier.as_deref(), Some("events"));
        assert_eq!(filter.column, "event_time");
        assert_eq!(filter.column_sql(), "\"events\".\"event_time\"");
    }

    #[test]
    fn metric_query_mistakes_are_named() {
        let messages = |source: &str| -> Vec<String> {
            validate_err(source)
                .into_iter()
                .map(|d| d.message)
                .collect()
        };
        for (source, expected) in [
            (
                r#"query "q" { sql = "SELECT 1" metrics = [n] }"#,
                "not both",
            ),
            (r#"query "q" { by = [t.x] }"#, "name the metrics"),
            (
                r#"query "q" { metrics = 3 }"#,
                "metrics names the model's metrics",
            ),
            (
                r#"query "q" { metrics = [n] limit = 0 }"#,
                "limit is a whole number",
            ),
            (
                r#"query "q" { metrics = [n] where = 1 }"#,
                "where is a condition",
            ),
            (
                r#"query "q" { metrics = [n] where = "$nope" }"#,
                "no filter block",
            ),
            (r#"query "q" { }"#, "requires sql, or metrics"),
        ] {
            let found = messages(source);
            assert!(
                found.iter().any(|m| m.contains(expected)),
                "{expected}: {found:?}"
            );
        }
    }

    #[test]
    fn typed_filter_mistakes_are_named() {
        let messages = |source: &str| -> Vec<String> {
            validate_err(source)
                .into_iter()
                .map(|d| d.message)
                .collect()
        };
        let cases = [
            (
                TYPED.replace("\"time\"", "\"tiem\""),
                "did you mean \"time\"",
            ),
            (
                TYPED.replace("last 30 days", "last fortnight"),
                "default \"last fortnight\"",
            ),
            (
                TYPED.replace("  column  = day\n", ""),
                "name the column it compares",
            ),
            (
                TYPED.replace("  type    = \"time\"\n", ""),
                "default is what a typed filter starts at",
            ),
            (
                TYPED.replace("  column  = day\n", "  column  = day\n  plot = plot.p\n"),
                "picked on a plot or typed, not both",
            ),
            (
                TYPED.replace("  column  = day\n", "  column  = day\n  multiple = true\n"),
                "multiple is for clicks",
            ),
            (
                TYPED
                    .replace("  type    = \"time\"\n", "")
                    .replace("  default = \"last 30 days\"\n", ""),
                "requires plot (a click on it picks the value) or type",
            ),
        ];
        for (source, expected) in cases {
            let found = messages(&source);
            assert!(
                found
                    .iter()
                    .any(|m| m.to_lowercase().contains(&expected.to_lowercase())),
                "{expected}: {found:?}"
            );
        }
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
    fn a_shape_takes_geometry_or_x_and_y_and_its_own_attributes() {
        let source = r#"
query "q" { sql = "SELECT wkt, shift, n FROM t" }
plot "park" {
  type      = "shape"
  query     = query.q
  geometry  = wkt
  facet     = shift
  color     = n
  contours  = 6
  bandwidth = 70
  tooltip   = [n]
  height    = 20
}
"#;
        let spec = validate_ok(source);
        let plot = &spec.plots[0];
        assert_eq!(
            (plot.geometry.as_deref(), plot.facet.as_deref()),
            (Some("wkt"), Some("shift"))
        );
        assert_eq!((plot.contours, plot.bandwidth), (Some(6), Some(70.)));
        let has = |source: &str, words: &str| {
            let found = validate_err(source);
            assert!(found.iter().any(|d| d.message.contains(words)), "{found:?}");
        };
        has(
            &source.replace("  geometry  = wkt\n", ""),
            "draws nothing: set geometry",
        );
        assert!(
            validate_ok(&source.replace("  geometry  = wkt\n", "  x = a\n  y = b\n")).plots[0]
                .geometry
                .is_none()
        );
        has(
            &source.replace("  geometry  = wkt\n", "  geometry  = wkt\n  x = a\n"),
            "sets both geometry and x/y",
        );
        has(
            &source.replace("  contours  = 6\n", ""),
            "bandwidth smooths the density",
        );
        has(
            &source.replace("contours  = 6", "contours  = 40"),
            "contours is how many density bands",
        );
        has(
            &source.replace("  tooltip   = [n]\n", "  series = n\n"),
            "A shape draws geometry",
        );
        has(
            &source
                .replace("\"shape\"", "\"bar\"")
                .replace("  geometry  = wkt\n", "  x = wkt\n  y = n\n")
                .replace("  contours  = 6\n  bandwidth = 70\n", "")
                .replace("  color     = n\n", "")
                .replace("  tooltip   = [n]\n", ""),
            "facet is for shape plots",
        );
    }

    #[test]
    fn a_timeline_takes_a_time_lanes_a_caption_and_a_tooltip() {
        let source = r#"
query "steps" { sql = "SELECT at, actor, what, amount FROM t" }
plot "flow" {
  type    = "timeline"
  query   = query.steps
  x       = at
  series  = actor
  caption = what
  tooltip = [amount]
  description = "Each step"
  width   = 6
}
"#;
        let spec = validate_ok(source);
        let plot = &spec.plots[0];
        assert_eq!(
            (
                plot.x.as_str(),
                plot.series.as_deref(),
                plot.caption.as_deref()
            ),
            ("at", Some("actor"), Some("what"))
        );
        assert_eq!(plot.tooltip.as_deref(), Some(&["amount".to_string()][..]));
        let no_x = validate_err(&source.replace("  x       = at\n", ""));
        assert!(
            no_x.iter().any(|d| d.message.contains("requires x")),
            "{no_x:?}"
        );
        let y = validate_err(
            &source.replace("  x       = at\n", "  x       = at\n  y       = amount\n"),
        );
        assert!(
            y.iter()
                .any(|d| d.message.contains("A timeline places events")),
            "{y:?}"
        );
        let misplaced = validate_err(
            &source
                .replace("\"timeline\"", "\"map\"")
                .replace("  x       = at\n", "")
                .replace("  series  = actor\n", ""),
        );
        assert!(
            misplaced
                .iter()
                .any(|d| d.message.contains("caption is for timeline plots")),
            "{misplaced:?}"
        );
    }

    #[test]
    fn a_dashboard_block_sets_the_time_zone() {
        let source = r#"
dashboard "Operations" { timezone = "+08:00" }
query "q" { sql = "SELECT 1 AS n" }
plot "t" { type = "table" query = query.q }
"#;
        assert_eq!(validate_ok(source).timezone.as_deref(), Some("+08:00"));
        let unknown = validate_err(&source.replace("+08:00", "HKT"));
        assert!(
            unknown
                .iter()
                .any(|d| d.message.contains("Unknown timezone \"HKT\"")),
            "{unknown:?}"
        );
        let twice = validate_err(&format!(
            "{source}\ndashboard \"again\" {{ timezone = \"UTC\" }}"
        ));
        assert!(
            twice
                .iter()
                .any(|d| d.message.contains("one dashboard block")),
            "{twice:?}"
        );
        let other = validate_err(&source.replace("timezone", "zone"));
        assert!(
            other
                .iter()
                .any(|d| d.message.contains("A dashboard block holds timezone")),
            "{other:?}"
        );
    }

    #[test]
    fn a_filter_takes_several_values_on_a_bar_and_not_on_a_table() {
        let source = r#"
query "q" { sql = "SELECT 'a' AS c, 1 AS n" }
plot "bars" { type = "bar" query = query.q x = c y = n }
plot "rows" { type = "table" query = query.q }
filter "c" { plot = plot.bars multiple = true }
"#;
        assert!(validate_ok(source).filters[0].multiple);
        let table =
            validate_err(&source.replace("plot = plot.bars", "plot = plot.rows column = c"));
        assert!(
            table
                .iter()
                .any(|d| d.message.contains("a table selects one row")),
            "{table:?}"
        );
        let not_a_flag = validate_err(&source.replace("multiple = true", "multiple = \"yes\""));
        assert!(
            not_a_flag
                .iter()
                .any(|d| d.message.contains("multiple is true or false")),
            "{not_a_flag:?}"
        );
    }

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
    fn same_line_blocks_have_separate_cursor_ranges() {
        let source = r#"query "a" {sql = "SELECT 1"}   query "b" {sql = "SELECT 2"} "#;
        let spec = validate_ok(source);
        let col = source.rfind("query").unwrap() + 1;
        assert!(matches!(spec.locate(1, col), Some(Hit::Block { name, .. }) if name == "b"));
        assert!(spec.locate(1, col - 1).is_none());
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
    fn a_stacked_bar_picks_its_band_like_a_bar() {
        let spec = validate_ok(&FILTERED.replace("type = \"bar\"", "type = \"stacked_bar\""));
        let filter = spec.filters.iter().find(|f| f.name == "channel").unwrap();
        assert_eq!(filter.column, "channel", "x, as a bar's");
    }

    #[test]
    fn a_histogram_bins_a_numeric_x_alone() {
        // No y needed; y and series are mistakes.
        let spec = validate_ok(
            r#"
query "q" { sql = "SELECT 1" }
plot "h" { type = "histogram" query = query.q x = price }
plot "n" { type = "histogram" query = query.q x = name }
"#,
        );
        let columns = |_: &str| {
            Ok(vec![
                ("price".to_string(), "DOUBLE".to_string()),
                ("name".to_string(), "VARCHAR".to_string()),
            ])
        };
        let messages: Vec<String> = check_columns(&spec, &columns)
            .into_iter()
            .map(|d| d.message)
            .collect();
        assert_eq!(
            messages,
            ["histogram \"n\" bins x = \"name\" (VARCHAR), which is not numeric"]
        );

        let diagnostics = validate_err(
            r#"
query "q" { sql = "SELECT 1" }
plot "h" { type = "histogram" query = query.q x = price y = n series = s }
"#,
        );
        let messages: Vec<&str> = diagnostics.iter().map(|d| d.message.as_str()).collect();
        assert!(
            messages.contains(&"A histogram counts the rows in each range of x; it takes no y"),
            "{messages:?}"
        );
        assert!(
            messages
                .contains(&"A histogram counts the rows in each range of x; it takes no series"),
            "{messages:?}"
        );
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
    fn description_is_a_string_or_heredoc() {
        let spec = validate_ok(
            r#"
query "q" { sql = "select 1 as n" }
plot "a" { type = "card" query = query.q description = "Rows the export kept" }
plot "b" {
  type = "card"
  query = query.q
  description = <<EOT
    Every call, failed or not.
  EOT
}
"#,
        );
        assert_eq!(
            spec.plots[0].description.as_deref(),
            Some("Rows the export kept")
        );
        assert_eq!(
            spec.plots[1].description.as_deref(),
            Some("Every call, failed or not.")
        );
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
    fn a_view_is_a_named_select_sharing_names_with_sources() {
        let spec = validate_ok(
            r#"
source "trail" { path = "t.json" }
view "events" { sql = "SELECT unnest(Records) AS r FROM trail" }
query "q" { sql = "SELECT count(*) AS n FROM events" }
plot "p" { type = "card" query = query.q }
"#,
        );
        assert_eq!(spec.views.len(), 1);
        assert_eq!(spec.views[0].name, "events");
        assert_eq!(spec.views[0].line, 3);

        let diagnostics = validate_err(
            r#"
source "events" { path = "t.json" }
view "Events" { sql = "SELECT 1" }
view "2nd" { sql = "SELECT 1" }
view "picked" { sql = "SELECT * FROM t WHERE $channel" }
view "bare" { }
view "extra" { sql = "SELECT 1" path = "x.csv" }
source "extra" { path = "x.csv" }
"#,
        );
        let messages: Vec<&str> = diagnostics.iter().map(|d| d.message.as_str()).collect();
        let has = |text: &str| messages.iter().any(|m| m.contains(text));
        assert!(
            has("Duplicate name: \"Events\"; sources and views share"),
            "{messages:?}"
        );
        assert!(
            has("view \"2nd\": a view's name is how SQL reads it"),
            "{messages:?}"
        );
        assert!(
            has("view \"picked\" reads $channel, and a view takes no filter"),
            "{messages:?}"
        );
        assert!(has("view block \"bare\" requires sql"), "{messages:?}");
        assert!(
            has("A view block holds only sql; unknown attribute: path"),
            "{messages:?}"
        );
        assert!(
            has("Duplicate name: \"extra\"; sources and views share"),
            "{messages:?}"
        );
    }

    #[test]
    fn plots_say_where_they_stand_and_mistakes_are_said() {
        let spec = validate_ok(
            r#"
query "q" { sql = "SELECT 1 AS n" }
plot "a" { type = "bar" query = query.q x = n y = n width = 6 left = 6 height = 10 }
plot "b" { type = "card" query = query.q left = 9 height = 4 }
plot "c" { type = "text" title = "Notes" left = 0 height = 2 }
plot "d" { type = "timeline" query = query.q x = n left = 0 height = 8 }
"#,
        );
        let stands: Vec<(Option<u8>, Option<u8>)> =
            spec.plots.iter().map(|p| (p.left, p.height)).collect();
        assert_eq!(
            stands,
            [
                (Some(6), Some(10)),
                (Some(9), Some(4)),
                (Some(0), Some(2)),
                (Some(0), Some(8))
            ]
        );
        let diagnostics = validate_err(
            r#"
query "q" { sql = "SELECT 1 AS n" }
plot "a" { type = "bar" query = query.q x = n y = n left = 12 }
plot "b" { type = "bar" query = query.q x = n y = n height = 0 }
plot "c" { type = "bar" query = query.q x = n y = n width = 6 left = 7 }
plot "d" { type = "card" query = query.q left = 10 }
plot "e" { type = "bar" query = query.q x = n y = n height = "4" }
"#,
        );
        let messages: Vec<&str> = diagnostics.iter().map(|d| d.message.as_str()).collect();
        let count = |needle: &str| messages.iter().filter(|m| m.contains(needle)).count();
        assert_eq!(count("left is the grid column"), 1, "{messages:?}");
        assert_eq!(count("height is how many grid rows"), 2, "{messages:?}");
        assert_eq!(count("run past the grid's 12 columns"), 2, "{messages:?}");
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
