//! A dashboard `shape` plot: geometry drawn in its own coordinates, one unit
//! as long across as up, with no base map — a floor plan, a park's hectare
//! grid turned to lie flat, a reservoir's outline, a field of points whose
//! spacing is the point.
//!
//! Each row is one item: a WKT geometry (`POINT`, `LINESTRING`, `POLYGON`
//! and their `MULTI` forms, as DuckDB spatial's `ST_AsText` writes them), or
//! a point from two numeric columns `x` and `y`. Rows draw in the query's
//! order, so `ORDER BY` stacks layers: outlines first, points on top.
//!
//! `color` shades items by a number (one blue, darker for more) or colours
//! them by a category. `facet` splits the rows into small multiples drawn at
//! one scale over one extent, so a morning and an afternoon line up.
//! `contours = N` turns each panel's points into a density field — counts
//! binned on a grid and smoothed by a Gaussian of `bandwidth` units — drawn
//! as N shaded bands under white iso-lines, the same levels in every panel.
//! Points without a colour are then the field's input and are not drawn
//! one by one; give a point a colour to keep it on top as a marker.
//!
//! Building it (`build`) is pure and tested; a frame only scales the cached
//! geometry into each panel. `svg` draws the same plot for the HTML export.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;

use gpui_kit::component::plot::label::{Text, TEXT_SIZE};
use gpui_kit::component::plot::tooltip::{Dot, Tooltip, TooltipState};
use gpui_kit::component::plot::{Plot, PlotElement, PlotLabel};
use gpui_kit::component::ActiveTheme;
use gpui_kit::*;

use crate::compute::query::{ColumnKind, QueryResult};
use crate::i18n::trf;
use crate::workspace::ui::chart::parse_number;
use crate::workspace::ui::palette::SLOTS;

/// The most rows a shape plot draws; past it the rest are left out, and said.
pub(crate) const MAX_ITEMS: usize = 20_000;
/// The most panels `facet` splits into; the rest are left out, and said.
pub(crate) const MAX_FACETS: usize = 6;
/// The most contour bands; past it the shading stops telling levels apart.
pub(crate) const MAX_CONTOURS: u32 = 12;
/// Density grid cells along the extent's longer side.
const DENSITY_CELLS: usize = 260;
/// A point's dot, and how close the pointer must come to hover one.
const DOT_SIZE: f32 = 6.;
const HIT_RADIUS: f32 = 8.;
const HOVER_DOT_SIZE: f32 = 10.;
/// Room for a panel's facet label above it.
const LABEL_ROOM: f32 = 18.;
const PANEL_GAP: f32 = 10.;
const EDGE_PAD: f32 = 4.;

pub type Xy = (f64, f64);

#[derive(Clone, Debug, PartialEq)]
pub enum Geom {
    Points(Vec<Xy>),
    /// Each a run of vertices.
    Lines(Vec<Vec<Xy>>),
    /// Each polygon its rings, the outer first; holes cut by even-odd fill.
    Polygons(Vec<Vec<Vec<Xy>>>),
}

impl Geom {
    fn extend_extent(&self, e: &mut (f64, f64, f64, f64)) {
        let mut add = |&(x, y): &Xy| {
            e.0 = e.0.min(x);
            e.1 = e.1.max(x);
            e.2 = e.2.min(y);
            e.3 = e.3.max(y);
        };
        match self {
            Geom::Points(points) => points.iter().for_each(&mut add),
            Geom::Lines(lines) => lines.iter().flatten().for_each(&mut add),
            Geom::Polygons(polys) => polys.iter().flatten().flatten().for_each(&mut add),
        }
    }
}

/// How an item is coloured.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Paint {
    /// No `color` column, or its cell is empty: the plot's plain ink.
    Plain,
    /// A category's palette slot.
    Category(usize),
    /// A number's place between the column's least and most, 0 to 1.
    Value(f32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub geom: Geom,
    pub paint: Paint,
    /// The hover's title: the first tooltip column's value, else the row.
    pub title: String,
    /// `(column, value)` rows the hover lists, the colour's first.
    pub tooltip: Vec<(String, String)>,
}

