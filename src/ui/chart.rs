//! Chart tab of the results panel: renders the current row set as a chart.
//! The kind is picked by the user, or by `ChartKind::Auto`: a latitude and a
//! longitude column → a map ([`crate::ui::geo`]); first column temporal →
//! multi-series area chart (time series, one series per numeric column);
//! otherwise bar chart — first column as the band label, numeric columns as
//! the values. Line, scatter and pie are a click away.
//!
//! Deriving chart data walks every result row, so it happens once per result
//! set (`ChartData::prepare`) and is cached by the results panel. The panel
//! itself is rebuilt on every frame, and hands the cached rows to the chart as
//! `Rc`s so a frame costs refcount bumps rather than a copy of the row set.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::chart::{AreaChart, PieChart};
use gpui_kit::component::ActiveTheme;
use gpui_kit::component::{h_flex, v_flex, Icon, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::i18n::{tr, trf};
use crate::query::{ColumnKind, QueryResult};
use crate::spec::format::{full_text, NumberFormat};
use crate::spec::plot::{GroupedBars, SeriesPlot};
use crate::spec::prepare::PlotPoint;
use crate::ui::encoding::{
    Encoding, BANDS_COLUMN, BAND_COLUMN, MAX_CATEGORY_BANDS, MAX_ORDERED_BANDS, SERIES_COLUMN,
};
use crate::ui::geo::{GeoData, GeoPlot, MAX_GEO_POINTS};

/// What the chart tab draws. `Auto` resolves per result set, see
/// [`ChartData::resolve`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChartKind {
    #[default]
    Auto,
    Bar,
    Line,
    Area,
    Scatter,
    Pie,
    Map,
}

impl ChartKind {
    pub fn label(self) -> &'static str {
        tr(match self {
            ChartKind::Auto => "chart.kind.auto",
            ChartKind::Bar => "chart.kind.bar",
            ChartKind::Line => "chart.kind.line",
            ChartKind::Area => "chart.kind.area",
            ChartKind::Scatter => "chart.kind.scatter",
            ChartKind::Pie => "chart.kind.pie",
            ChartKind::Map => "chart.kind.map",
        })
    }
}

/// One pie slice: a band's first-series value, or the fold of the smallest.
#[derive(Debug)]
pub struct PieSlice {
    name: SharedString,
    /// Finite proportional weight passed to GPUI's `f32`-based `PieChart`.
    value: f32,
    /// Original finite `f64` amount for totals, shares, and tooltips.
    amount: f64,
    /// Palette slot; `None` for the folded "other" slice.
    slot: Option<usize>,
}

impl PieSlice {
    #[cfg(test)]
    pub(crate) fn value(&self) -> f32 {
        self.value
    }

    pub(crate) fn name(&self) -> &SharedString {
        &self.name
    }

    pub(crate) fn amount(&self) -> f64 {
        self.amount
    }
}

/// How a pie is drawn beyond its slices. A dashboard knows its panel's size,
/// so it draws a ring — less solid colour than a disc, with room for the
/// total in the middle — and lets its key pick one slice out.
#[derive(Clone, Debug, Default)]
pub(crate) struct PieLook {
    /// The ring's outer radius in pixels; `None` draws the library's disc.
    pub outer_radius: Option<f32>,
    /// The slice the key picked out, by name: it keeps its colour and the
    /// rest fade.
    pub isolated: Option<SharedString>,
}

/// How thick a ring is, as a share of its outer radius.
const RING_INNER: f32 = 0.62;
/// The surface gap between two slices of a ring, in pixels.
const RING_GAP: f32 = 2.;
/// What a slice the key did not pick keeps of its colour.
const UNPICKED_SLICE: f32 = 0.2;

/// A chart is at most a couple of thousand pixels wide, so plotting more
/// points than this cannot show more detail — it only multiplies the
/// primitives the renderer has to push. A wide `PIVOT` over a fortnight of
/// per-minute metrics reaches millions of plotted values, which is enough to
/// wedge the GPU renderer. Dashboards (`spec::prepare`) cap at this too.
pub(crate) const MAX_POINTS: usize = 1_500;
/// The palette holds eight colors; past a dozen lines a chart is unreadable
/// whatever the cost of drawing it.
pub(crate) const MAX_SERIES: usize = 12;
/// Bars are wider than line vertices, and unlike a time axis, adjacent bands
/// cannot be meaningfully merged — so surplus bars are dropped, not averaged.
pub(crate) const MAX_BARS: usize = 200;
/// How many points DuckDB averages a whole time series into when the grid
/// holds only its first rows; the client-side downsampling cap.
const FULL_SERIES_POINTS: usize = MAX_POINTS;
/// The columns `full_series_sql` adds, a point's bucket and its row count; a
/// result column of either name keeps the chart on the loaded rows. Two
/// names, so neither alias shadows the other in `ORDER BY`.
const BUCKET_COLUMN: &str = "__ducklocal_bucket";
const ROWS_COLUMN: &str = "__ducklocal_rows";
/// How many detected columns the "nothing to plot" message lists before
/// summarizing the rest.
const MAX_LISTED_COLUMNS: usize = 5;
/// How many series names go into the chart title before summarizing the rest.
const MAX_TITLE_SERIES: usize = 3;
/// Past this many slices a pie is unreadable; the smallest fold into "other".
const MAX_SLICES: usize = 8;

/// Everything the chart needs, derived from a result set once.
pub struct ChartData {
    label_name: String,
    series_names: Vec<String>,
    is_time_series: bool,
    rows: Vec<Arc<PlotPoint>>,
    /// The first series as pie slices, largest first.
    pie: Vec<Arc<PieSlice>>,
    /// Rows the pie leaves out: a zero, negative or missing value is no slice.
    pie_skipped: usize,
    /// Set when the result has a latitude and a longitude column.
    geo: Option<Arc<GeoData>>,
    /// `name (type)` per column, for the "no numeric column" message. Only
    /// populated when there is nothing to plot.
    detected: Vec<String>,
    /// What was dropped or merged to keep the chart drawable, shown under the
    /// title. A chart that quietly plots something other than the query result
    /// would be worse than a slow one.
    notice: Option<String>,
    /// Drawn from the rows the grid kept, which are not the whole result.
    partial: bool,
    /// How many numeric columns the result has, before `MAX_SERIES`.
    series_total: usize,
    /// For a chart drawn from column picks that split the measure into
    /// series: the measure's name and the split column's. Titles the chart,
    /// and rules a pie out.
    split: Option<(String, String)>,
}

type RawPlotRow = (usize, SharedString, Vec<f64>);

/// Validate every row for an accurate notice, retaining only drawable rows.
pub(crate) fn collect_plot_rows(
    result: &QueryResult,
    value_ixes: &[usize],
    limit: usize,
) -> (Vec<RawPlotRow>, usize) {
    let mut raw = Vec::new();
    let mut total = 0;
    for (ix, row) in result.rows.iter().enumerate() {
        let Some(band) = row.first() else { continue };
        if raw.len() >= limit {
            if value_ixes
                .iter()
                .all(|&col| row.get(col).and_then(|v| parse_number(v)).is_some())
            {
                total += 1;
            }
            continue;
        }
        let values: Option<Vec<f64>> = value_ixes
            .iter()
            .map(|&col| row.get(col).and_then(|v| parse_number(v)))
            .collect();
        if let Some(values) = values {
            raw.push((ix, band.clone().into(), values));
            total += 1;
        }
    }
    (raw, total)
}