/// A panel's smoothed point density on a grid over the plot's extent.
#[derive(Clone, Debug, PartialEq)]
pub struct Density {
    pub nx: usize,
    pub ny: usize,
    /// The grid's lower-left corner and a cell's side, in data units.
    pub origin: Xy,
    pub cell: f64,
    /// Each cell's band, row-major from the bottom: 0 is below the first
    /// level and left clear, `k` is between levels `k` and `k + 1`.
    pub bands: Vec<u8>,
    /// Each level's iso-line, as segments.
    pub lines: Vec<Vec<(Xy, Xy)>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Panel {
    /// The facet's value; `None` when the plot is not faceted.
    pub label: Option<String>,
    pub items: Vec<Item>,
    pub density: Option<Density>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shapes {
    pub panels: Vec<Panel>,
    /// `(min x, max x, min y, max y)` over every panel's items.
    pub extent: (f64, f64, f64, f64),
    /// The colour column's name, and its categories in slot order.
    pub color_name: Option<String>,
    pub categories: Vec<String>,
    /// The colour column's least and most, when it is a number.
    pub value_range: Option<(f64, f64)>,
    /// How many contour bands each panel's density is cut into.
    pub contours: u32,
    /// Rows whose geometry could not be read.
    pub skipped: usize,
    /// Rows past [`MAX_ITEMS`].
    pub capped_from: Option<usize>,
    /// Facet values past [`MAX_FACETS`], whose rows are left out.
    pub facets_left_out: usize,
}

impl Shapes {
    pub fn is_empty(&self) -> bool {
        self.panels.iter().all(|p| p.items.is_empty())
    }

    pub fn notices(&self) -> Vec<String> {
        let mut notes = Vec::new();
        if self.skipped > 0 {
            notes.push(trf("shape.skipped", &[&self.skipped.to_string()]));
        }
        if let Some(total) = self.capped_from {
            notes.push(trf(
                "shape.capped",
                &[&MAX_ITEMS.to_string(), &total.to_string()],
            ));
        }
        if self.facets_left_out > 0 {
            notes.push(trf(
                "shape.facets_left_out",
                &[&MAX_FACETS.to_string(), &self.facets_left_out.to_string()],
            ));
        }
        notes
    }
}

/// The columns a shape plot reads, as indexes into the result.
pub struct Columns {
    /// A WKT column, or two numeric columns for a point each.
    pub geometry: Option<usize>,
    pub xy: Option<(usize, usize)>,
    pub color: Option<usize>,
    pub facet: Option<usize>,
    pub tooltip: Vec<usize>,
}

/// The shapes `result` draws.
pub fn build(
    result: &QueryResult,
    columns: &Columns,
    contours: u32,
    bandwidth: Option<f64>,
) -> Shapes {
    let mut shapes = Shapes {
        contours: contours.min(MAX_CONTOURS),
        color_name: columns.color.map(|ix| result.columns[ix].name.clone()),
        ..Shapes::default()
    };
    let numeric_color = columns
        .color
        .is_some_and(|ix| result.columns[ix].kind == ColumnKind::Numeric);
    if let Some(ix) = columns.color.filter(|_| numeric_color) {
        let (lo, hi) = result
            .rows
            .iter()
            .filter_map(|row| parse_number(row.get(ix)?))
            .filter(|v| v.is_finite())
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
                (lo.min(v), hi.max(v))
            });
        if lo.is_finite() {
            shapes.value_range = Some((lo, hi));
        }
    }
    let mut slots: HashMap<String, usize> = HashMap::new();
    let mut facets: Vec<String> = Vec::new();
    let mut panels: Vec<Panel> = Vec::new();
    let mut left_out_facets: Vec<String> = Vec::new();
    let mut extent = (
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
    );
    let mut drawn = 0usize;
    for (row_ix, row) in result.rows.iter().enumerate() {
        let geom = match (columns.geometry, columns.xy) {
            (Some(ix), _) => row.get(ix).and_then(|cell| parse_wkt(cell)),
            (None, Some((x, y))) => row
                .get(x)
                .and_then(|c| parse_number(c))
                .zip(row.get(y).and_then(|c| parse_number(c)))
                .filter(|(x, y)| x.is_finite() && y.is_finite())
                .map(|xy| Geom::Points(vec![xy])),
            (None, None) => None,
        };
        let Some(geom) = geom else {
            shapes.skipped += 1;
            continue;
        };
        let panel_ix = match columns.facet {
            None => {
                if panels.is_empty() {
                    panels.push(Panel::default());
                }
                0
            }
            Some(ix) => {
                let value = cell_text(result, row_ix, ix);
                match facets.iter().position(|f| *f == value) {
                    Some(p) => p,
                    None if facets.len() < MAX_FACETS => {
                        facets.push(value.clone());
                        panels.push(Panel {
                            label: Some(value),
                            ..Panel::default()
                        });
                        facets.len() - 1
                    }
                    None => {
                        if !left_out_facets.contains(&value) {
                            left_out_facets.push(value);
                        }
                        continue;
                    }
                }
            }
        };
        if drawn >= MAX_ITEMS {
            shapes.capped_from = Some(shapes.capped_from.unwrap_or(MAX_ITEMS) + 1);
            continue;
        }
        drawn += 1;
        let mut tooltip = Vec::new();
        let paint = match columns.color {
            None => Paint::Plain,
            Some(ix) if result.is_sql_null(row_ix, ix) => Paint::Plain,
            Some(ix) => {
                let text = cell_text(result, row_ix, ix);
                tooltip.push((result.columns[ix].name.clone(), text.clone()));
                match (numeric_color, shapes.value_range) {
                    (true, Some((lo, hi))) => match parse_number(&text) {
                        Some(v) if hi > lo => Paint::Value(((v - lo) / (hi - lo)) as f32),
                        Some(_) => Paint::Value(1.),
                        None => Paint::Plain,
                    },
                    _ => {
                        let next = slots.len();
                        let slot = *slots.entry(text.clone()).or_insert(next);
                        if slot == next {
                            shapes.categories.push(text);
                        }
                        Paint::Category(slot)
                    }
                }
            }
        };
        for &ix in &columns.tooltip {
            if Some(ix) != columns.color {
                tooltip.push((
                    result.columns[ix].name.clone(),
                    cell_text(result, row_ix, ix),
                ));
            }
        }
        let title = columns
            .tooltip
            .first()
            .map(|&ix| cell_text(result, row_ix, ix))
            .unwrap_or_else(|| trf("shape.row", &[&(row_ix + 1).to_string()]));
        geom.extend_extent(&mut extent);
        panels[panel_ix].items.push(Item {
            geom,
            paint,
            title,
            tooltip,
        });
    }
    shapes.facets_left_out = left_out_facets.len();
    if !extent.0.is_finite() {
        return shapes;
    }
    shapes.extent = extent;
    if shapes.contours > 0 {
        let point_sets: Vec<Vec<Xy>> = panels
            .iter()
            .map(|panel| {
                panel
                    .items
                    .iter()
                    .filter_map(|item| match &item.geom {
                        Geom::Points(points) => Some(points.iter().copied()),
                        _ => None,
                    })
                    .flatten()
                    .collect()
            })
            .collect();
        let densities = densities(&point_sets, extent, shapes.contours, bandwidth);
        for (panel, density) in panels.iter_mut().zip(densities) {
            panel.density = density;
        }
    }
    shapes.panels = panels;
    shapes
}

fn cell_text(result: &QueryResult, row: usize, column: usize) -> String {
    result
        .rows
        .get(row)
        .and_then(|cells| cells.get(column))
        .cloned()
        .unwrap_or_default()
}

// ---------------------------------------------------------------- WKT

/// A WKT geometry, or `None` for anything else — an empty geometry, a
/// `GEOMETRYCOLLECTION`, or text that is not WKT. A `Z` or `M` coordinate
/// past the second is read and dropped.
pub fn parse_wkt(text: &str) -> Option<Geom> {
    let text = text.trim();
    let open = text.find('(')?;
    let head = text[..open].trim().to_ascii_uppercase();
    let kind = head.split_whitespace().next()?;
    let body = text[open..].trim();
    let tree = Tree::parse(body)?;
    match kind {
        "POINT" => Some(Geom::Points(vec![tree.coordinate()?])),
        "MULTIPOINT" => {
            // Both `MULTIPOINT (1 2, 3 4)` and `MULTIPOINT ((1 2), (3 4))`.
            let points = match &tree {
                Tree::List(items) if items.iter().all(|i| matches!(i, Tree::List(_))) => items
                    .iter()
                    .map(Tree::coordinate)
                    .collect::<Option<Vec<_>>>()?,
                _ => tree.coordinates()?,
            };
            Some(Geom::Points(points))
        }
        "LINESTRING" => Some(Geom::Lines(vec![tree.coordinates()?])),
        "MULTILINESTRING" => Some(Geom::Lines(tree.children(Tree::coordinates)?)),
        "POLYGON" => Some(Geom::Polygons(vec![tree.children(Tree::coordinates)?])),
        "MULTIPOLYGON" => Some(Geom::Polygons(
            tree.children(|polygon| polygon.children(Tree::coordinates))?,
        )),
        _ => None,
    }
}

/// WKT's nested parentheses: a list of lists, its leaves coordinate texts.
#[derive(Debug)]
enum Tree {
    Leaf(String),
    List(Vec<Tree>),
}

impl Tree {
    fn parse(text: &str) -> Option<Tree> {
        let mut stack: Vec<Vec<Tree>> = Vec::new();
        let mut leaf = String::new();
        let mut done = None;
        for c in text.chars() {
            if done.is_some() && !c.is_whitespace() {
                return None;
            }
            match c {
                '(' => stack.push(Vec::new()),
                ')' | ',' => {
                    let top = stack.last_mut()?;
                    if !leaf.trim().is_empty() {
                        top.push(Tree::Leaf(std::mem::take(&mut leaf).trim().to_string()));
                    }
                    leaf.clear();
                    if c == ')' {
                        let list = Tree::List(stack.pop()?);
                        match stack.last_mut() {
                            Some(parent) => parent.push(list),
                            None => done = Some(list),
                        }
                    }
                }
                _ => leaf.push(c),
            }
        }
        done
    }

    fn coordinate(&self) -> Option<Xy> {
        match self {
            Tree::Leaf(text) => {
                let mut parts = text.split_whitespace().map(|p| p.parse::<f64>().ok());
                let x = parts.next()??;
                let y = parts.next()??;
                (x.is_finite() && y.is_finite()).then_some((x, y))
            }
            Tree::List(items) if items.len() == 1 => items[0].coordinate(),
            Tree::List(_) => None,
        }
    }

    fn coordinates(&self) -> Option<Vec<Xy>> {
        match self {
            Tree::List(items) if !items.is_empty() => items.iter().map(Tree::coordinate).collect(),
            _ => None,
        }
    }