impl ChartData {
    pub fn prepare(result: &QueryResult) -> Self {
        let geo = GeoData::detect(result).map(Arc::new);
        let mut value_ixes: Vec<usize> = result
            .columns
            .iter()
            .enumerate()
            .filter_map(|(ix, column)| (column.kind == ColumnKind::Numeric).then_some(ix))
            .collect();

        if value_ixes.is_empty() || result.columns.is_empty() {
            return Self {
                label_name: String::new(),
                series_names: Vec::new(),
                is_time_series: false,
                rows: Vec::new(),
                pie: Vec::new(),
                pie_skipped: 0,
                geo,
                detected: result
                    .columns
                    .iter()
                    .map(|column| format!("{} ({})", column.name, column.duck_type))
                    .collect(),
                notice: None,
                partial: result.truncated,
                series_total: 0,
                split: None,
            };
        }

        let mut notices: Vec<String> = Vec::new();
        if result.truncated {
            notices.push(trf(
                "chart.notice.truncated",
                &[&result.rows.len().to_string()],
            ));
        }
        let series_total = value_ixes.len();
        if series_total > MAX_SERIES {
            value_ixes.truncate(MAX_SERIES);
            notices.push(trf(
                "chart.notice.series_capped",
                &[&MAX_SERIES.to_string(), &series_total.to_string()],
            ));
        }

        // `(source row index, band, one value per series)`.
        let is_time_series = result.columns[0].kind == ColumnKind::Temporal;
        let rows: Vec<Arc<PlotPoint>> = if is_time_series {
            // Collect flat numeric values + source row indices without allocating
            // a Vec<f64> or SharedString per row before downsampling to MAX_POINTS.
            let n_series = value_ixes.len();
            let mut row_indices: Vec<usize> = Vec::with_capacity(result.rows.len());
            let mut flat_vals: Vec<f64> = Vec::with_capacity(result.rows.len() * n_series);
            let mut scratch = vec![0.0f64; n_series];
            for (ix, row) in result.rows.iter().enumerate() {
                if row.is_empty() {
                    continue;
                }
                let mut ok = true;
                for (slot, &col) in scratch.iter_mut().zip(&value_ixes) {
                    match row.get(col).and_then(|v| parse_number(v)) {
                        Some(v) => *slot = v,
                        None => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    row_indices.push(ix);
                    flat_vals.extend_from_slice(&scratch);
                }
            }
            let source_points = row_indices.len();
            if source_points > MAX_POINTS {
                let bucket_size = source_points.div_ceil(MAX_POINTS);
                let mut reduced = Vec::with_capacity(MAX_POINTS);
                let mut start = 0usize;
                while start < source_points {
                    let end = (start + bucket_size).min(source_points);
                    let mut means = vec![0.0f64; n_series];
                    let mut counts = vec![0usize; n_series];
                    for r in start..end {
                        let base = r * n_series;
                        for s in 0..n_series {
                            let value = flat_vals[base + s];
                            if value.is_finite() {
                                counts[s] += 1;
                                let c = counts[s] as f64;
                                let delta = value - means[s];
                                if delta.is_finite() {
                                    means[s] += delta / c;
                                } else {
                                    means[s] = means[s] * ((counts[s] - 1) as f64 / c) + value / c;
                                }
                            }
                        }
                    }
                    let src_ix = row_indices[start];
                    let band: SharedString = result.rows[src_ix][0].clone().into();
                    let label: SharedString = format_value(means[0]).into();
                    reduced.push(Arc::new(PlotPoint {
                        band,
                        label,
                        present: vec![true; n_series],
                        values: means,
                        ix: src_ix,
                    }));
                    start = end;
                }
                let per_point = source_points.div_ceil(reduced.len().max(1));
                notices.push(trf(
                    "chart.notice.downsampled",
                    &[
                        &source_points.to_string(),
                        &reduced.len().to_string(),
                        &per_point.to_string(),
                    ],
                ));
                reduced
            } else {
                row_indices
                    .into_iter()
                    .enumerate()
                    .map(|(k, src_ix)| {
                        let values = flat_vals[k * n_series..(k + 1) * n_series].to_vec();
                        let label: SharedString = format_value(values[0]).into();
                        Arc::new(PlotPoint {
                            band: result.rows[src_ix][0].clone().into(),
                            label,
                            present: vec![true; n_series],
                            values,
                            ix: src_ix,
                        })
                    })
                    .collect()
            }
        } else {
            let (raw, source_bars) = collect_plot_rows(result, &value_ixes, MAX_BARS);
            if source_bars > MAX_BARS {
                notices.push(trf(
                    "chart.notice.bars_capped",
                    &[&MAX_BARS.to_string(), &source_bars.to_string()],
                ));
            }
            raw.into_iter()
                .map(|(ix, band, values)| {
                    Arc::new(PlotPoint {
                        band,
                        label: format_value(values[0]).into(),
                        present: vec![true; values.len()],
                        values,
                        ix,
                    })
                })
                .collect()
        };
        let (pie, pie_skipped) = if is_time_series {
            // Pie is disallowed on time-series charts (`available_kinds`).
            (Vec::new(), 0)
        } else {
            pie_slices(&rows)
        };

        Self {
            label_name: result.columns[0].name.clone(),
            series_names: value_ixes
                .iter()
                .map(|&ix| result.columns[ix].name.clone())
                .collect(),
            is_time_series,
            rows,
            pie,
            pie_skipped,
            geo,
            detected: Vec::new(),
            notice: crate::i18n::join_all(&notices),
            partial: result.truncated,
            series_total,
            split: None,
        }
    }

    /// The chart `encoding` picks, from `grouped` — DuckDB's answer to
    /// `Encoding::sql` — drawn as `kind` the way a dashboard plot of those
    /// columns is. `Err` says why it cannot be drawn.
    pub fn from_encoded(
        encoding: &Encoding,
        grouped: &QueryResult,
        kind: ChartKind,
    ) -> Result<Self, String> {
        let columns = &grouped.columns;
        let temporal = encoding.x_is_temporal(columns);
        let ordered = encoding.x_is_ordered(columns);
        let split = encoding.series.is_some();
        let dash_kind = crate::ui::encoding::dash_kind(kind, temporal, split);
        let at = |name: &str| columns.iter().position(|c| c.name == name);
        let first_count = |name: &str| {
            at(name)
                .and_then(|ix| grouped.rows.first()?.get(ix)?.parse::<usize>().ok())
                .unwrap_or(0)
        };
        let (bands, series) = (first_count(BANDS_COLUMN), first_count(SERIES_COLUMN));

        // DuckDB sends what any kind can draw; bars draw fewer bands, and
        // trimming them here keeps the count below the whole result's.
        let kept = match (dash_kind, ordered) {
            ("bar", _) => MAX_BARS,
            (_, true) => MAX_ORDERED_BANDS,
            (_, false) => MAX_CATEGORY_BANDS,
        };
        let trimmed;
        let grouped = match at(BAND_COLUMN) {
            Some(ix) if bands > kept => {
                trimmed = QueryResult {
                    columns: grouped.columns.clone(),
                    rows: grouped
                        .rows
                        .iter()
                        .filter(|row| {
                            row.get(ix)
                                .and_then(|band| band.parse::<usize>().ok())
                                .is_some_and(|band| band <= kept)
                        })
                        .cloned()
                        .collect(),
                    elapsed_ms: grouped.elapsed_ms,
                    truncated: false,
                };
                &trimmed
            }
            _ => grouped,
        };
        let prepared = crate::spec::prepare::prepare(
            &encoding.plot(dash_kind),
            Some(&Ok::<&QueryResult, String>(grouped)),
        );
        if let Some(failure) = prepared.failure {
            return Err(failure);
        }

        let mut notices = vec![tr("chart.notice.grouped").to_string()];
        if bands > kept {
            let key = if ordered {
                "chart.notice.bands_first"
            } else {
                "chart.notice.bands_largest"
            };
            notices.push(trf(key, &[&kept.to_string(), &bands.to_string()]));
        }
        if series > MAX_SERIES {
            notices.push(trf(
                "chart.notice.split_capped",
                &[&MAX_SERIES.to_string(), &series.to_string()],
            ));
        }
        notices.extend(prepared.notice);
        Ok(Self {
            label_name: prepared.label_name,
            series_total: prepared.series_names.len(),
            series_names: prepared.series_names,
            is_time_series: prepared.time_axis,
            rows: prepared.points,
            // A pie's skipped rows are in `prepared.notice` already.
            pie: prepared.pie,
            pie_skipped: 0,
            geo: None,
            detected: Vec::new(),
            notice: crate::i18n::join_all(&notices),
            partial: false,
            split: encoding
                .series
                .clone()
                .map(|series| (encoding.value_name(), series)),
        })
    }

    /// For a time series the grid holds only the start of: SQL that averages
    /// the whole result, read from `relation`, into at most
    /// `FULL_SERIES_POINTS` points in time order — the client's downsampling,
    /// done by DuckDB over every row. Rows that share a time are totalled
    /// first and the times bucketed after, so a time is never split across
    /// two points: 90 days of 300,000 rows draw 90 daily averages, not 1,500
    /// slices of them. The last column counts each point's rows. `None` when
    /// the loaded rows are the result, or when a repeated column name would
    /// leave a reference ambiguous.
    pub fn full_series_sql(&self, relation: &str) -> Option<String> {
        if !self.partial || !self.is_time_series {
            return None;
        }
        let mut names: Vec<&str> = Vec::with_capacity(self.series_names.len() + 2);
        names.push(&self.label_name);
        names.extend(self.series_names.iter().map(String::as_str));
        names.extend([BUCKET_COLUMN, ROWS_COLUMN]);
        let unique: HashSet<&str> = names.iter().copied().collect();
        if unique.len() != names.len() {
            return None;
        }
        let x = crate::overview::quote(&self.label_name);
        let series: Vec<String> = self
            .series_names
            .iter()
            .map(|name| crate::overview::quote(name))
            .collect();
        let bucket = crate::overview::quote(BUCKET_COLUMN);
        let rows = crate::overview::quote(ROWS_COLUMN);
        // Each series keeps its name: a time's total, then a point's mean.
        let totals: Vec<String> = series
            .iter()
            .map(|name| format!("sum({name})::DOUBLE AS {name}"))
            .collect();
        let averages: Vec<String> = series
            .iter()
            .map(|name| format!("(sum({name}) / sum({rows}))::DOUBLE AS {name}"))
            .collect();
        let present: Vec<String> = std::iter::once(&x)
            .chain(&series)
            .map(|name| format!("{name} IS NOT NULL"))
            .collect();
        Some(format!(
            "WITH per_x AS (\n\
             SELECT {x}, {totals}, count(*) AS {rows}\n\
             FROM {relation}\n\
             WHERE {present}\n\
             GROUP BY {x}\n\
             ), bucketed AS (\n\
             SELECT *, ntile({FULL_SERIES_POINTS}) OVER (ORDER BY {x}) AS {bucket}\n\
             FROM per_x\n\
             )\n\
             SELECT min({x}) AS {x}, {averages}, sum({rows}) AS {rows}\n\
             FROM bucketed\n\
             GROUP BY {bucket}\n\
             ORDER BY {bucket}",
            totals = totals.join(", "),
            averages = averages.join(", "),
            present = present.join(" AND "),
        ))
    }

    /// This chart redrawn from `buckets`, the answer to `full_series_sql`:
    /// every row of the result, not just the loaded ones.
    pub fn with_full_series(&self, mut buckets: QueryResult) -> Self {
        buckets.columns.pop();
        let total: u64 = buckets
            .rows
            .iter_mut()
            .filter_map(|row| row.pop())
            .filter_map(|count| count.parse::<u64>().ok())
            .sum();
        let mut data = Self::prepare(&buckets);
        let points = data.rows.len();
        let mut notices = Vec::new();
        if self.series_total > self.series_names.len() {
            notices.push(trf(
                "chart.notice.series_capped",
                &[&MAX_SERIES.to_string(), &self.series_total.to_string()],
            ));
        }
        if points > 0 {
            notices.push(trf(
                "chart.notice.full_series",
                &[
                    &total.to_string(),
                    &points.to_string(),
                    &(total as usize).div_ceil(points).to_string(),
                ],
            ));
        }
        data.notice = crate::i18n::join_all(&notices);
        data.series_total = self.series_total;
        data.geo = self.geo.clone();
        data
    }

    /// Whether there is anything to chart at all; the kind picker is hidden
    /// otherwise.
    pub fn is_plottable(&self) -> bool {
        !self.series_names.is_empty()
    }

    /// The kinds this result can be drawn as, `Auto` first.
    pub fn available_kinds(&self) -> Vec<ChartKind> {
        let mut kinds = Vec::from([
            ChartKind::Auto,
            ChartKind::Bar,
            ChartKind::Line,
            ChartKind::Area,
            ChartKind::Scatter,
        ]);
        if !self.is_time_series && self.split.is_none() {
            kinds.push(ChartKind::Pie);
        }
        if self.geo.is_some() {
            kinds.push(ChartKind::Map);
        }
        kinds
    }

    /// The concrete kind `kind` draws for this result: `Auto` picks the map
    /// when there are coordinates, an area chart over time, bars otherwise;
    /// a kind this result cannot draw (a map without coordinates, kept from a
    /// previous result) falls back to `Auto`'s pick.
    pub fn resolve(&self, kind: ChartKind) -> ChartKind {
        if kind != ChartKind::Auto && self.available_kinds().contains(&kind) {
            return kind;
        }
        if self.geo.is_some() {
            ChartKind::Map
        } else if self.is_time_series {
            ChartKind::Area
        } else {
            ChartKind::Bar
        }
    }

    #[cfg(test)]
    pub fn series_count_for_probe(&self) -> usize {
        self.series_names.len()
    }

    /// What `RenderOnce::render` hands to the chart each frame.
    #[cfg(test)]
    pub fn clone_rows_for_probe(&self) -> Vec<Arc<PlotPoint>> {
        self.rows.clone()
    }
}

/// The first series as pie slices, largest first, the smallest folded into
/// "other" past `MAX_SLICES`; plus how many rows had no finite positive value.
pub(crate) fn pie_slices(rows: &[Arc<PlotPoint>]) -> (Vec<Arc<PieSlice>>, usize) {
    let mut positive: Vec<(usize, f64)> = rows
        .iter()
        .enumerate()
        .filter_map(|(ix, r)| {
            let v = *r.values.first()?;
            (v.is_finite() && v > 0.).then_some((ix, v))
        })
        .collect();
    let skipped = rows.len() - positive.len();
    if positive.is_empty() {
        return (Vec::new(), skipped);
    }
    let cmp = |a: &(usize, f64), b: &(usize, f64)| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0));
    let folded = positive.len() > MAX_SLICES;
    let kept = if folded {
        let k = MAX_SLICES - 1;
        positive.select_nth_unstable_by(k, cmp);
        positive[..k].sort_unstable_by(cmp);
        k
    } else {
        positive.sort_unstable_by(cmp);
        positive.len()
    };
    let largest = positive[0].1;
    let rest_ratio: f64 = positive[kept..].iter().map(|(_, v)| v / largest).sum();
    let raw_rest = rest_ratio * largest;
    let rest = if raw_rest.is_finite() {
        raw_rest
    } else {
        f64::MAX
    };
    let total_f64: f64 =
        positive[..kept].iter().map(|(_, v)| *v).sum::<f64>() + if folded { raw_rest } else { 0. };
    // Keep exact f32 values when all kept slices fit without overflow or
    // underflow to 0.0_f32; otherwise scale proportionally against `largest`.
    let min_kept = positive[kept - 1].1;
    let fits_f32 = total_f64.is_finite()
        && total_f64 <= f32::MAX as f64 * 0.5
        && min_kept >= f32::MIN_POSITIVE as f64
        && (!folded || rest >= f32::MIN_POSITIVE as f64);
    let to_f32 = |v: f64| -> f32 {
        let scaled = if fits_f32 {
            v as f32
        } else {
            ((v / largest) * 1e6) as f32
        };
        if scaled > 0.0 && scaled.is_finite() {
            scaled
        } else {
            f32::MIN_POSITIVE
        }
    };
    let mut slices: Vec<Arc<PieSlice>> = positive[..kept]
        .iter()
        .enumerate()
        .map(|(slot, &(ix, amount))| {
            Arc::new(PieSlice {
                name: rows[ix].band.clone(),
                value: to_f32(amount),
                amount,
                slot: Some(slot),
            })
        })
        .collect();
    if folded {
        let rest_f32 = if fits_f32 {
            rest as f32
        } else {
            ((rest_ratio * 1e6) as f32).max(f32::MIN_POSITIVE)
        };
        slices.push(Arc::new(PieSlice {
            name: tr("chart.map.other").into(),
            value: rest_f32,
            amount: rest,
            slot: None,
        }));
    }
    (slices, skipped)
}