    fn children<T>(&self, each: impl Fn(&Tree) -> Option<T>) -> Option<Vec<T>> {
        match self {
            Tree::List(items) if !items.is_empty() => items.iter().map(each).collect(),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------- density

/// Each point set's density on one grid over `extent`, cut at `levels`
/// shared by every set, so a band means the same count everywhere.
fn densities(
    sets: &[Vec<Xy>],
    extent: (f64, f64, f64, f64),
    levels: u32,
    bandwidth: Option<f64>,
) -> Vec<Option<Density>> {
    let (x0, x1, y0, y1) = extent;
    let span = (x1 - x0).max(y1 - y0);
    if span.is_nan() || span <= 0. || levels == 0 {
        return vec![None; sets.len()];
    }
    let all: Vec<Xy> = sets.iter().flatten().copied().collect();
    let h = bandwidth
        .filter(|h| *h > 0. && h.is_finite())
        .or_else(|| silverman(&all))
        .unwrap_or(span / 40.);
    // Pad by the kernel's reach so a field near the edge is not cut off.
    let pad = 2. * h;
    let cell = (span + 2. * pad) / DENSITY_CELLS as f64;
    let origin = (x0 - pad, y0 - pad);
    let nx = (((x1 - x0) + 2. * pad) / cell).ceil() as usize + 1;
    let ny = (((y1 - y0) + 2. * pad) / cell).ceil() as usize + 1;
    let fields: Vec<Option<Vec<f64>>> = sets
        .iter()
        .map(|points| {
            (!points.is_empty()).then(|| smoothed(points, origin, cell, nx, ny, h / cell))
        })
        .collect();
    let max = fields
        .iter()
        .flatten()
        .flatten()
        .fold(0f64, |m, v| m.max(*v));
    if max.is_nan() || max <= 0. {
        return vec![None; sets.len()];
    }
    // Levels evenly between nothing and the peak, the peak itself excluded.
    let cuts: Vec<f64> = (1..=levels)
        .map(|k| max * k as f64 / (levels + 1) as f64)
        .collect();
    fields
        .into_iter()
        .map(|field| {
            let field = field?;
            let bands = field
                .iter()
                .map(|v| cuts.iter().take_while(|c| v >= c).count() as u8)
                .collect();
            let lines = cuts
                .iter()
                .map(|&cut| isoline(&field, nx, ny, origin, cell, cut))
                .collect();
            Some(Density {
                nx,
                ny,
                origin,
                cell,
                bands,
                lines,
            })
        })
        .collect()
}

/// Silverman's rule on each axis, the narrower kept: a park's long axis
/// would otherwise smooth its whole width into one ridge.
fn silverman(points: &[Xy]) -> Option<f64> {
    if points.len() < 2 {
        return None;
    }
    let n = points.len() as f64;
    let axis = |pick: fn(&Xy) -> f64| {
        let mut values: Vec<f64> = points.iter().map(pick).collect();
        values.sort_by(f64::total_cmp);
        let mean = values.iter().sum::<f64>() / n;
        let sd = (values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1.)).sqrt();
        let q = |p: f64| values[((values.len() - 1) as f64 * p).round() as usize];
        let iqr = (q(0.75) - q(0.25)) / 1.34;
        let spread = if iqr > 0. { sd.min(iqr) } else { sd };
        0.9 * spread * n.powf(-0.2)
    };
    let h = axis(|p| p.0).min(axis(|p| p.1));
    (h > 0.).then_some(h)
}

/// Points counted into the grid, then blurred by a Gaussian of `sigma`
/// cells, rows then columns.
fn smoothed(points: &[Xy], origin: Xy, cell: f64, nx: usize, ny: usize, sigma: f64) -> Vec<f64> {
    let mut grid = vec![0f64; nx * ny];
    for &(x, y) in points {
        let i = ((x - origin.0) / cell).round() as isize;
        let j = ((y - origin.1) / cell).round() as isize;
        if (0..nx as isize).contains(&i) && (0..ny as isize).contains(&j) {
            grid[j as usize * nx + i as usize] += 1.;
        }
    }
    let sigma = sigma.max(0.5);
    let reach = (3. * sigma).ceil() as isize;
    let kernel: Vec<f64> = (-reach..=reach)
        .map(|k| (-(k * k) as f64 / (2. * sigma * sigma)).exp())
        .collect();
    let blur = |src: &[f64], len: usize, stride: usize, count: usize, step: usize| {
        let mut out = vec![0f64; src.len()];
        for line in 0..count {
            let base = line * step;
            for i in 0..len {
                let mut sum = 0.;
                for (k, w) in kernel.iter().enumerate() {
                    let at = i as isize + k as isize - reach;
                    if (0..len as isize).contains(&at) {
                        sum += w * src[base + at as usize * stride];
                    }
                }
                out[base + i * stride] = sum;
            }
        }
        out
    };
    let rows = blur(&grid, nx, 1, ny, nx);
    blur(&rows, ny, nx, nx, 1)
}

/// Marching squares over cell centres: the segments where `field` crosses
/// `cut`, a saddle split by its centre's mean.
fn isoline(field: &[f64], nx: usize, ny: usize, origin: Xy, cell: f64, cut: f64) -> Vec<(Xy, Xy)> {
    let at = |i: usize, j: usize| field[j * nx + i];
    let pos = |i: f64, j: f64| (origin.0 + i * cell, origin.1 + j * cell);
    let mut segments = Vec::new();
    for j in 0..ny.saturating_sub(1) {
        for i in 0..nx.saturating_sub(1) {
            // Corners anticlockwise from the lower left.
            let v = [at(i, j), at(i + 1, j), at(i + 1, j + 1), at(i, j + 1)];
            let mask = v
                .iter()
                .enumerate()
                .fold(0u8, |m, (k, val)| m | (((*val >= cut) as u8) << k));
            if mask == 0 || mask == 15 {
                continue;
            }
            let t = |a: f64, b: f64| {
                if (b - a).abs() < f64::EPSILON {
                    0.5
                } else {
                    ((cut - a) / (b - a)).clamp(0., 1.)
                }
            };
            let (fi, fj) = (i as f64, j as f64);
            // Crossings on the bottom, right, top and left edges.
            let edge = [
                pos(fi + t(v[0], v[1]), fj),
                pos(fi + 1., fj + t(v[1], v[2])),
                pos(fi + t(v[3], v[2]), fj + 1.),
                pos(fi, fj + t(v[0], v[3])),
            ];
            let centre_high = v.iter().sum::<f64>() / 4. >= cut;
            let pairs: &[(usize, usize)] = match mask {
                1 | 14 => &[(3, 0)],
                2 | 13 => &[(0, 1)],
                3 | 12 => &[(3, 1)],
                4 | 11 => &[(1, 2)],
                6 | 9 => &[(0, 2)],
                7 | 8 => &[(3, 2)],
                5 if centre_high => &[(3, 2), (0, 1)],
                5 => &[(3, 0), (1, 2)],
                10 if centre_high => &[(3, 0), (1, 2)],
                10 => &[(0, 1), (3, 2)],
                _ => &[],
            };
            segments.extend(pairs.iter().map(|&(a, b)| (edge[a], edge[b])));
        }
    }
    segments
}

// ---------------------------------------------------------------- layout

/// One panel's place: its area in the plot, and the transform from data
/// units into it.
#[derive(Clone, Copy, Debug)]
struct PanelView {
    area: Bounds<f32>,
    centre: Xy,
    scale: f64,
}

impl PanelView {
    fn project(&self, (x, y): Xy) -> (f32, f32) {
        (
            self.area.origin.x
                + self.area.size.width / 2.
                + ((x - self.centre.0) * self.scale) as f32,
            self.area.origin.y + self.area.size.height / 2.
                - ((y - self.centre.1) * self.scale) as f32,
        )
    }
}

/// The panels' places in a `width` × `height` box: the grid of columns that
/// gives the largest common scale, every panel at that scale, centred.
fn layout(shapes: &Shapes, width: f32, height: f32) -> Vec<PanelView> {
    let n = shapes.panels.len().max(1);
    let labelled = shapes.panels.iter().any(|p| p.label.is_some());
    let label = if labelled { LABEL_ROOM } else { 0. };
    let (x0, x1, y0, y1) = shapes.extent;
    let span_x = (x1 - x0).max(1e-9) * 1.04;
    let span_y = (y1 - y0).max(1e-9) * 1.04;
    let fit = |cols: usize| {
        let rows = n.div_ceil(cols);
        let w = (width - EDGE_PAD * 2. - PANEL_GAP * (cols - 1) as f32) / cols as f32;
        let h = (height - EDGE_PAD * 2. - PANEL_GAP * (rows - 1) as f32) / rows as f32 - label;
        ((w as f64 / span_x).min(h as f64 / span_y), w, h, rows)
    };
    let cols = (1..=n)
        .max_by(|a, b| fit(*a).0.total_cmp(&fit(*b).0).then(b.cmp(a)))
        .unwrap_or(1);
    let (scale, w, h, _) = fit(cols);
    let scale = scale.max(1e-12);
    (0..n)
        .map(|k| {
            let (col, row) = (k % cols, k / cols);
            PanelView {
                area: Bounds {
                    origin: point(
                        EDGE_PAD + col as f32 * (w + PANEL_GAP),
                        EDGE_PAD + row as f32 * (h + label + PANEL_GAP) + label,
                    ),
                    size: size(w.max(1.), h.max(1.)),
                },
                centre: ((x0 + x1) / 2., (y0 + y1) / 2.),
                scale,
            }
        })
        .collect()
}

/// A band's share of the colour ramp: the lowest band visible but pale.
fn band_share(band: u8, levels: u32) -> f32 {
    0.08 + 0.92 * (band as f32 - 1.) / (levels.max(2) - 1) as f32
}

// ---------------------------------------------------------------- GPUI

pub(crate) struct ShapePlot {
    id: ElementId,
    data: Arc<Shapes>,
}

impl ShapePlot {
    pub(crate) fn new(id: impl Into<ElementId>, data: Arc<Shapes>) -> Self {
        Self {
            id: id.into(),
            data,
        }
    }
}

fn paint_color(paint: Paint, plain: Hsla, cx: &App) -> Hsla {
    match paint {
        Paint::Plain => plain,
        Paint::Category(slot) => crate::workspace::ui::palette::color(slot % SLOTS, cx),
        Paint::Value(t) => crate::workspace::ui::palette::sequential(t, cx).0,
    }
}

impl IntoElement for ShapePlot {
    type Element = PlotElement<Self>;

    fn into_element(self) -> Self::Element {
        PlotElement::new(self)
    }
}

impl Plot for ShapePlot {
    fn paint(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let views = layout(
            &self.data,
            bounds.size.width.as_f32(),
            bounds.size.height.as_f32(),
        );
        let theme = cx.theme();
        let (muted, muted_fg, border, background, foreground, blue) = (
            theme.muted,
            theme.muted_foreground,
            theme.border,
            theme.background,
            theme.foreground,
            theme.blue,
        );
        let at = |x: f32, y: f32| bounds.origin + point(px(x), px(y));
        let mut labels = Vec::new();
        for (panel, view) in self.data.panels.iter().zip(&views) {
            if let Some(label) = &panel.label {
                labels.push(Text::new(
                    label.clone(),
                    point(
                        px(view.area.origin.x),
                        px(view.area.origin.y - TEXT_SIZE - 4.),
                    ),
                    muted_fg,
                ));
            }
            let area = Bounds {
                origin: at(view.area.origin.x, view.area.origin.y),
                size: size(px(view.area.size.width), px(view.area.size.height)),
            };
            window.with_content_mask(Some(ContentMask { bounds: area }), |window| {
                if let Some(density) = &panel.density {
                    let side = (density.cell * view.scale) as f32 + 0.5;
                    for j in 0..density.ny {
                        for i in 0..density.nx {
                            let band = density.bands[j * density.nx + i];
                            if band == 0 {
                                continue;
                            }
                            let (x, y) = view.project((
                                density.origin.0 + (i as f64 - 0.5) * density.cell,
                                density.origin.1 + (j as f64 + 0.5) * density.cell,
                            ));
                            let (fill, _) = crate::workspace::ui::palette::sequential(
                                band_share(band, self.data.contours),
                                cx,
                            );
                            window.paint_quad(gpui_kit::fill(
                                Bounds::new(at(x, y), size(px(side), px(side))),
                                fill,
                            ));
                        }
                    }
                    for line in &density.lines {
                        let mut path = PathBuilder::stroke(px(0.8));
                        for (a, b) in line {
                            let (ax, ay) = view.project(*a);
                            let (bx, by) = view.project(*b);
                            path.move_to(at(ax, ay));
                            path.line_to(at(bx, by));
                        }
                        if let Ok(path) = path.build() {
                            window.paint_path(path, background.opacity(0.85));
                        }
                    }
                }
                for item in &panel.items {
                    match &item.geom {
                        Geom::Polygons(polygons) => {
                            let plain = if panel.density.is_some() {
                                muted.opacity(0.)
                            } else {
                                muted
                            };
                            let color = paint_color(item.paint, plain, cx);
                            for rings in polygons {
                                let mut path = PathBuilder::fill();
                                let mut outline = PathBuilder::stroke(px(1.));
                                for ring in rings {
                                    let pts: Vec<Point<Pixels>> = ring
                                        .iter()
                                        .map(|p| {
                                            let (x, y) = view.project(*p);
                                            at(x, y)
                                        })
                                        .collect();
                                    path.add_polygon(&pts, true);
                                    outline.add_polygon(&pts, true);
                                }
                                if let Ok(path) = path.build() {
                                    window.paint_path(path, color);
                                }
                                if let Ok(outline) = outline.build() {
                                    let edge = if item.paint == Paint::Plain {
                                        border
                                    } else {
                                        background
                                    };
                                    window.paint_path(outline, edge);
                                }
                            }
                        }
                        Geom::Lines(lines) => {
                            let color = paint_color(item.paint, muted_fg, cx);
                            let mut path = PathBuilder::stroke(px(1.5));
                            for line in lines {
                                let pts: Vec<Point<Pixels>> = line
                                    .iter()
                                    .map(|p| {
                                        let (x, y) = view.project(*p);
                                        at(x, y)
                                    })
                                    .collect();
                                path.add_polygon(&pts, false);
                            }
                            if let Ok(path) = path.build() {
                                window.paint_path(path, color);
                            }
                        }
                        // Uncoloured points under contours are the density's
                        // input: the field draws them.
                        Geom::Points(_)
                            if panel.density.is_some() && item.paint == Paint::Plain => {}
                        Geom::Points(points) => {
                            let plain = if panel.density.is_some() {
                                foreground.opacity(0.55)
                            } else {
                                blue
                            };
                            let color = paint_color(item.paint, plain, cx);
                            let r = DOT_SIZE / 2.;
                            for p in points {
                                let (x, y) = view.project(*p);
                                window.paint_quad(quad(
                                    Bounds::new(at(x - r, y - r), size(px(DOT_SIZE), px(DOT_SIZE))),
                                    px(r),
                                    Background::from(color),
                                    px(1.),
                                    background,
                                    BorderStyle::default(),
                                ));
                            }
                        }
                    }
                }
            });
        }
        PlotLabel::new(labels).paint(&bounds, window, cx);
    }

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn tooltip_state(
        &self,
        position: Point<Pixels>,
        bounds: Bounds<Pixels>,
        _cx: &App,
    ) -> Option<TooltipState> {
        let views = layout(
            &self.data,
            bounds.size.width.as_f32(),
            bounds.size.height.as_f32(),
        );
        let (px_, py_) = (position.x.as_f32(), position.y.as_f32());
        let mut flat = 0usize;
        let mut best: Option<(usize, (f32, f32), u8, f32)> = None;
        for (panel, view) in self.data.panels.iter().zip(&views) {
            for item in &panel.items {
                // A point beats a line beats the polygon under both; among
                // equals the closest, then the one painted last.
                let hit = match &item.geom {
                    Geom::Points(_) if panel.density.is_some() && item.paint == Paint::Plain => {
                        None
                    }
                    Geom::Points(points) => points
                        .iter()
                        .map(|p| view.project(*p))
                        .map(|(x, y)| ((x, y), (x - px_).hypot(y - py_)))
                        .filter(|(_, d)| *d <= HIT_RADIUS)
                        .min_by(|a, b| a.1.total_cmp(&b.1))
                        .map(|(at, d)| (at, 3u8, d)),
                    Geom::Lines(lines) => lines
                        .iter()
                        .flat_map(|line| line.windows(2))
                        .map(|w| {
                            let a = view.project(w[0]);
                            let b = view.project(w[1]);
                            segment_distance((px_, py_), a, b)
                        })
                        .filter(|(_, d)| *d <= 4.)
                        .min_by(|a, b| a.1.total_cmp(&b.1))
                        .map(|(at, d)| (at, 2u8, d)),
                    Geom::Polygons(polygons) => polygons
                        .iter()
                        .any(|rings| {
                            let projected: Vec<Vec<(f32, f32)>> = rings
                                .iter()
                                .map(|ring| ring.iter().map(|p| view.project(*p)).collect())
                                .collect();
                            inside((px_, py_), &projected)
                        })
                        .then_some(((px_, py_), 1u8, 0.)),
                };
                if let Some((at, rank, d)) = hit {
                    let better = match best {
                        None => true,
                        Some((_, _, r, bd)) => rank > r || (rank == r && d <= bd),
                    };
                    if better {
                        best = Some((flat, at, rank, d));
                    }
                }
                flat += 1;
            }
        }
        let (index, (x, y), _, _) = best?;
        let at = point(px(x), px(y));
        Some(TooltipState::new(index, at, vec![at]))
    }

    fn tooltip(
        &self,
        state: &TooltipState,
        cursor: Point<Pixels>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let mut seen = 0usize;
        let (panel, item) = self.data.panels.iter().find_map(|panel| {
            let found = panel.items.get(state.index.checked_sub(seen)?);
            seen += panel.items.len();
            found.map(|item| (panel, item))
        })?;
        let color = paint_color(item.paint, cx.theme().blue, cx);
        let mut tooltip = Tooltip::new(cursor, bounds.size)
            .gap(px(8.))
            .dots(state.dots.iter().map(|at| {
                Dot::new(*at)
                    .size(px(HOVER_DOT_SIZE))
                    .stroke(cx.theme().background)
                    .fill(color)
            }))
            .title(item.title.clone());
        if let Some(label) = &panel.label {
            tooltip = tooltip.plain_row(label.clone(), "");
        }
        for (k, (name, value)) in item.tooltip.iter().enumerate() {
            tooltip = if k == 0 && item.paint != Paint::Plain {
                tooltip.row(color, name.clone(), value.clone())
            } else {
                tooltip.plain_row(name.clone(), value.clone())
            };
        }
        Some(tooltip.into_any_element())
    }
}

fn segment_distance(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> ((f32, f32), f32) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0. {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0., 1.)
    } else {
        0.
    };
    let at = (a.0 + t * dx, a.1 + t * dy);
    (at, (p.0 - at.0).hypot(p.1 - at.1))
}

/// Even-odd point in polygon over all of its rings, so a hole is outside.
fn inside(p: (f32, f32), rings: &[Vec<(f32, f32)>]) -> bool {
    let mut inside = false;
    for ring in rings {
        let n = ring.len();
        for k in 0..n {
            let (a, b) = (ring[k], ring[(k + 1) % n]);
            if (a.1 > p.1) != (b.1 > p.1) && p.0 < a.0 + (p.1 - a.1) * (b.0 - a.0) / (b.1 - a.1) {
                inside = !inside;
            }
        }
    }
    inside
}

/// The legend: the categories in slot order, or three steps of the ramp
/// with the colour column's values.
pub(crate) fn legend(shapes: &Shapes, cx: &App) -> Vec<(Hsla, SharedString)> {
    if let Some((lo, hi)) = shapes.value_range {
        return [0f32, 0.5, 1.]
            .into_iter()
            .map(|t| {
                let value = lo + (hi - lo) * t as f64;
                (
                    crate::workspace::ui::palette::sequential(t, cx).0,
                    SharedString::from(crate::workspace::ui::chart::format_value(value)),
                )
            })
            .collect();
    }
    shapes
        .categories
        .iter()
        .enumerate()
        .map(|(slot, name)| {
            (
                crate::workspace::ui::palette::color(slot % SLOTS, cx),
                SharedString::from(name.clone()),
            )
        })
        .collect()
}

// ---------------------------------------------------------------- SVG

/// The plot as an inline SVG for the HTML export, `width` wide and as tall
/// as the panels need, in the light palette.
pub(crate) fn svg(shapes: &Shapes, width: f32) -> String {
    let n = shapes.panels.len().max(1) as f32;
    let (x0, x1, y0, y1) = shapes.extent;
    let aspect = ((y1 - y0) / (x1 - x0).max(1e-9)).clamp(0.05, 4.) as f32;
    let labelled = shapes.panels.iter().any(|p| p.label.is_some());
    let height = (width * aspect + if labelled { LABEL_ROOM } else { 0. } + PANEL_GAP) * n;
    let height = height.min(width * 3.).max(120.);
    let views = layout(shapes, width, height);
    let palette = crate::workspace::ui::palette::LIGHT;
    let ramp = |t: f32| crate::workspace::ui::palette::sequential_light_hex(t);
    let hex = |paint: Paint, plain: &str| match paint {
        Paint::Plain => plain.to_string(),
        Paint::Category(slot) => format!("#{:06x}", palette[slot % SLOTS]),
        Paint::Value(t) => format!("#{:06x}", ramp(t)),
    };
    let mut out = String::new();
    let _ = write!(
        out,
        "<svg class=\"shape\" viewBox=\"0 0 {width:.0} {height:.0}\" role=\"img\" \
         style=\"width:100%;height:auto\">"
    );
    for (k, (panel, view)) in shapes.panels.iter().zip(&views).enumerate() {
        let a = view.area;
        let _ = write!(
            out,
            "<clipPath id=\"shape-clip-{k}\"><rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\"/></clipPath>",
            a.origin.x, a.origin.y, a.size.width, a.size.height
        );
        if let Some(label) = &panel.label {
            let _ = write!(
                out,
                "<text class=\"tick\" x=\"{:.1}\" y=\"{:.1}\">{}</text>",
                a.origin.x,
                a.origin.y - 5.,
                crate::workspace::html_page::escape(label)
            );
        }
        let _ = write!(out, "<g clip-path=\"url(#shape-clip-{k})\">");
        if let Some(d) = &panel.density {
            let side = d.cell * view.scale + 0.5;
            for j in 0..d.ny {
                for i in 0..d.nx {
                    let band = d.bands[j * d.nx + i];
                    if band == 0 {
                        continue;
                    }
                    let (x, y) = view.project((
                        d.origin.0 + (i as f64 - 0.5) * d.cell,
                        d.origin.1 + (j as f64 + 0.5) * d.cell,
                    ));
                    let _ = write!(
                        out,
                        "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{side:.1}\" height=\"{side:.1}\" fill=\"#{:06x}\"/>",
                        ramp(band_share(band, shapes.contours))
                    );
                }
            }
            for line in &d.lines {
                out.push_str("<path fill=\"none\" stroke=\"#fff\" stroke-opacity=\".85\" stroke-width=\".8\" d=\"");
                for (a, b) in line {
                    let (ax, ay) = view.project(*a);
                    let (bx, by) = view.project(*b);
                    let _ = write!(out, "M{ax:.1} {ay:.1}L{bx:.1} {by:.1}");
                }
                out.push_str("\"/>");
            }
        }
        for item in &panel.items {
            let ring_path = |ring: &[Xy], close: bool| {
                let mut d = String::new();
                for (k, p) in ring.iter().enumerate() {
                    let (x, y) = view.project(*p);
                    let _ = write!(d, "{}{x:.1} {y:.1}", if k == 0 { "M" } else { "L" });
                }
                if close {
                    d.push('Z');
                }
                d
            };
            let title = format!(
                "<title>{}</title>",
                crate::workspace::html_page::escape(&item.title)
            );
            match &item.geom {
                Geom::Polygons(polygons) => {
                    let plain = if panel.density.is_some() {
                        "none"
                    } else {
                        "#f0f0f2"
                    };
                    let fill = hex(item.paint, plain);
                    let stroke = if item.paint == Paint::Plain {
                        "#d1d1d6"
                    } else {
                        "#fff"
                    };
                    for rings in polygons {
                        let d: String = rings.iter().map(|r| ring_path(r, true)).collect();
                        let _ = write!(
                            out,
                            "<path fill-rule=\"evenodd\" fill=\"{fill}\" stroke=\"{stroke}\" d=\"{d}\">{title}</path>"
                        );
                    }
                }
                Geom::Lines(lines) => {
                    let d: String = lines.iter().map(|l| ring_path(l, false)).collect();
                    let _ = write!(
                        out,
                        "<path fill=\"none\" stroke=\"{}\" stroke-width=\"1.5\" d=\"{d}\">{title}</path>",
                        hex(item.paint, "#6e6e73")
                    );
                }
                Geom::Points(_) if panel.density.is_some() && item.paint == Paint::Plain => {}
                Geom::Points(points) => {
                    let plain = if panel.density.is_some() {
                        "#1d1d1f"
                    } else {
                        "#2a78d6"
                    };
                    let fill = hex(item.paint, plain);
                    for p in points {
                        let (x, y) = view.project(*p);
                        let _ = write!(
                            out,
                            "<circle cx=\"{x:.1}\" cy=\"{y:.1}\" r=\"{:.1}\" fill=\"{fill}\" stroke=\"#fff\">{title}</circle>",
                            DOT_SIZE / 2.
                        );
                    }
                }
            }
        }
        out.push_str("</g>");
    }
    out.push_str("</svg>");
    out
}

#[cfg(test)]
mod tests {
    use super::{
        build, inside, layout, parse_wkt, segment_distance, svg, Columns, Density, Geom, Paint,
        Panel, Shapes, MAX_FACETS,
    };
    use crate::compute::query::{ColumnKind, ColumnMeta, QueryResult};

    fn column(name: &str, kind: ColumnKind) -> ColumnMeta {
        ColumnMeta {
            name: name.into(),
            duck_type: format!("{kind:?}"),
            kind,
        }
    }

    fn result(columns: Vec<ColumnMeta>, rows: Vec<Vec<&str>>) -> QueryResult {
        QueryResult {
            columns,
            rows: rows
                .into_iter()
                .map(|row| row.into_iter().map(String::from).collect())
                .collect(),
            elapsed_ms: 0,
            truncated: false,
            text_nulls: Default::default(),
        }
    }

    #[test]
    fn wkt_reads_every_kind_duckdb_writes() {
        assert_eq!(parse_wkt("POINT (1 2)"), Some(Geom::Points(vec![(1., 2.)])));
        assert_eq!(
            parse_wkt("point z (1 2 3)"),
            Some(Geom::Points(vec![(1., 2.)]))
        );
        assert_eq!(
            parse_wkt("MULTIPOINT ((1 2), (3 4))"),
            Some(Geom::Points(vec![(1., 2.), (3., 4.)]))
        );
        assert_eq!(
            parse_wkt("MULTIPOINT (1 2, 3 4)"),
            Some(Geom::Points(vec![(1., 2.), (3., 4.)]))
        );
        assert_eq!(
            parse_wkt("LINESTRING (0 0, 1 1)"),
            Some(Geom::Lines(vec![vec![(0., 0.), (1., 1.)]]))
        );
        assert_eq!(
            parse_wkt("POLYGON ((0 0, 2 0, 2 2, 0 0), (0.5 0.5, 1 0.5, 1 1, 0.5 0.5))").map(|g| {
                match g {
                    Geom::Polygons(p) => p[0].len(),
                    _ => 0,
                }
            }),
            Some(2)
        );
        assert!(matches!(
            parse_wkt("MULTIPOLYGON (((0 0, 1 0, 1 1, 0 0)), ((5 5, 6 5, 6 6, 5 5)))"),
            Some(Geom::Polygons(p)) if p.len() == 2
        ));
        assert_eq!(parse_wkt("POINT EMPTY"), None);
        assert_eq!(parse_wkt("GEOMETRYCOLLECTION (POINT (1 2))"), None);
        assert_eq!(parse_wkt("not wkt"), None);
        assert_eq!(parse_wkt("POINT (1 2) trailing"), None);
    }