/// Merge consecutive points into at most `max_points` buckets, averaging each
/// series within a bucket. All series share the x axis, so they must share
/// bucket boundaries; the bucket keeps the first point's band and source index.
/// Non-finite values are skipped rather than poisoning their bucket, and a
/// running mean avoids sum overflow on huge finite values.
#[cfg(test)]
fn bucket_average(
    rows: Vec<(usize, SharedString, Vec<f64>)>,
    max_points: usize,
) -> Vec<(usize, SharedString, Vec<f64>)> {
    if rows.len() <= max_points || max_points == 0 {
        return rows;
    }
    let bucket_size = rows.len().div_ceil(max_points);
    rows.chunks(bucket_size)
        .map(|bucket| {
            let (ix, band, first) = &bucket[0];
            let mut means = vec![0.0; first.len()];
            let mut counts = vec![0usize; first.len()];
            for (_, _, values) in bucket {
                for ((mean, count), &value) in means.iter_mut().zip(&mut counts).zip(values) {
                    if value.is_finite() {
                        *count += 1;
                        let delta = value - *mean;
                        if delta.is_finite() {
                            *mean += delta / (*count as f64);
                        } else {
                            *mean = *mean * ((*count - 1) as f64 / *count as f64)
                                + value / (*count as f64);
                        }
                    }
                }
            }
            (*ix, band.clone(), means)
        })
        .collect()
}