    #[test]
    fn rows_split_into_facets_in_order_and_share_one_extent() {
        let data = result(
            vec![
                column("g", ColumnKind::Text),
                column("shift", ColumnKind::Text),
                column("n", ColumnKind::Numeric),
            ],
            vec![
                vec!["POLYGON ((0 0, 1 0, 1 1, 0 1, 0 0))", "PM", "4"],
                vec!["POLYGON ((1 0, 2 0, 2 1, 1 1, 1 0))", "AM", "8"],
                vec!["POINT (10 5)", "AM", "0"],
                vec!["broken", "AM", "1"],
            ],
        );
        let shapes = build(
            &data,
            &Columns {
                geometry: Some(0),
                xy: None,
                color: Some(2),
                facet: Some(1),
                tooltip: vec![1],
            },
            0,
            None,
        );
        let labels: Vec<_> = shapes
            .panels
            .iter()
            .map(|p| p.label.clone().unwrap())
            .collect();
        assert_eq!(labels, ["PM", "AM"]);
        assert_eq!(shapes.panels[1].items.len(), 2);
        assert_eq!(shapes.skipped, 1);
        assert_eq!(shapes.extent, (0., 10., 0., 5.));
        assert_eq!(shapes.value_range, Some((0., 8.)));
        assert_eq!(shapes.panels[1].items[0].paint, Paint::Value(1.));
        assert_eq!(shapes.panels[0].items[0].paint, Paint::Value(0.5));
        assert_eq!(shapes.panels[0].items[0].title, "PM");
    }

    #[test]
    fn text_colours_are_categories_and_xy_columns_are_points() {
        let data = result(
            vec![
                column("x", ColumnKind::Numeric),
                column("y", ColumnKind::Numeric),
                column("kind", ColumnKind::Text),
            ],
            vec![
                vec!["0", "0", "a"],
                vec!["1", "2", "b"],
                vec!["2", "1", "a"],
            ],
        );
        let shapes = build(
            &data,
            &Columns {
                geometry: None,
                xy: Some((0, 1)),
                color: Some(2),
                facet: None,
                tooltip: vec![],
            },
            0,
            None,
        );
        assert_eq!(shapes.categories, ["a", "b"]);
        let paints: Vec<_> = shapes.panels[0].items.iter().map(|i| i.paint).collect();
        assert_eq!(
            paints,
            [Paint::Category(0), Paint::Category(1), Paint::Category(0)]
        );
        assert_eq!(
            shapes.panels[0].items[1].title,
            crate::i18n::trf("shape.row", &["2"])
        );
    }

    #[test]
    fn facets_past_the_cap_are_left_out_and_counted() {
        let rows: Vec<Vec<String>> = (0..9)
            .map(|k| vec![format!("POINT ({k} 0)"), format!("f{k}")])
            .collect();
        let data = result(
            vec![column("g", ColumnKind::Text), column("f", ColumnKind::Text)],
            rows.iter()
                .map(|r| r.iter().map(String::as_str).collect())
                .collect(),
        );
        let shapes = build(
            &data,
            &Columns {
                geometry: Some(0),
                xy: None,
                color: None,
                facet: Some(1),
                tooltip: vec![],
            },
            0,
            None,
        );
        assert_eq!(shapes.panels.len(), MAX_FACETS);
        assert_eq!(shapes.facets_left_out, 3);
    }