/// Parse a rendered cell back to a finite number, tolerating thousands
/// separators. Avoids allocating unless the cell actually contains one.
pub(crate) fn parse_number(cell: &str) -> Option<f64> {
    let value: f64 = if cell.contains(',') {
        cell.replace(',', "").parse().ok()?
    } else {
        cell.parse().ok()?
    };
    value.is_finite().then_some(value)
}

#[derive(IntoElement)]
pub struct ChartPanel {
    data: Rc<ChartData>,
    kind: ChartKind,
}

impl ChartPanel {
    /// `kind` is what the user picked; the panel draws `data.resolve(kind)`.
    pub fn new(data: Rc<ChartData>, kind: ChartKind) -> Self {
        Self { data, kind }
    }
}

impl RenderOnce for ChartPanel {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let data = &self.data;

        if data.series_names.is_empty() {
            let detected = if data.detected.len() > MAX_LISTED_COLUMNS {
                trf(
                    "chart.empty.detected_more",
                    &[
                        &data.detected[..MAX_LISTED_COLUMNS].join(crate::i18n::sep()),
                        &data.detected.len().to_string(),
                    ],
                )
            } else {
                data.detected.join(crate::i18n::sep())
            };
            return empty_chart_state(
                tr("chart.empty.no_numeric"),
                &[
                    trf("chart.empty.detected_columns", &[&detected]),
                    tr("chart.empty.hint").to_string(),
                ],
                cx,
            );
        }

        let kind = data.resolve(self.kind);
        if kind == ChartKind::Map {
            if let Some(geo) = data.geo.clone() {
                return render_map(geo, cx);
            }
        }

        if data.rows.is_empty() {
            return empty_chart_state(tr("chart.empty.no_rows"), &[], cx);
        }
        if kind == ChartKind::Pie {
            return render_pie(data, cx);
        }

        let palette = crate::ui::palette::series(cx);
        let row_count = data.rows.len();
        // Cloning the `Rc`s hands the chart its own `Vec` without copying any
        // row data.
        let rows = data.rows.clone();

        let chart = match kind {
            ChartKind::Line => SeriesPlot::lines_of("results-chart-line", rows, &data.series_names)
                .into_any_element(),
            ChartKind::Scatter => {
                SeriesPlot::scatter_of("results-chart-scatter", rows, &data.series_names)
                    .into_any_element()
            }
            ChartKind::Area => {
                // One area series per numeric column; ~10 x labels on dense data.
                // `.id` enables the built-in hover tooltip (crosshair + per-series rows).
                let tick_margin = (row_count / 10).max(1);
                let mut chart = AreaChart::new(rows)
                    .x(|d: &Arc<PlotPoint>| d.band.clone())
                    .id("results-chart");
                for (series_ix, series_name) in data.series_names.iter().enumerate() {
                    let color = palette[series_ix % palette.len()];
                    chart = chart
                        .y(move |d: &Arc<PlotPoint>| d.values[series_ix])
                        .stroke(color)
                        .fill(linear_gradient(
                            0.,
                            linear_color_stop(color.opacity(0.4), 1.),
                            linear_color_stop(color.opacity(0.05), 0.),
                        ))
                        .name(series_name.clone());
                }
                chart.tick_margin(tick_margin).into_any_element()
            }
            // One series or several, bars colour by series and keep every
            // category's label; see `GroupedBars`.
            _ => GroupedBars::of("results-chart-bars", rows, &data.series_names)
                .time_axis(data.is_time_series)
                .into_any_element(),
        };

        let label_name = data.label_name.clone();
        let notice = data.notice.clone();
        let series_title = if data.series_names.len() > MAX_TITLE_SERIES {
            trf(
                "chart.title.series_more",
                &[
                    &data.series_names[..MAX_TITLE_SERIES].join(", "),
                    &data.series_names.len().to_string(),
                ],
            )
        } else {
            data.series_names.join(", ")
        };
        // Several series need a key; one series is named in the title.
        let legend = (data.series_names.len() > 1
            && matches!(
                kind,
                ChartKind::Line | ChartKind::Scatter | ChartKind::Area | ChartKind::Bar
            ))
        .then(|| {
            data.series_names
                .iter()
                .enumerate()
                .map(|(ix, name)| {
                    (
                        palette[ix % palette.len()],
                        SharedString::from(name.clone()),
                    )
                })
                .collect::<Vec<_>>()
        });
        // Split series are values, not measures: the title names the measure.
        let title = match &data.split {
            Some((measure, split)) => trf("chart.title.split", &[measure, &label_name, split]),
            None => trf("chart.title.by", &[&series_title, &label_name]),
        };
        chart_frame(
            title,
            trf("chart.title.point_count", &[&row_count.to_string()]),
            notice,
            legend.unwrap_or_default(),
            chart,
            cx,
        )
    }
}

/// The layout every kind shares: a title with a muted count beside it, an
/// optional notice and legend under it, and the chart filling the rest.
fn chart_frame(
    title: String,
    count: String,
    notice: Option<String>,
    legend: Vec<(Hsla, SharedString)>,
    chart: AnyElement,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    v_flex()
        .size_full()
        .p_4()
        .gap_2()
        .child(
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .gap_2()
                        .items_baseline()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title),
                        )
                        .child(div().text_sm().text_color(muted).child(count)),
                )
                .when_some(notice, |this, notice| {
                    this.child(div().text_xs().text_color(muted).child(notice))
                })
                .when(!legend.is_empty(), |this| {
                    this.child(legend_row(legend, cx))
                }),
        )
        .child(div().flex_1().min_h_0().child(chart))
        .into_any_element()
}