    #[test]
    fn contours_share_levels_across_panels_and_peak_where_points_crowd() {
        let mut rows = Vec::new();
        // A tight cluster in one panel, a sparse spread in the other.
        for k in 0..60 {
            rows.push(vec![
                format!("{}", (k % 5) as f64 * 0.05),
                "0".into(),
                "dense".into(),
            ]);
        }
        for k in 0..10 {
            rows.push(vec![format!("{}", k as f64), "0".into(), "sparse".into()]);
        }
        rows.push(vec!["0".into(), "3".into(), "sparse".into()]);
        let data = result(
            vec![
                column("x", ColumnKind::Numeric),
                column("y", ColumnKind::Numeric),
                column("f", ColumnKind::Text),
            ],
            rows.iter()
                .map(|r| r.iter().map(String::as_str).collect())
                .collect(),
        );
        let shapes = build(
            &data,
            &Columns {
                geometry: None,
                xy: Some((0, 1)),
                color: None,
                facet: Some(2),
                tooltip: vec![],
            },
            4,
            Some(0.5),
        );
        let dense = shapes.panels[0].density.as_ref().unwrap();
        let sparse = shapes.panels[1].density.as_ref().unwrap();
        let top = |d: &Density| *d.bands.iter().max().unwrap();
        assert_eq!(top(dense), 4);
        assert!(top(sparse) < top(dense));
        assert_eq!(dense.lines.len(), 4);
        assert!(!dense.lines[0].is_empty());
        // The isoline of the lowest level surrounds the cluster's centre.
        let xs: Vec<f64> = dense.lines[0].iter().map(|(a, _)| a.0).collect();
        let (lo, hi) = xs
            .iter()
            .fold((f64::MAX, f64::MIN), |(l, h), x| (l.min(*x), h.max(*x)));
        assert!(lo < 0.1 && hi > 0.1);
    }

    #[test]
    fn panels_share_one_scale_and_pick_the_roomier_grid() {
        let shapes = Shapes {
            panels: vec![Panel::default(), Panel::default()],
            extent: (0., 10., 0., 1.),
            ..Shapes::default()
        };
        // A wide strip stacks its panels rather than set them side by side.
        let views = layout(&shapes, 800., 400.);
        assert_eq!(views.len(), 2);
        assert_eq!(views[0].scale, views[1].scale);
        assert!(views[1].area.origin.y > views[0].area.origin.y);
        assert_eq!(views[0].area.origin.x, views[1].area.origin.x);
        // Equal aspect: a unit square is square on screen.
        let (ax, ay) = views[0].project((0., 0.));
        let (bx, by) = views[0].project((1., 1.));
        assert!(((bx - ax) - (ay - by)).abs() < 1e-3);
    }

    #[test]
    fn hit_tests_see_holes_and_segments() {
        let square = vec![(0., 0.), (10., 0.), (10., 10.), (0., 10.)];
        let hole = vec![(4., 4.), (6., 4.), (6., 6.), (4., 6.)];
        assert!(inside((2., 2.), std::slice::from_ref(&square)));
        assert!(!inside((5., 5.), &[square, hole]));
        let (_, d) = segment_distance((5., 3.), (0., 0.), (10., 0.));
        assert!((d - 3.).abs() < 1e-6);
    }

    #[test]
    fn the_svg_draws_each_panel_clipped_and_labelled() {
        let data = result(
            vec![column("g", ColumnKind::Text), column("f", ColumnKind::Text)],
            vec![
                vec!["POLYGON ((0 0, 4 0, 4 1, 0 1, 0 0))", "AM"],
                vec!["POINT (1 0.5)", "PM"],
            ],
        );
        let shapes = build(
            &data,
            &Columns {
                geometry: Some(0),
                xy: None,
                color: None,
                facet: Some(1),
                tooltip: vec![],
            },
            0,
            None,
        );
        let svg = svg(&shapes, 600.);
        assert!(svg.starts_with("<svg"));
        assert_eq!(svg.matches("<clipPath").count(), 2);
        assert!(svg.contains(">AM</text>") && svg.contains(">PM</text>"));
        assert!(svg.contains("<circle") && svg.contains("fill-rule=\"evenodd\""));
    }
}