/// What a map says under its title: capping, dropped rows, the color
/// column; and its legend. Shared with dashboards.
pub(crate) fn map_notes(geo: &GeoData, cx: &App) -> (Option<String>, Vec<(Hsla, SharedString)>) {
    let mut notices = Vec::new();
    if let Some(total) = geo.capped_from {
        notices.push(trf(
            "chart.map.notice.capped",
            &[&MAX_GEO_POINTS.to_string(), &total.to_string()],
        ));
    }
    if geo.dropped > 0 {
        notices.push(trf("chart.map.notice.dropped", &[&geo.dropped.to_string()]));
    }
    if geo.outside > 0 {
        notices.push(trf("chart.map.notice.outside", &[&geo.outside.to_string()]));
    }
    if let Some(name) = &geo.category_name {
        notices.push(trf("chart.map.colored_by", &[name]));
    }
    if let Some(name) = &geo.size_name {
        notices.push(trf("chart.map.sized_by", &[name]));
    }
    if geo.size_missing > 0 {
        notices.push(trf(
            "chart.map.notice.unsized",
            &[&geo.size_missing.to_string()],
        ));
    }
    let legend = geo
        .categories
        .iter()
        .enumerate()
        .map(|(slot, name)| (geo.category_color(slot, cx), name.clone()))
        .collect();
    (crate::i18n::join_all(&notices), legend)
}

fn render_map(geo: Arc<GeoData>, cx: &App) -> AnyElement {
    let (notice, legend) = map_notes(&geo, cx);
    chart_frame(
        trf("chart.map.title", &[&geo.lat_name, &geo.lng_name]),
        trf("chart.title.point_count", &[&geo.point_count().to_string()]),
        notice,
        legend,
        GeoPlot::new("results-chart-map", geo).into_any_element(),
        cx,
    )
}

/// A key of colored dots and names, wrapping as wide as it is given.
pub(crate) fn legend_row(legend: Vec<(Hsla, SharedString)>, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    h_flex()
        .flex_wrap()
        .gap_x_3()
        .gap_y_1()
        .children(legend.into_iter().map(|(color, name)| {
            h_flex()
                .gap_1()
                .items_center()
                .child(div().size_2().rounded_full().bg(color))
                .child(div().text_xs().text_color(muted).child(name))
        }))
        .into_any_element()
}

/// A key whose entries can be clicked: `(colour, label, key)` each, the
/// entry whose key is `picked` in full ink and the rest faded while one is.
/// A click hands `on_pick` the entry's key; the caller decides what a second
/// click on the same entry means.
pub(crate) fn picking_legend_row(
    id: impl Into<ElementId>,
    legend: Vec<(Hsla, SharedString, SharedString)>,
    picked: Option<&SharedString>,
    on_pick: impl Fn(SharedString, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let ink = cx.theme().foreground;
    let hover = cx.theme().muted;
    let on_pick = Rc::new(on_pick);
    let id = id.into();
    h_flex()
        .id(id.clone())
        .flex_wrap()
        .gap_x_1()
        .gap_y_1()
        .children(
            legend
                .into_iter()
                .enumerate()
                .map(|(ix, (color, label, key))| {
                    let is_picked = picked == Some(&key);
                    let faded = picked.is_some() && !is_picked;
                    let on_pick = on_pick.clone();
                    h_flex()
                        .id(ix)
                        .gap_1()
                        .items_center()
                        .px_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .when(faded, |this| this.opacity(0.45))
                        .child(div().size_2().rounded_full().bg(color))
                        .child(
                            div()
                                .text_xs()
                                .text_color(if is_picked { ink } else { muted })
                                .when(is_picked, |this| this.font_weight(FontWeight::MEDIUM))
                                .child(label),
                        )
                        .on_click(move |_, window, cx| on_pick(key.clone(), window, cx))
                }),
        )
        .into_any_element()
}

/// A pie over `slices` and its legend (each slice with its share), shared by
/// the results panel and dashboards so both color and fold slices alike.
/// Also returns the total the shares are of. A slice's tooltip reads its
/// value in `format`; `look` makes it a ring and picks a slice out.
pub(crate) fn pie_parts(
    slices: &[Arc<PieSlice>],
    series: SharedString,
    format: Option<NumberFormat>,
    look: PieLook,
    id: impl Into<ElementId>,
    cx: &App,
) -> (AnyElement, Vec<(Hsla, SharedString)>, f64) {
    let palette = crate::ui::palette::series(cx);
    let muted = cx.theme().muted_foreground;
    // Past the palette, slices reuse its colors at lower strength so
    // neighbours still differ.
    let color = move |slice: &PieSlice| match slice.slot {
        Some(slot) if slot < palette.len() => palette[slot],
        Some(slot) => palette[slot % palette.len()].opacity(0.55),
        None => muted.opacity(0.6),
    };
    let isolated = look.isolated.clone();
    // A slice keeps its colour wherever it shows; the key's pick only fades
    // the others, so nothing is repainted.
    let fill = move |slice: &PieSlice| match &isolated {
        Some(name) if *name != slice.name => color(slice).opacity(UNPICKED_SLICE),
        _ => color(slice),
    };
    let total: f64 = slices.iter().map(|s| s.amount()).sum();
    let weight_total: f64 = slices.iter().map(|s| s.value as f64).sum();
    let legend = slices
        .iter()
        .map(|s| {
            let share = if total.is_finite() && total > 0. {
                s.amount() / total * 100.
            } else if weight_total.is_finite() && weight_total > 0. {
                s.value as f64 / weight_total * 100.
            } else {
                0.
            };
            // A real slice too thin for one decimal is not nothing.
            let share = if share > 0. && share < 0.05 {
                "<0.1%".to_string()
            } else {
                format!("{share:.1}%")
            };
            (
                color(s),
                SharedString::from(format!("{} ({share})", s.name)),
            )
        })
        .collect();
    let mut chart = PieChart::new(slices.to_vec())
        .value(|s: &Arc<PieSlice>| s.value)
        .color(move |s: &Arc<PieSlice>| fill(s))
        .pad_angle(0.01);
    if let Some(outer) = look.outer_radius.filter(|outer| *outer > 0.) {
        chart = chart
            .outer_radius(outer)
            .inner_radius(outer * RING_INNER)
            // The same gap at the ring's middle whatever its size.
            .pad_angle(RING_GAP / (outer * (1. + RING_INNER) / 2.));
    }
    let chart = chart
        .tooltip_name(|s: &Arc<PieSlice>| s.name.clone())
        .tooltip_value(move |slice: &Arc<PieSlice>, _: f32, share: f32| {
            format!("{} ({share:.1}%)", full_text(format, slice.amount())).into()
        })
        .name(series)
        .id(id)
        .into_any_element();
    (chart, legend, total)
}

fn render_pie(data: &ChartData, cx: &App) -> AnyElement {
    if data.pie.is_empty() {
        return empty_chart_state(tr("chart.pie.no_positive"), &[], cx);
    }
    let series = data.series_names[0].clone();
    let (chart, legend, total) = pie_parts(
        &data.pie,
        series.clone().into(),
        None,
        PieLook::default(),
        "results-chart-pie",
        cx,
    );
    let notice = (data.pie_skipped > 0)
        .then(|| trf("chart.pie.notice.skipped", &[&data.pie_skipped.to_string()]));
    let notice = match (data.notice.clone(), notice) {
        (Some(a), Some(b)) => Some(crate::i18n::join(&a, &b)),
        (a, b) => a.or(b),
    };
    chart_frame(
        trf("chart.pie.title", &[&series, &data.label_name]),
        trf("chart.pie.total", &[&format_value(total)]),
        notice,
        legend,
        chart,
        cx,
    )
}

/// Shared empty-state layout: a medium-weight message over muted hints.
fn empty_chart_state(message: &str, hints: &[String], cx: &App) -> AnyElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .p_4()
        .gap_2()
        .child(
            Icon::new(gpui_kit::assets::IconName::ChartPie)
                .large()
                .text_color(cx.theme().muted_foreground.alpha(0.5)),
        )
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .text_center()
                .child(message.to_string()),
        )
        .children(hints.iter().map(|hint| {
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .text_center()
                .child(hint.clone())
                .into_any_element()
        }))
        .into_any_element()
}

/// An axis's tick labels, in one unit: the largest tick picks K or M for
/// all of them, so an axis reads `14K 12K 10K 8K`, not `14K 12K 10K 8000`.
pub(crate) fn format_ticks(ticks: &[f64]) -> Vec<String> {
    let largest = ticks
        .iter()
        .filter(|t| t.is_finite())
        .fold(0f64, |most, t| most.max(t.abs()));
    let (divisor, suffix) = if largest >= 1_000_000.0 {
        (1_000_000.0, "M")
    } else if largest >= 10_000.0 {
        (1_000.0, "K")
    } else {
        return ticks.iter().map(|t| format_value(*t)).collect();
    };
    ticks
        .iter()
        .map(|t| {
            if !t.is_finite() {
                return "—".to_string();
            }
            let scaled = t / divisor;
            if scaled == 0. {
                "0".to_string()
            } else if scaled == scaled.trunc() {
                format!("{scaled:.0}{suffix}")
            } else {
                format!("{scaled:.1}{suffix}")
            }
        })
        .collect()
}

pub(crate) fn format_value(value: f64) -> String {
    if !value.is_finite() {
        return "—".to_string();
    }
    if value.abs() >= 1_000_000.0 {
        format!("{:.1}M", value / 1_000_000.0)
    } else if value.abs() >= 10_000.0 {
        format!("{:.0}K", value / 1_000.0)
    } else if value == value.trunc() {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

#[cfg(test)]
mod tests {
    // Deliberately not `use super::*`: that pulls in `gpui_kit::*`, whose
    // `test` macro shadows the built-in `#[test]`.
    use super::{
        format_ticks, parse_number, ChartData, ChartKind, MAX_BARS, MAX_SERIES, MAX_SLICES,
    };
    use crate::query::{ColumnKind, ColumnMeta, QueryResult};
    use crate::ui::encoding::{Aggregate, Encoding};

    #[test]
    fn an_axis_speaks_one_unit() {
        assert_eq!(
            format_ticks(&[0., 2000., 4000., 8000., 10000., 12000.]),
            ["0", "2K", "4K", "8K", "10K", "12K"]
        );
        assert_eq!(format_ticks(&[0., 2500., 12500.]), ["0", "2.5K", "12.5K"]);
        assert_eq!(
            format_ticks(&[0., 500000., 1500000.]),
            ["0", "0.5M", "1.5M"]
        );
        // Below ten thousand, plain numbers, as before.
        assert_eq!(format_ticks(&[0., 2.5, 8000.]), ["0", "2.5", "8000"]);
    }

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
        }
    }

    #[test]
    fn temporal_first_column_becomes_a_time_series() {
        let data = ChartData::prepare(&result(
            Vec::from([
                column("d", ColumnKind::Temporal),
                column("amount", ColumnKind::Numeric),
                column("qty", ColumnKind::Numeric),
            ]),
            Vec::from([
                Vec::from(["2026-09-09", "1.5", "2"]),
                Vec::from(["2026-09-10", "2.5", "3"]),
            ]),
        ));
        assert!(data.is_time_series);
        assert_eq!(data.series_names, ["amount", "qty"]);
        assert_eq!(data.label_name, "d");
        assert_eq!(data.rows.len(), 2);
        assert_eq!(data.rows[0].values, [1.5, 2.0]);
        assert_eq!(data.rows[1].band, "2026-09-10");
    }

    #[test]
    fn text_first_column_becomes_a_bar_chart() {
        let data = ChartData::prepare(&result(
            Vec::from([
                column("city", ColumnKind::Text),
                column("total", ColumnKind::Numeric),
            ]),
            Vec::from([Vec::from(["北京", "1884201.4"])]),
        ));
        assert!(!data.is_time_series);
        assert_eq!(data.rows.len(), 1);
        // Bar labels are rendered once, at prepare time.
        assert_eq!(data.rows[0].label, "1.9M");
    }

    #[test]
    fn thousands_separators_still_parse() {
        assert_eq!(parse_number("1,884,201.40"), Some(1_884_201.40));
        assert_eq!(parse_number("42"), Some(42.0));
        assert_eq!(parse_number("NULL"), None);
    }

    #[test]
    fn without_a_numeric_column_there_is_nothing_to_plot() {
        let data = ChartData::prepare(&result(
            Vec::from([
                column("city", ColumnKind::Text),
                column("note", ColumnKind::Text),
            ]),
            Vec::from([Vec::from(["北京", "x"])]),
        ));
        assert!(data.series_names.is_empty());
        assert!(data.rows.is_empty());
        // The panel lists the columns it did find.
        assert_eq!(data.detected, ["city (Text)", "note (Text)"]);
    }

    #[test]
    fn dense_time_series_is_downsampled_and_says_so() {
        let rows: Vec<Vec<String>> = (0..20_160)
            .map(|m| {
                Vec::from([
                    format!("2026-08-19 {:02}:{:02}", m / 60 % 24, m % 60),
                    "10".into(),
                ])
            })
            .collect();
        let data = ChartData::prepare(&QueryResult {
            columns: Vec::from([
                column("ts", ColumnKind::Temporal),
                column("cpu", ColumnKind::Numeric),
            ]),
            rows,
            elapsed_ms: 0,
            truncated: false,
        });
        assert!(data.rows.len() <= super::MAX_POINTS);
        assert!(!data.rows.is_empty());
        // Averaging a constant series leaves the value untouched.
        assert!(data.rows.iter().all(|r| r.values[0] == 10.0));
        assert!(
            data.notice
                .as_deref()
                .unwrap_or_default()
                .contains("降采样"),
            "a downsampled chart must say so, got {:?}",
            data.notice
        );
    }

    #[test]
    fn bucket_average_means_each_series_over_its_bucket() {
        // Two series, four points, two buckets: means are (1,3)/2 and (5,7)/2.
        let rows = Vec::from([
            (0usize, "a".into(), Vec::from([1.0, 10.0])),
            (1, "b".into(), Vec::from([3.0, 30.0])),
            (2, "c".into(), Vec::from([5.0, 50.0])),
            (3, "d".into(), Vec::from([7.0, 70.0])),
        ]);
        let out = super::bucket_average(rows, 2);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].2, [2.0, 20.0]);
        assert_eq!(out[1].2, [6.0, 60.0]);
        // Each bucket keeps its first point's band and source index.
        assert_eq!(out[0].1, "a");
        assert_eq!(out[1].0, 2);
    }

    #[test]
    fn a_point_per_row_is_left_alone() {
        let rows = Vec::from([(0usize, "a".into(), Vec::from([1.0]))]);
        assert_eq!(super::bucket_average(rows, 1_500).len(), 1);
    }

    #[test]
    fn too_many_series_are_capped_and_reported() {
        let mut columns = Vec::from([column("ts", ColumnKind::Temporal)]);
        let mut row = Vec::from([String::from("2026-08-19 04:00:00")]);
        for ix in 0..100 {
            columns.push(column(&format!("node-{ix}"), ColumnKind::Numeric));
            row.push(String::from("1"));
        }
        let data = ChartData::prepare(&QueryResult {
            columns,
            rows: Vec::from([row]),
            elapsed_ms: 0,
            truncated: false,
        });
        assert_eq!(data.series_names.len(), super::MAX_SERIES);
        assert_eq!(data.rows[0].values.len(), super::MAX_SERIES);
        let notice = data.notice.as_deref().unwrap_or_default();
        assert!(notice.contains("100"), "got {notice:?}");
    }

    #[test]
    fn too_many_bars_are_truncated_not_averaged() {
        // Adjacent categories carry no order, so merging them would invent
        // bands that were never in the result.
        let rows: Vec<Vec<String>> = (0..5_000)
            .map(|ix| Vec::from([format!("city-{ix}"), format!("{ix}")]))
            .collect();
        let data = ChartData::prepare(&QueryResult {
            columns: Vec::from([
                column("city", ColumnKind::Text),
                column("total", ColumnKind::Numeric),
            ]),
            rows,
            elapsed_ms: 0,
            truncated: false,
        });
        assert_eq!(data.rows.len(), super::MAX_BARS);
        assert_eq!(data.rows[0].band, "city-0");
        // Truncated, so every band is still a real one from the result.
        assert_eq!(data.rows[super::MAX_BARS - 1].band, "city-199");
        assert!(data.notice.is_some());
    }

    #[test]
    fn capped_rows_count_only_valid_values_and_keep_source_indices() {
        let result = QueryResult {
            columns: vec![],
            rows: vec![
                vec!["missing".into()],
                vec!["null".into(), "NULL".into()],
                vec!["first".into(), "1".into()],
                vec!["invalid".into(), "text".into()],
                vec!["second".into(), "2".into()],
                vec!["infinite".into(), "inf".into()],
                vec!["nan".into(), "NaN".into()],
            ],
            elapsed_ms: 0,
            truncated: false,
        };
        let (rows, count) = super::collect_plot_rows(&result, &[1], 1);
        // Non-finite numbers (`inf`, `NaN`) are rejected alongside NULL/text.
        assert_eq!(count, 2);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, 2);
        assert_eq!(rows[0].1, "first");
        assert_eq!(rows[0].2, vec![1.]);
    }

    #[test]
    fn non_finite_numbers_are_rejected_and_guarded() {
        assert_eq!(parse_number("NaN"), None);
        assert_eq!(parse_number("nan"), None);
        assert_eq!(parse_number("inf"), None);
        assert_eq!(parse_number("-inf"), None);
        assert_eq!(parse_number("Infinity"), None);
        assert_eq!(parse_number("-Infinity"), None);
        assert_eq!(super::format_value(f64::NAN), "—");
        assert_eq!(super::format_value(f64::INFINITY), "—");
        assert_eq!(format_ticks(&[0., f64::NAN, 10_000.]), ["0", "—", "10K"]);

        // bucket_average skips NaN/Inf instead of poisoning the bucket.
        let averaged = super::bucket_average(
            vec![
                (0, "a".into(), vec![1.0, 1e308]),
                (1, "b".into(), vec![f64::NAN, 1e308]),
                (2, "c".into(), vec![3.0, f64::INFINITY]),
                (3, "d".into(), vec![f64::NEG_INFINITY, 1e308]),
            ],
            2,
        );
        assert_eq!(averaged.len(), 2);
        assert_eq!(averaged[0].2[0], 1.0);
        assert!(averaged[0].2[1].is_finite());
        assert_eq!(averaged[1].2[0], 3.0);
        assert!(averaged[1].2[1].is_finite());

        // pie_slices drops non-finite rows and scales > f32::MAX values safely.
        let points = vec![
            std::sync::Arc::new(crate::spec::prepare::PlotPoint {
                band: "inf".into(),
                label: "".into(),
                present: vec![true],
                values: vec![f64::INFINITY],
                ix: 0,
            }),
            std::sync::Arc::new(crate::spec::prepare::PlotPoint {
                band: "nan".into(),
                label: "".into(),
                present: vec![true],
                values: vec![f64::NAN],
                ix: 1,
            }),
            std::sync::Arc::new(crate::spec::prepare::PlotPoint {
                band: "big".into(),
                label: "".into(),
                present: vec![true],
                values: vec![2e50],
                ix: 2,
            }),
            std::sync::Arc::new(crate::spec::prepare::PlotPoint {
                band: "half".into(),
                label: "".into(),
                present: vec![true],
                values: vec![1e50],
                ix: 3,
            }),
        ];
        let (slices, skipped) = super::pie_slices(&points);
        assert_eq!(skipped, 2);
        assert_eq!(slices.len(), 2);
        assert!(slices
            .iter()
            .all(|s| s.value().is_finite() && s.value() > 0.));
        assert_eq!(slices[0].amount(), 2e50);
        assert_eq!(slices[1].amount(), 1e50);
        assert!(((slices[0].value() / slices[1].value()) - 2.0).abs() < 1e-4);
    }

    #[test]
    fn unparseable_rows_are_dropped() {
        let data = ChartData::prepare(&result(
            Vec::from([
                column("city", ColumnKind::Text),
                column("total", ColumnKind::Numeric),
            ]),
            Vec::from([
                Vec::from(["a", "1"]),
                Vec::from(["b", "NULL"]),
                Vec::from(["c", "3"]),
            ]),
        ));
        assert_eq!(data.rows.len(), 2);
        // `ix` stays the source row index, which the bar palette cycles on.
        assert_eq!(data.rows[1].ix, 2);
    }

    #[test]
    fn auto_picks_a_map_when_there_are_coordinates() {
        let data = ChartData::prepare(&result(
            Vec::from([
                column("name", ColumnKind::Text),
                column("lat", ColumnKind::Numeric),
                column("lng", ColumnKind::Numeric),
            ]),
            Vec::from([Vec::from(["Utrecht", "52.09", "5.11"])]),
        ));
        assert_eq!(data.resolve(ChartKind::Auto), ChartKind::Map);
        assert!(data.available_kinds().contains(&ChartKind::Map));
        // The other kinds still draw the coordinates as plain numbers.
        assert_eq!(data.resolve(ChartKind::Bar), ChartKind::Bar);
    }

    #[test]
    fn a_kind_the_result_cannot_draw_falls_back_to_auto() {
        let data = ChartData::prepare(&result(
            Vec::from([
                column("d", ColumnKind::Temporal),
                column("amount", ColumnKind::Numeric),
            ]),
            Vec::from([Vec::from(["2026-09-09", "1.5"])]),
        ));
        assert_eq!(data.resolve(ChartKind::Map), ChartKind::Area);
        assert_eq!(data.resolve(ChartKind::Pie), ChartKind::Area);
        assert_eq!(data.resolve(ChartKind::Line), ChartKind::Line);
    }

    #[test]
    fn tiny_pie_slices_keep_their_proportions() {
        let data = ChartData::prepare(&result(
            vec![
                column("label", ColumnKind::Text),
                column("weight", ColumnKind::Numeric),
            ],
            vec![vec!["a", "1e-50"], vec!["b", "2e-50"]],
        ));
        assert_eq!(data.pie.len(), 2);
        assert_eq!(data.pie[0].value / data.pie[1].value, 2.);
    }

    #[test]
    fn pie_slices_fold_the_smallest_into_other() {
        let rows: Vec<Vec<String>> = (1..=20)
            .map(|ix| Vec::from([format!("c{ix}"), format!("{ix}")]))
            .chain([Vec::from(["neg".into(), "-5".into()])])
            .collect();
        let data = ChartData::prepare(&QueryResult {
            columns: Vec::from([
                column("city", ColumnKind::Text),
                column("total", ColumnKind::Numeric),
            ]),
            rows,
            elapsed_ms: 0,
            truncated: false,
        });
        assert_eq!(data.pie.len(), MAX_SLICES);
        // Largest first, and nothing is lost to the fold.
        assert_eq!(data.pie[0].name, "c20");
        assert!(data.pie.last().unwrap().slot.is_none());
        let total: f32 = data.pie.iter().map(|s| s.value).sum();
        assert_eq!(total, 210.);
        assert_eq!(data.pie_skipped, 1);
    }

    fn run(conn: &duckdb::Connection, sql: &str) -> QueryResult {
        match crate::query::run_of(conn, sql).unwrap() {
            crate::query::QueryOutcome::Rows(result) => result,
            other => panic!("expected rows, got {other:?}"),
        }
    }

    #[test]
    fn a_truncated_time_series_is_redrawn_from_every_row() {
        let conn =
            duckdb::Connection::open_in_memory_with_flags(crate::db::config().unwrap()).unwrap();
        // More rows than the grid keeps, and a NULL that is no point.
        let statement = "SELECT TIMESTAMP '2026-01-01' + to_seconds(i) AS t, \
                         CASE WHEN i = 5 THEN NULL ELSE i END::DOUBLE AS v \
                         FROM range(300000) r(i) ORDER BY t";
        let loaded = run(&conn, statement);
        assert!(loaded.truncated);
        let partial = ChartData::prepare(&loaded);
        assert!(partial
            .notice
            .as_deref()
            .is_some_and(|n| n.contains(&loaded.rows.len().to_string())));

        let sql = partial
            .full_series_sql(&format!("(\n{statement}\n)"))
            .expect("a truncated time series is redrawn");
        let full = partial.with_full_series(run(&conn, &sql));
        assert!(full.is_time_series);
        assert_eq!(full.series_names, ["v"]);
        assert_eq!(full.rows.len(), super::FULL_SERIES_POINTS);
        let last = full.rows.last().unwrap();
        // 299,999 rows in 1,500 buckets: the last 199 average to the middle one.
        assert_eq!(last.values, [299_900.0]);
        let notice = full.notice.as_deref().unwrap();
        assert!(notice.contains("299999"), "{notice}");
        // Done once: the redrawn chart is the whole result.
        assert!(full.full_series_sql("(SELECT 1)").is_none());
    }

    #[test]
    fn rows_that_share_a_time_make_one_point() {
        let conn =
            duckdb::Connection::open_in_memory_with_flags(crate::db::config().unwrap()).unwrap();
        // 90 days, each with rows reading 0, 1, 2 … in turn: a day's mean
        // is the same everywhere, and slicing a day would make it zigzag.
        let statement = "SELECT DATE '2026-01-01' + (i % 90)::INT AS day, \
                         ((i // 90) % 3)::DOUBLE AS reading FROM range(270000) r(i)";
        let partial = ChartData::prepare(&run(&conn, statement));
        let sql = partial
            .full_series_sql(&format!("(\n{statement}\n)"))
            .unwrap();
        let full = partial.with_full_series(run(&conn, &sql));
        assert_eq!(full.rows.len(), 90);
        assert_eq!(full.rows[0].band, "2026-01-01");
        assert_eq!(full.rows[89].band, "2026-03-31");
        assert!(full.rows.iter().all(|point| point.values == [1.0]));
        assert!(full.notice.unwrap().contains("3000"));
    }

    #[test]
    fn a_whole_result_or_a_bar_chart_is_not_redrawn() {
        let mut time = result(
            Vec::from([
                column("d", ColumnKind::Temporal),
                column("v", ColumnKind::Numeric),
            ]),
            Vec::from([Vec::from(["2026-09-09", "1"])]),
        );
        assert!(ChartData::prepare(&time).full_series_sql("t").is_none());
        time.truncated = true;
        assert!(ChartData::prepare(&time).full_series_sql("t").is_some());

        let mut bars = result(
            Vec::from([
                column("city", ColumnKind::Text),
                column("v", ColumnKind::Numeric),
            ]),
            Vec::from([Vec::from(["a", "1"])]),
        );
        bars.truncated = true;
        assert!(ChartData::prepare(&bars).full_series_sql("t").is_none());

        // `v` twice: which one a name means is not the chart's to guess.
        let mut twice = result(
            Vec::from([
                column("d", ColumnKind::Temporal),
                column("v", ColumnKind::Numeric),
                column("v", ColumnKind::Numeric),
            ]),
            Vec::from([Vec::from(["2026-09-09", "1", "2"])]),
        );
        twice.truncated = true;
        assert!(ChartData::prepare(&twice).full_series_sql("t").is_none());
    }

    /// `statement` run, then grouped for `encoding` the way the chart tab
    /// asks DuckDB to, then drawn as `kind`.
    fn encoded(statement: &str, encoding: &Encoding, kind: ChartKind) -> Result<ChartData, String> {
        let conn =
            duckdb::Connection::open_in_memory_with_flags(crate::db::config().unwrap()).unwrap();
        let loaded = run(&conn, statement);
        assert!(encoding.applies_to(&loaded.columns));
        let sql = encoding.sql(
            &format!("(\n{statement}\n)"),
            encoding.x_is_ordered(&loaded.columns),
        );
        ChartData::from_encoded(encoding, &run(&conn, &sql), kind)
    }

    #[test]
    fn categories_are_grouped_over_every_row_largest_first() {
        // 300 cities, city k with k rows of 1: more rows than the grid
        // keeps, more cities than a bar chart draws.
        let statement = "SELECT 'city ' || k AS city, 1 AS amount \
                         FROM range(1, 301) a(k), range(1, 301) b(n) WHERE n <= k";
        let encoding = Encoding {
            x: "city".into(),
            y: Some("amount".into()),
            agg: Aggregate::Sum,
            series: None,
        };
        let data = encoded(statement, &encoding, ChartKind::Auto).unwrap();
        assert_eq!(data.series_names, ["sum(amount)"]);
        assert_eq!(data.rows.len(), MAX_BARS);
        assert_eq!(data.rows[0].band, "city 300");
        assert_eq!(data.rows[0].values, [300.0]);
        let notice = data.notice.unwrap();
        assert!(notice.contains("300"), "{notice}");

        // Counting rows needs no number at all.
        let counting = Encoding {
            y: None,
            ..encoding
        };
        let data = encoded(statement, &counting, ChartKind::Pie).unwrap();
        assert_eq!(data.series_names, ["count(*)"]);
        assert!(!data.pie.is_empty());
    }

    #[test]
    fn a_split_over_time_keeps_the_largest_series() {
        // 20 sensors over three days; sensor k reads k.
        let statement = "SELECT DATE '2026-01-01' + d::INT AS day, 'sensor ' || k AS sensor, \
                         k::DOUBLE AS reading FROM range(3) a(d), range(1, 21) b(k)";
        let encoding = Encoding {
            x: "day".into(),
            y: Some("reading".into()),
            agg: Aggregate::Avg,
            series: Some("sensor".into()),
        };
        // A pie cannot split; the time axis draws its Auto area instead.
        let data = encoded(statement, &encoding, ChartKind::Pie).unwrap();
        assert!(data.is_time_series);
        assert!(!data.available_kinds().contains(&ChartKind::Pie));
        assert_eq!(data.resolve(ChartKind::Pie), ChartKind::Area);
        assert_eq!(data.rows.len(), 3);
        assert_eq!(data.series_names.len(), MAX_SERIES);
        assert_eq!(data.series_names[0], "sensor 20");
        assert_eq!(data.rows[0].band, "2026-01-01");
        assert_eq!(data.rows[0].values[0], 20.0);
        assert_eq!(
            data.split,
            Some(("avg(reading)".to_string(), "sensor".to_string()))
        );
        assert!(data.notice.unwrap().contains("20"));
    }
}
