//! Results panel below the editor: 结果 / 图表 tabs, the data table, status
//! messages for affected rows and EXPLAIN output, error alerts, and the CSV /
//! Parquet export dialog.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::table::{Column, ColumnSort, DataTable, TableDelegate, TableState};
use gpui_kit::component::toolbar::{Toolbar, ToolbarGroup};
use gpui_kit::component::{
    h_flex, v_flex, ActiveTheme, Disableable, Icon, IconName, Selectable, Sizable, StyledExt,
    WindowExt,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

mod inspect;
use inspect::{CellDetails, ResultOrderChanged};

use crate::i18n::{tr, trf};
use crate::query::{
    ColumnKind, ColumnMeta, ExportFormat, PlanNode, QueryOutcome, QueryProfile, QueryResult,
};
use crate::ui::chart::{parse_number, ChartData, ChartKind, ChartPanel};
use crate::ui::encoding::{Aggregate, Encoding};
use crate::ui::RUN_QUERY_KEYSTROKE;
use gpui_kit::assets::IconName as AssetIconName;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResultsTab {
    Table,
    Chart,
    Overview,
}

/// The overview tab's content. It summarizes the current result's query,
/// computed when the tab is shown and dropped when the result changes.
enum OverviewState {
    /// Not computed for the current result.
    Idle,
    Loading,
    Ready(Rc<crate::overview::Overview>),
    Failed(String),
}

/// The rows a column pick draws, grouped by DuckDB over the whole result.
enum Grouped {
    /// Not asked for the current result and pick.
    Idle,
    Loading,
    Ready(Rc<QueryResult>),
    Failed(String),
}

enum ResultView {
    Empty,
    Running,
    Rows(Arc<QueryResult>),
    Affected {
        count: u64,
        elapsed_ms: u128,
    },
    Failed(String),
    Explain {
        lines: Vec<String>,
        elapsed_ms: u128,
    },
    Profile(Rc<QueryProfile>),
}

/// What one statement of a run script left to show.
enum Shown {
    Rows(Arc<QueryResult>),
    Affected { count: u64, elapsed_ms: u128 },
    Failed(String),
}

/// One statement of the last run script, as the step strip shows it.
struct ScriptEntry {
    label: SharedString,
    /// The statement's own text: exports re-run it, not the whole script.
    sql: String,
    /// `None` for a statement an earlier failure kept from running.
    shown: Option<Shown>,
}

/// How long the step strip's labels get before they are shortened.
const STEP_LABEL_CHARS: usize = 36;

/// Row-number column header.
const INDEX_COLUMN_HEADER: &str = "#";
/// How many leading columns sit in front of the data columns.
const LEADING_COLUMNS: usize = 1;
/// Room the per-cell copy button takes beside the text; every cell reserves
/// it, hovered or not, so a fitted column must leave space for it.
const COPY_BUTTON_WIDTH: f32 = 24.;

/// Compact cell padding shared by header and body cells.
fn cell_paddings() -> Edges<Pixels> {
    Edges {
        top: px(2.),
        bottom: px(2.),
        left: px(10.),
        right: px(10.),
    }
}

/// Advance of one narrow character in the table's monospace cell font at
/// the default interface size; a wide (CJK, fullwidth) character takes two.
/// An estimate made without the text system, so it errs a little wide rather
/// than clip. Scaled with the interface size, as the font is.
const CELL_CHAR_WIDTH: f32 = 9.6;
/// A fitted column is never narrower than this, so short values and
/// one-letter headers still leave room to grab the resize handle.
const MIN_FIT_WIDTH: f32 = 80.;
/// Nor wider than this: one long cell must not push every other column off
/// screen. The rest ellipsizes, and the column can still be dragged wider.
const MAX_FIT_WIDTH: f32 = 360.;
/// Rows sampled to fit a column. A result set can hold 100,000 rows; the
/// first few hundred are what the user sees first.
const FIT_SAMPLE_ROWS: usize = 200;

/// Width for column `col` of `rows` that shows its header and sampled cells
/// unclipped, within [`MIN_FIT_WIDTH`, `MAX_FIT_WIDTH`]. `extra` is room the
/// cell spends on something besides its text, such as a copy button. Columns
/// that together exceed the viewport scroll horizontally.
pub(crate) fn fit_column_width(header: &str, rows: &[Vec<String>], col: usize, extra: f32) -> f32 {
    let paddings = cell_paddings();
    let chrome = f32::from(paddings.left + paddings.right) + extra;
    // At a larger interface size the text is wider than the estimate made at
    // the default one, and a column fitted to it clipped its own values.
    let unit = f32::from(crate::ui::scale::design(1.));
    let (min, max) = (MIN_FIT_WIDTH * unit, MAX_FIT_WIDTH * unit);
    let width = |cols: usize| (cols as f32 * CELL_CHAR_WIDTH * unit + chrome).clamp(min, max);
    let mut fitted = width(display_columns(header));
    for row in rows.iter().take(FIT_SAMPLE_ROWS) {
        // Once capped, scanning more cells cannot change the width. JSON
        // and long text columns otherwise scan up to 200 large strings.
        if fitted >= max {
            break;
        }
        if let Some(cell) = row.get(col) {
            fitted = fitted.max(width(display_columns(cell)));
        }
    }
    fitted
}

/// A horizontal scrollbar for `table` that stays up whenever its columns
/// overflow, in place of the table's own. That one follows the system
/// setting, which on macOS shows it only mid-scroll, so a wide result gave no
/// sign it went on to the right. `Always` still hides it when the columns fit.
/// Goes in a `relative` container around the table, with the table's own
/// horizontal scrollbar turned off.
pub(crate) fn horizontal_scrollbar<D: TableDelegate>(
    table: &Entity<TableState<D>>,
    cx: &App,
) -> impl IntoElement {
    use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
    let handle = table.read(cx).horizontal_scroll_handle.clone();
    // Inset by the table's 1px border, where its own scrollbar sat.
    div()
        .absolute()
        .left(px(1.))
        .right(px(1.))
        .bottom(px(1.))
        .h(Scrollbar::width())
        .child(
            Scrollbar::horizontal(&handle)
                .mode(ScrollbarMode::Always)
                .viewport_from_layout(),
        )
}

/// Monospace columns `text` occupies on its widest line.
fn display_columns(text: &str) -> usize {
    use unicode_width::UnicodeWidthStr;
    text.lines().map(UnicodeWidthStr::width).max().unwrap_or(0)
}

/// Visible-row index map for `filter` over `rows`: the source index of every
/// row containing the (case-insensitive) filter text in any cell. `None`
/// means unfiltered — callers then use the row index directly, so an empty
/// filter costs nothing.
/// A result's statement as the relation an overview reads, `( … )`, with the
/// closing paren on a line of its own so a trailing line comment ends before
/// it.
fn overview_relation(statement: &str) -> String {
    format!("(\n{statement}\n)")
}

fn filter_row_indices(rows: &[Vec<String>], filter: &str) -> Option<Vec<usize>> {
    let needle = filter.trim().to_lowercase();
    if needle.is_empty() {
        return None;
    }
    let matcher = FilterMatcher::new(&needle);
    Some(
        rows.iter()
            .enumerate()
            .filter_map(|(ix, row)| row.iter().any(|cell| matcher.matches(cell)).then_some(ix))
            .collect(),
    )
}

/// Pre-analyzed case-insensitive substring matcher against a lowercased needle.
///
/// Avoids per-cell `to_lowercase()` allocations for ASCII needles (even on
/// Unicode cells, except the two non-ASCII code points `İ`/`K` that lowercase
/// to ASCII `i`/`k`) and for caseless CJK/symbol needles.
struct FilterMatcher<'a> {
    needle: &'a str,
    mode: MatchMode,
}

enum MatchMode {
    /// Needle is strictly case-invariant under `to_lowercase()` (digits, ASCII
    /// punctuation/symbols, or CJK Unified Ideographs): plain substring search.
    Direct,
    /// Needle is ASCII with at least one letter. `check_unicode_ik` is true
    /// iff needle contains `'i'` or `'k'` (the only ASCII letters reachable
    /// from non-ASCII `char::to_lowercase()` via U+0130 `İ` / U+212A `K`).
    AsciiCi {
        first_lo: u8,
        first_hi: u8,
        check_unicode_ik: bool,
    },
    /// General Unicode fallback for needles with cased non-ASCII letters.
    UnicodeFallback,
}

impl<'a> FilterMatcher<'a> {
    fn new(needle_lower: &'a str) -> Self {
        let mode = if needle_lower.is_ascii() {
            let bytes = needle_lower.as_bytes();
            if !bytes.iter().any(u8::is_ascii_alphabetic) {
                MatchMode::Direct
            } else {
                let first_lo = bytes[0];
                let first_hi = first_lo.to_ascii_uppercase();
                let check_unicode_ik = bytes.iter().any(|&b| b == b'i' || b == b'k');
                MatchMode::AsciiCi {
                    first_lo,
                    first_hi,
                    check_unicode_ik,
                }
            }
        } else if needle_lower.chars().all(|c| {
            (c.is_ascii() && !c.is_ascii_alphabetic()) || ('\u{4E00}'..='\u{9FFF}').contains(&c)
        }) {
            MatchMode::Direct
        } else {
            MatchMode::UnicodeFallback
        };
        Self {
            needle: needle_lower,
            mode,
        }
    }

    #[inline]
    fn matches(&self, cell: &str) -> bool {
        match self.mode {
            MatchMode::Direct => cell.contains(self.needle),
            MatchMode::AsciiCi {
                first_lo,
                first_hi,
                check_unicode_ik,
            } => {
                let hay = cell.as_bytes();
                let ndl = self.needle.as_bytes();
                let nlen = ndl.len();
                if hay.len() >= nlen {
                    let last = hay.len() - nlen;
                    let mut i = 0;
                    if first_lo == first_hi {
                        while i <= last {
                            if hay[i] == first_lo
                                && hay[i + 1..i + nlen].eq_ignore_ascii_case(&ndl[1..])
                            {
                                return true;
                            }
                            i += 1;
                        }
                    } else {
                        while i <= last {
                            let b = hay[i];
                            if (b == first_lo || b == first_hi)
                                && hay[i + 1..i + nlen].eq_ignore_ascii_case(&ndl[1..])
                            {
                                return true;
                            }
                            i += 1;
                        }
                    }
                }
                if check_unicode_ik
                    && !cell.is_ascii()
                    && (cell.contains('\u{0130}') || cell.contains('\u{212A}'))
                {
                    return cell.to_lowercase().contains(self.needle);
                }
                false
            }
            MatchMode::UnicodeFallback => cell.to_lowercase().contains(self.needle),
        }
    }
}

/// Case-insensitive substring test against an already-lowercased needle.
/// Preserved for `inspect.rs` and other callers.
fn cell_matches(cell: &str, needle_lower: &str, _needle_is_ascii: bool) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    FilterMatcher::new(needle_lower).matches(cell)
}

/// Test-only accessor for the perf probe harness.
#[cfg(test)]
pub fn filter_row_indices_probe(rows: &[Vec<String>], filter: &str) -> Option<Vec<usize>> {
    filter_row_indices(rows, filter)
}

/// The rows of `result` ordered by column `col`: numerically for a number
/// column, as text otherwise — ISO dates and times sort right as text. NULL
/// sorts last either way, and equal cells keep the query's order.
pub(crate) fn sorted_rows(result: &QueryResult, col: usize, sort: ColumnSort) -> Vec<usize> {
    if sort == ColumnSort::Default {
        return (0..result.rows.len()).collect();
    }
    sort_row_indices(
        result,
        &(0..result.rows.len()).collect::<Vec<_>>(),
        col,
        sort,
    )
}

/// Sort `indices` (ascending source row indices) by column `col`, pre-extracting
/// sort keys once (Schwartzian transform) and separating NULLs to the end.
fn sort_row_indices(
    result: &QueryResult,
    indices: &[usize],
    col: usize,
    sort: ColumnSort,
) -> Vec<usize> {
    let numeric = result
        .columns
        .get(col)
        .is_some_and(|c| c.kind == ColumnKind::Numeric);
    let descending = sort == ColumnSort::Descending;
    let rows = &result.rows;

    if numeric {
        let mut valid: Vec<(f64, usize)> = Vec::with_capacity(indices.len());
        let mut nulls: Vec<usize> = Vec::new();
        let mut has_non_numeric = false;
        for &row_ix in indices {
            match rows
                .get(row_ix)
                .and_then(|r| r.get(col))
                .map(String::as_str)
                .filter(|c| *c != "NULL")
            {
                Some(cell) => match parse_number(cell) {
                    Some(n) => valid.push((n, row_ix)),
                    None => {
                        has_non_numeric = true;
                        break;
                    }
                },
                None => nulls.push(row_ix),
            }
        }
        if !has_non_numeric {
            if descending {
                valid.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            } else {
                valid.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            }
            let mut order = Vec::with_capacity(indices.len());
            order.extend(valid.into_iter().map(|(_, ix)| ix));
            order.extend(nulls);
            return order;
        }
        // Mixed numeric + non-numeric (including `±inf`/`NaN`): use a strictly
        // total order (`Num < Text < NULL`) so driftsort can never panic and
        // `-inf < finite < +inf < NaN` sorts naturally.
        let parse_ext = |cell: &str| -> Option<f64> {
            parse_number(cell).or_else(|| {
                let trimmed = cell.trim();
                if trimmed.eq_ignore_ascii_case("-inf") || trimmed.eq_ignore_ascii_case("-infinity")
                {
                    Some(f64::NEG_INFINITY)
                } else if trimmed.eq_ignore_ascii_case("inf")
                    || trimmed.eq_ignore_ascii_case("+inf")
                    || trimmed.eq_ignore_ascii_case("infinity")
                    || trimmed.eq_ignore_ascii_case("+infinity")
                {
                    Some(f64::INFINITY)
                } else if trimmed.eq_ignore_ascii_case("nan") {
                    Some(f64::NAN)
                } else {
                    None
                }
            })
        };
        let mut keys: Vec<(usize, Option<&str>, Option<f64>)> = indices
            .iter()
            .map(|&row_ix| {
                let cell = rows
                    .get(row_ix)
                    .and_then(|r| r.get(col))
                    .map(String::as_str)
                    .filter(|c| *c != "NULL");
                (row_ix, cell, cell.and_then(parse_ext))
            })
            .collect();
        keys.sort_by(|a, b| match (a.1, b.1) {
            (Some(sa), Some(sb)) => {
                let ord = match (a.2, b.2) {
                    (Some(na), Some(nb)) => na.total_cmp(&nb),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => sa.cmp(sb),
                };
                if descending {
                    ord.reverse()
                } else {
                    ord
                }
            }
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        });
        return keys.into_iter().map(|(ix, _, _)| ix).collect();
    }

    let mut valid: Vec<(&str, usize)> = Vec::with_capacity(indices.len());
    let mut nulls: Vec<usize> = Vec::new();
    for &row_ix in indices {
        match rows
            .get(row_ix)
            .and_then(|r| r.get(col))
            .map(String::as_str)
            .filter(|c| *c != "NULL")
        {
            Some(cell) => valid.push((cell, row_ix)),
            None => nulls.push(row_ix),
        }
    }
    if descending {
        valid.sort_unstable_by(|a, b| b.0.cmp(a.0).then_with(|| a.1.cmp(&b.1)));
    } else {
        valid.sort_unstable_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(&b.1)));
    }
    let mut order = Vec::with_capacity(indices.len());
    order.extend(valid.into_iter().map(|(_, ix)| ix));
    order.extend(nulls);
    order
}

pub struct ResultTableDelegate {
    /// All columns the table sees: the leading `#` row-number column plus the
    /// query's data columns. The order is a contract, not a preference —
    /// `data_col` subtracts the leading column back out, so data access
    /// always speaks in source column indices.
    columns: Vec<Column>,
    /// The result set, shared with the owning panel rather than copied — a
    /// full row set can be hundreds of megabytes. Filtering never mutates it.
    result: Option<Arc<QueryResult>>,
    filter: String,
    /// Visible row -> source row. `None` = unfiltered (identity mapping).
    filtered: Option<Vec<usize>>,
    /// The data column a header click sorted, and which way.
    sort: Option<(usize, ColumnSort)>,
    /// The visible rows in sorted order, when a sort is on: `filtered` (or
    /// every row) reordered. `None` = the query's own order.
    sorted: Option<Vec<usize>>,
    /// The (visible row, column) under the pointer: the one cell that gets a
    /// copy button. See `render_td`.
    hovered: Option<(usize, usize)>,
    /// Matching (visible row, data column) pairs in display order.
    hits: Vec<(usize, usize)>,
}

impl ResultTableDelegate {
    pub(crate) fn new() -> Self {
        Self {
            columns: Vec::new(),
            result: None,
            filter: String::new(),
            filtered: None,
            sort: None,
            sorted: None,
            hovered: None,
            hits: Vec::new(),
        }
    }

    fn index_column() -> Column {
        let mut spec = Column::new(INDEX_COLUMN_HEADER, INDEX_COLUMN_HEADER)
            .width(56.)
            .text_right()
            .resizable(false);
        spec.paddings = Some(cell_paddings());
        spec
    }

    pub(crate) fn set_result(&mut self, result: Arc<QueryResult>) {
        let mut columns = Vec::with_capacity(result.columns.len() + LEADING_COLUMNS);
        columns.push(Self::index_column());
        columns.extend(result.columns.iter().enumerate().map(|(ix, column)| {
            let width = fit_column_width(&column.name, &result.rows, ix, COPY_BUTTON_WIDTH);
            let mut spec = Column::new(format!("c{ix}"), column.name.clone())
                .width(width)
                .sortable();
            if column.kind == ColumnKind::Numeric {
                spec = spec.text_right();
            }
            spec.paddings = Some(cell_paddings());
            spec
        }));
        self.columns = columns;
        self.result = Some(result);
        // A new result set clears any previous filter and sort.
        self.sort = None;
        self.set_filter(String::new());
    }

    fn rows(&self) -> &[Vec<String>] {
        self.result
            .as_ref()
            .map(|r| r.rows.as_slice())
            .unwrap_or(&[])
    }

    fn set_filter(&mut self, filter: String) {
        // Visible row indices are about to mean other rows.
        self.hovered = None;
        self.filtered = filter_row_indices(self.rows(), &filter);
        self.filter = filter;
        self.resort();
    }

    /// Lays the visible rows out in the sort's order. When a filter is active,
    /// sorts only the kept rows directly (which are already in ascending source
    /// order, so stable ordering is identical to sorting the full table first).
    fn resort(&mut self) {
        self.hits.clear();
        self.sorted = match (&self.result, self.sort) {
            (Some(result), Some((col, sort))) if sort != ColumnSort::Default => {
                Some(match &self.filtered {
                    Some(kept) => sort_row_indices(result, kept, col, sort),
                    None => sorted_rows(result, col, sort),
                })
            }
            _ => None,
        };
    }

    /// Delegate column index -> source data column index (see `columns`).
    fn data_col(&self, col_ix: usize) -> usize {
        col_ix.saturating_sub(LEADING_COLUMNS)
    }

    /// Visible row index -> source row index.
    fn source_row(&self, row_ix: usize) -> usize {
        self.sorted
            .as_ref()
            .or(self.filtered.as_ref())
            .map(|indices| indices.get(row_ix).copied().unwrap_or(row_ix))
            .unwrap_or(row_ix)
    }

    /// Source column `col` of the row shown at `row_ix`.
    fn cell(&self, row_ix: usize, col: usize) -> &str {
        self.rows()
            .get(self.source_row(row_ix))
            .and_then(|row| row.get(col))
            .map_or("", String::as_str)
    }

    /// The row shown at `row_ix`, its cells tab-separated.
    fn row_text(&self, row_ix: usize) -> String {
        let width = self.columns.len().saturating_sub(LEADING_COLUMNS);
        (0..width)
            .map(|col| self.cell(row_ix, col))
            .collect::<Vec<_>>()
            .join("\t")
    }

    /// Source column `col` over the rows shown, in their order, one per line.
    fn column_text(&self, col: usize) -> String {
        (0..self.visible_count())
            .map(|row_ix| self.cell(row_ix, col))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn visible_count(&self) -> usize {
        self.filtered
            .as_ref()
            .map(|indices| indices.len())
            .unwrap_or_else(|| self.rows().len())
    }

    fn is_filtered(&self) -> bool {
        self.filtered.is_some()
    }
}

impl TableDelegate for ResultTableDelegate {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.visible_count()
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        h_flex()
            .size_full()
            .justify_center()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(tr(if self.rows().is_empty() {
                "results.empty.no_rows"
            } else {
                "results.filter.no_matches"
            }))
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        self.columns[col_ix].clone()
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        // The columns keep the arrows too: a filter refreshes the table,
        // which reads its columns back from here.
        for (ix, column) in self.columns.iter_mut().enumerate() {
            if column.sort.is_some() {
                column.sort = Some(if ix == col_ix {
                    sort
                } else {
                    ColumnSort::Default
                });
            }
        }
        // Visible row indices are about to mean other rows.
        self.hovered = None;
        self.sort = Some((self.data_col(col_ix), sort));
        self.resort();
        cx.emit(ResultOrderChanged);
    }

    /// The same menu a dashboard table has: the cell under the pointer, its
    /// row, and its column in the order shown, each as a spreadsheet pastes
    /// it. Right-clicking the row number offers the row alone.
    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _window: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let copy = |label: &'static str, text: String| {
            PopupMenuItem::new(tr(label))
                .icon(IconName::Copy)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                })
        };
        let col = self
            .hovered
            .filter(|&(row, col)| row == row_ix && col >= LEADING_COLUMNS)
            .map(|(_, col)| self.data_col(col));
        let mut menu = menu;
        if let Some(col) = col {
            menu = menu.item(copy(
                "dashboard.table.copy_cell",
                self.cell(row_ix, col).to_string(),
            ));
        }
        menu = menu.item(copy("dashboard.table.copy_row", self.row_text(row_ix)));
        if let Some(col) = col {
            menu = menu.item(copy("dashboard.table.copy_column", self.column_text(col)));
        }
        menu
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let column = self.column(col_ix, cx);
        let is_index = col_ix == 0;
        h_flex()
            .size_full()
            .when_some(column.paddings, |this, paddings| this.paddings(paddings))
            .child(
                Label::new(column.name.clone())
                    .text_align(column.align)
                    .text_sm()
                    .font_family(cx.theme().mono_font_family.clone())
                    .font_weight(FontWeight::BOLD)
                    .when(is_index, |this| {
                        this.text_color(cx.theme().muted_foreground)
                    })
                    .flex_1(),
            )
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let column = self.column(col_ix, cx);
        let base = h_flex()
            .size_full()
            .when_some(column.paddings, |this, paddings| this.paddings(paddings));

        // Row-number column: the visible position (1-based), muted.
        if col_ix == 0 {
            return base
                .child(
                    Label::new((row_ix + 1).to_string())
                        .text_align(column.align)
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(cx.theme().muted_foreground)
                        .w_full(),
                )
                .into_any_element();
        }

        // One owned copy per cell, shared with the label and the copy handler;
        // `SharedString::clone` is a refcount bump, not another copy.
        let text: SharedString = self
            .rows()
            .get(self.source_row(row_ix))
            .and_then(|row| row.get(self.data_col(col_ix)))
            .cloned()
            .unwrap_or_default()
            .into();
        let is_null = text == "NULL";
        let id = row_ix
            .saturating_mul(self.columns.len().max(1))
            .saturating_add(col_ix);
        let hovered = self.hovered == Some((row_ix, col_ix));

        // Only the hovered cell builds its copy button. A Button with its
        // icon and tooltip in every visible cell, hidden until hover, was
        // half of each scrolling frame on a wide result (60k x 30: 7.9 ms of
        // draw, 3.9 ms without). The other cells keep the button's width so
        // nothing reflows when the pointer arrives.
        base.id(("cell", id))
            // Use the table's normal keyboard selection and scroll behavior. Its
            // built-in cell mouse mode also consumes right-clicks, preventing
            // the existing row/cell/column copy menu from opening.
            .on_click(cx.listener(move |table, _, _, cx| {
                cx.stop_propagation();
                table.set_selected_cell(row_ix, col_ix, cx);
            }))
            .when(
                self.hits
                    .binary_search(&(row_ix, self.data_col(col_ix)))
                    .is_ok(),
                |cell| cell.bg(cx.theme().warning.opacity(0.24)),
            )
            .on_hover(cx.listener(move |table, hovering: &bool, _, cx| {
                let delegate = table.delegate_mut();
                if *hovering {
                    delegate.hovered = Some((row_ix, col_ix));
                } else if delegate.hovered == Some((row_ix, col_ix)) {
                    delegate.hovered = None;
                } else {
                    return;
                }
                cx.notify();
            }))
            .overflow_hidden()
            .child(
                Label::new(text.clone())
                    .text_align(column.align)
                    .text_ellipsis()
                    .font_family(cx.theme().mono_font_family.clone())
                    .when(is_null, |this| this.text_color(cx.theme().muted_foreground))
                    .flex_1()
                    .min_w_0(),
            )
            .when(!hovered, |this| {
                // An icon-only `xsmall` button is `size_5`.
                this.child(div().flex_none().w_5())
            })
            .when(hovered, |this| {
                this.child(
                    div()
                        .id(("copy-wrapper", id))
                        .flex_none()
                        .on_click(|_, _, cx: &mut App| cx.stop_propagation())
                        .child(
                            Button::new(("copy-cell", id))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Copy)
                                .tooltip(tr("results.cell.copy"))
                                .on_click(move |_, _, cx: &mut App| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        text.to_string(),
                                    ));
                                }),
                        ),
                )
            })
            .into_any_element()
    }
}

pub struct ResultsPanel {
    view: ResultView,
    tab: ResultsTab,
    table: Entity<TableState<ResultTableDelegate>>,
    /// SQL that produced the current row set, kept for export.
    rows_sql: Option<String>,
    overview: OverviewState,
    /// Bumped by every overview request, so an answer that arrives after a
    /// newer request — or a new result — is dropped rather than shown.
    overview_request: u64,
    /// Chart rows derived from the current result. Built on first use of the
    /// chart tab and reused across frames; `None` means not yet derived.
    chart_data: Option<Rc<ChartData>>,
    /// The chart kind the user picked. Kept across result sets, so re-running
    /// a query does not throw the pick away; a kind the new result cannot
    /// draw falls back to `Auto`'s pick without forgetting it.
    chart_kind: ChartKind,
    /// Bumped by every result and every column pick, so a whole-result
    /// chart that lands after a newer one is dropped rather than drawn over
    /// it.
    chart_request: u64,
    /// The columns the user mapped onto the chart; `None` is Auto. Kept
    /// across result sets like `chart_kind`: a pick the new result does not
    /// have leaves the chart on Auto without forgetting it.
    chart_encoding: Option<Encoding>,
    /// DuckDB's grouping of the whole result for `chart_encoding`.
    grouped: Grouped,
    /// The statements of the last Run, when it ran more than one; empty for a
    /// single statement, which needs no strip.
    script: Vec<ScriptEntry>,
    script_selected: usize,
    export_input: Option<Entity<InputState>>,
    /// An export is in flight; the dialog's confirm button shows loading and
    /// duplicate submissions are ignored until it finishes.
    exporting: bool,
    filter_input: Entity<InputState>,
    details: Option<CellDetails>,
    find_input: Entity<InputState>,
    find_open: bool,
    find_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ResultsPanel {
    /// What the panel shows, for `ducklocal open --state`: the result's shape and
    /// its first rows, or the error, or what the run changed.
    pub fn summary(&self) -> serde_json::Value {
        use serde_json::json;
        let mut summary = match &self.view {
            ResultView::Empty => json!({"status": "empty"}),
            ResultView::Running => json!({"status": "running"}),
            ResultView::Rows(result) => json!({
                "status": "rows",
                "columns": result.columns.iter().map(|c| json!({
                    "name": c.name,
                    "type": c.duck_type,
                })).collect::<Vec<_>>(),
                "row_count": result.rows.len(),
                "truncated": result.truncated,
                "preview": result.rows.iter().take(crate::remote::STATE_PREVIEW_ROWS).collect::<Vec<_>>(),
                "elapsed_ms": result.elapsed_ms,
            }),
            ResultView::Affected { count, elapsed_ms } => json!({
                "status": "affected",
                "count": count,
                "elapsed_ms": elapsed_ms,
            }),
            ResultView::Failed(message) => json!({"status": "failed", "error": message}),
            ResultView::Explain { lines, elapsed_ms } => json!({
                "status": "explain",
                "plan": lines,
                "elapsed_ms": elapsed_ms,
            }),
            ResultView::Profile(profile) => {
                fn node(n: &PlanNode) -> serde_json::Value {
                    json!({
                        "operator": n.name,
                        "seconds": n.seconds,
                        "rows": n.rows,
                        "estimated": n.estimated,
                        "children": n.children.iter().map(node).collect::<Vec<_>>(),
                    })
                }
                json!({
                    "status": "profile",
                    "plan": profile.roots.iter().map(node).collect::<Vec<_>>(),
                    "operator_seconds": profile.operator_seconds,
                    "elapsed_ms": profile.elapsed_ms,
                })
            }
        };
        if let Some(sql) = &self.rows_sql {
            summary["sql"] = json!(sql);
        }
        if let Some((encoding, kind, dash)) = self.chart_dash() {
            summary["chart"] = json!({
                "type": kind,
                "x": encoding.x,
                "y": encoding.value_name(),
                "split": encoding.series,
                "dash": dash,
            });
        }
        summary
    }

    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let table = cx.new(|cx| TableState::new(ResultTableDelegate::new(), window, cx));
        let selection = cx.subscribe_in(&table, window, Self::on_table_selection);
        let ordering = cx.subscribe_in(
            &table,
            window,
            |this, _, _: &ResultOrderChanged, window, cx| {
                this.update_details(window, cx);
                this.search(cx);
            },
        );
        let find_input = cx.new(|cx| InputState::new(window, cx));
        let find = cx.subscribe(&find_input, |this, _, event, cx| match event {
            InputEvent::Change => this.search(cx),
            InputEvent::PressEnter { shift, .. } => this.step_hit(*shift, cx),
            _ => {}
        });
        let filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("results.filter.placeholder")));
        let subscription = cx.subscribe_in(&filter_input, window, |this, state, event, _, cx| {
            match event {
                InputEvent::PressEnter { .. } => this.apply_filter(cx),
                // The cleanable ✕ emits Change with an empty value — treat
                // that as clearing the filter so the button always works.
                InputEvent::Change if state.read(cx).value().trim().is_empty() => {
                    this.apply_filter(cx)
                }
                InputEvent::Change => cx.notify(),
                _ => {}
            }
        });
        Self {
            view: ResultView::Empty,
            tab: ResultsTab::Table,
            overview: OverviewState::Idle,
            overview_request: 0,
            table,
            rows_sql: None,
            chart_data: None,
            chart_kind: ChartKind::default(),
            chart_request: 0,
            chart_encoding: None,
            grouped: Grouped::Idle,
            script: Vec::new(),
            script_selected: 0,
            export_input: None,
            exporting: false,
            filter_input,
            details: None,
            find_input,
            find_open: false,
            find_task: None,
            _subscriptions: vec![subscription, selection, ordering, find],
        }
    }

    /// Push the filter text down to the delegate and re-render the table.
    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let filter = self.filter_input.read(cx).value().to_string();
        if self.table.read(cx).delegate().filter == filter {
            return;
        }
        self.table.update(cx, |table, cx| {
            table.clear_selection(cx);
            table.delegate_mut().set_filter(filter);
            table.refresh(cx);
        });
        self.search(cx);
        cx.notify();
    }

    pub fn set_running(&mut self, cx: &mut Context<Self>) {
        self.find_task = None;
        self.details = None;
        self.view = ResultView::Running;
        self.overview = OverviewState::Idle;
        self.overview_request += 1;
        self.script.clear();
        cx.notify();
    }

    pub fn set_outcome(
        &mut self,
        outcome: anyhow::Result<QueryOutcome>,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.script.clear();
        self.show(&shown_of(outcome), &sql, window, cx);
    }

    /// Show what a Run's script produced. One statement shows as it always
    /// has; several get a strip of steps above the result, opened on the
    /// first failure or else the last result set, as a shell would leave
    /// the screen.
    pub fn set_script(
        &mut self,
        steps: Vec<crate::script::Step>,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = crate::script::primary_step(&steps);
        if steps.len() <= 1 {
            let outcome = steps
                .into_iter()
                .next()
                .and_then(|step| step.outcome)
                .unwrap_or(Ok(QueryOutcome::Affected {
                    count: 0,
                    elapsed_ms: 0,
                }));
            self.set_outcome(outcome, sql, window, cx);
            return;
        }
        self.script = steps
            .into_iter()
            .map(|step| {
                let text = sql.get(step.piece.range.clone()).unwrap_or_default();
                ScriptEntry {
                    label: crate::script::summary(text, STEP_LABEL_CHARS).into(),
                    sql: text.to_string(),
                    shown: step.outcome.map(shown_of),
                }
            })
            .collect();
        self.select_step(selected.unwrap_or(0), window, cx);
    }

    fn select_step(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.script.get(ix) else {
            return;
        };
        let Some(shown) = &entry.shown else {
            return;
        };
        let (shown, sql) = (shown_clone(shown), entry.sql.clone());
        self.script_selected = ix;
        self.show(&shown, &sql, window, cx);
    }

    fn show(&mut self, shown: &Shown, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.chart_data = None;
        self.chart_request += 1;
        self.grouped = Grouped::Idle;
        self.overview = OverviewState::Idle;
        self.overview_request += 1;
        self.details = None;
        self.find_task = None;
        self.find_open = false;
        self.find_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        match shown {
            Shown::Rows(result) => {
                self.table.update(cx, |table, cx| {
                    table.clear_selection(cx);
                    table.delegate_mut().set_result(result.clone());
                    table.refresh(cx);
                });
                self.filter_input.update(cx, |input, cx| {
                    input.set_value("", window, cx);
                });
                self.rows_sql = Some(sql.to_string());
                self.view = ResultView::Rows(result.clone());
            }
            Shown::Affected { count, elapsed_ms } => {
                self.view = ResultView::Affected {
                    count: *count,
                    elapsed_ms: *elapsed_ms,
                };
            }
            Shown::Failed(message) => {
                self.view = ResultView::Failed(message.clone());
            }
        }
        if self.tab == ResultsTab::Overview {
            self.load_overview(cx);
        }
        cx.notify();
    }

    /// Show the overview tab for the next result: the sidebar's "Column
    /// overview" runs a query and wants its columns, not its rows.
    pub fn expect_overview(&mut self, cx: &mut Context<Self>) {
        self.tab = ResultsTab::Overview;
        cx.notify();
    }

    /// Summarize the current result's columns, unless that is done or under
    /// way. The query runs again, whole: the overview describes the result,
    /// not the rows the grid kept.
    fn load_overview(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.overview, OverviewState::Idle) {
            return;
        }
        let Some(sql) = self
            .rows_sql
            .clone()
            .filter(|_| matches!(self.view, ResultView::Rows(_)))
        else {
            return;
        };
        if !crate::query::is_subquery(&sql) {
            self.overview = OverviewState::Failed(tr("results.overview.not_query").to_string());
            return;
        }
        // The statement without its `;`, and the closing paren on a line of
        // its own: a trailing `-- note` would otherwise comment it out.
        let relation = match crate::query::single_statement(&sql) {
            Ok(statement) => overview_relation(statement),
            Err(error) => {
                self.overview = OverviewState::Failed(error.to_string());
                return;
            }
        };
        self.overview_request += 1;
        let request = self.overview_request;
        self.overview = OverviewState::Loading;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let label = tr("results.overview.query");
            let result = smol::unblock(move || {
                crate::db::with_connection(|conn| {
                    crate::overview::overview_of(conn, &relation, label)
                })
            })
            .await;
            this.update(cx, |this, cx| {
                if this.overview_request != request {
                    return;
                }
                this.overview = match result {
                    Ok(overview) => OverviewState::Ready(Rc::new(overview)),
                    Err(e) => OverviewState::Failed(e.to_string()),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The current result's query as a relation the chart can wrap, when it
    /// is one: a single `SELECT`-like statement, parenthesized.
    fn chart_relation(&self) -> Option<String> {
        let sql = self
            .rows_sql
            .as_deref()
            .filter(|sql| crate::query::is_subquery(sql))?;
        let statement = crate::query::single_statement(sql).ok()?;
        Some(overview_relation(statement))
    }

    /// The chart's column picks, when there are some the current result
    /// fits: the pick, the `.dash` plot type it draws as, and the `.dash`
    /// blocks that keep it.
    fn chart_dash(&self) -> Option<(&Encoding, &'static str, String)> {
        let ResultView::Rows(result) = &self.view else {
            return None;
        };
        let columns = &result.columns;
        let encoding = self
            .chart_encoding
            .as_ref()
            .filter(|encoding| encoding.applies_to(columns))?;
        let sql = self
            .rows_sql
            .as_deref()
            .filter(|sql| crate::query::is_subquery(sql))?;
        let statement = crate::query::single_statement(sql).ok()?;
        let kind = crate::ui::encoding::dash_kind(
            self.chart_kind,
            encoding.x_is_temporal(columns),
            encoding.series.is_some(),
        );
        let value = encoding.value_name();
        let title = match &encoding.series {
            Some(split) => trf("chart.title.split", &[&value, &encoding.x, split]),
            None => trf("chart.title.by", &[&value, &encoding.x]),
        };
        let text = encoding.dash(statement, kind, &title, encoding.x_is_ordered(columns));
        Some((encoding, kind, text))
    }

    /// Map the result's columns onto the chart, or back to Auto.
    fn set_encoding(&mut self, encoding: Option<Encoding>, cx: &mut Context<Self>) {
        if self.chart_encoding == encoding {
            return;
        }
        self.chart_encoding = encoding;
        self.chart_data = None;
        self.chart_request += 1;
        self.grouped = Grouped::Idle;
        cx.notify();
    }

    /// Group the whole result for `encoding` in DuckDB, running the query
    /// again as the overview does.
    fn load_grouped(
        &mut self,
        encoding: &Encoding,
        columns: &[ColumnMeta],
        cx: &mut Context<Self>,
    ) {
        let Some(relation) = self.chart_relation() else {
            self.grouped = Grouped::Failed(tr("results.overview.not_query").to_string());
            return;
        };
        let sql = encoding.sql(&relation, encoding.x_is_ordered(columns));
        let request = self.chart_request;
        self.grouped = Grouped::Loading;
        cx.spawn(async move |this, cx| {
            let result = smol::unblock(move || {
                crate::db::with_connection(|conn| crate::query::run_of(conn, &sql))
            })
            .await;
            this.update(cx, |this, cx| {
                if this.chart_request != request {
                    return;
                }
                this.grouped = match result {
                    Ok(QueryOutcome::Rows(grouped)) => Grouped::Ready(Rc::new(grouped)),
                    Ok(_) => Grouped::Failed(tr("results.overview.not_query").to_string()),
                    Err(e) => Grouped::Failed(e.to_string()),
                };
                this.chart_data = None;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A time series the grid holds only the start of: average the whole
    /// result in DuckDB, running the query again as the overview does, and
    /// redraw the chart when that lands. Until then, or if it fails, the
    /// chart draws the loaded rows and says so.
    fn load_full_series(&mut self, data: &ChartData, cx: &mut Context<Self>) {
        let Some(relation) = self.chart_relation() else {
            return;
        };
        let Some(full_sql) = data.full_series_sql(&relation) else {
            return;
        };
        let request = self.chart_request;
        cx.spawn(async move |this, cx| {
            let result = smol::unblock(move || {
                crate::db::with_connection(|conn| crate::query::run_of(conn, &full_sql))
            })
            .await;
            this.update(cx, |this, cx| {
                if this.chart_request != request {
                    return;
                }
                let (Ok(QueryOutcome::Rows(buckets)), Some(partial)) = (result, &this.chart_data)
                else {
                    return;
                };
                this.chart_data = Some(Rc::new(partial.with_full_series(buckets)));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The strip of a script's statements: one chip each, marked done,
    /// failed or not run, the shown one selected.
    fn render_script_steps(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.script.is_empty() {
            return None;
        }
        let chips = self.script.iter().enumerate().map(|(ix, entry)| {
            let (icon, status) = match &entry.shown {
                Some(Shown::Rows(result)) => (
                    AssetIconName::CircleCheck,
                    trf("results.script.rows", &[&result.row_count().to_string()]),
                ),
                Some(Shown::Affected { .. }) => (
                    AssetIconName::CircleCheck,
                    tr("results.script.done").to_string(),
                ),
                Some(Shown::Failed(_)) => (
                    AssetIconName::CircleX,
                    tr("results.script.failed").to_string(),
                ),
                None => (
                    AssetIconName::CircleDashed,
                    tr("results.script.skipped").to_string(),
                ),
            };
            Button::new(("script-step", ix))
                .ghost()
                .xsmall()
                .icon(icon)
                .label(format!("{}. {} ({status})", ix + 1, entry.label))
                .tooltip(entry.sql.clone())
                .selected(ix == self.script_selected)
                .disabled(entry.shown.is_none())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.select_step(ix, window, cx);
                }))
        });
        Some(
            h_flex()
                .id("script-steps")
                .w_full()
                .px_3()
                .py_1()
                .gap_1()
                .overflow_x_scroll()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(trf(
                            "results.script.count",
                            &[&self.script.len().to_string()],
                        )),
                )
                .children(chips)
                .into_any_element(),
        )
    }

    pub fn set_explain(
        &mut self,
        result: anyhow::Result<(Vec<String>, u128)>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chart_data = None;
        self.view = match result {
            Ok((lines, elapsed_ms)) => ResultView::Explain { lines, elapsed_ms },
            Err(e) => ResultView::Failed(e.to_string()),
        };
        self.tab = ResultsTab::Table;
        cx.notify();
    }

    pub fn set_profile(
        &mut self,
        result: anyhow::Result<QueryProfile>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chart_data = None;
        self.view = match result {
            Ok(profile) => ResultView::Profile(Rc::new(profile)),
            Err(e) => ResultView::Failed(e.to_string()),
        };
        self.tab = ResultsTab::Table;
        cx.notify();
    }

    fn open_export_dialog(
        &mut self,
        format: ExportFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sql) = self.rows_sql.clone() else {
            return;
        };
        let default_path = match format {
            ExportFormat::Csv => "~/Desktop/export.csv",
            ExportFormat::Parquet => "~/Desktop/export.parquet",
        };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(default_path));
        self.export_input = Some(input.clone());
        let view = cx.entity().downgrade();
        let format_label = match format {
            ExportFormat::Csv => "CSV",
            ExportFormat::Parquet => "Parquet",
        };

        window.open_dialog(cx, move |dialog, _, cx| {
            let confirm_view = view.clone();
            let confirm_sql = sql.clone();
            let exporting = view
                .upgrade()
                .map(|view| view.read(cx).exporting)
                .unwrap_or(false);
            dialog
                .title(trf("dialog.export.title", &[format_label]))
                .w(crate::ui::scale::design(440.))
                .close_button(!exporting)
                .overlay_closable(!exporting)
                .on_cancel({
                    let view = view.clone();
                    move |_, _, cx| {
                        !view
                            .upgrade()
                            .map(|view| view.read(cx).exporting)
                            .unwrap_or(false)
                    }
                })
                .child(
                    v_flex()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(trf("dialog.export.description", &[format_label])),
                        )
                        .child(Input::new(&input)),
                )
                .footer(
                    DialogFooter::new()
                        .gap_2()
                        .child(
                            Button::new("cancel")
                                .outline()
                                .label(tr("common.cancel"))
                                .disabled(exporting)
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("confirm-export")
                                .primary()
                                .label(tr("dialog.export.confirm"))
                                .loading(exporting)
                                .disabled(exporting)
                                .on_click({
                                    let input = input.clone();
                                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                        let path = input.read(cx).value().to_string();
                                        if let Some(view) = confirm_view.upgrade() {
                                            view.update(cx, |this, cx| {
                                                this.run_export(
                                                    confirm_sql.clone(),
                                                    path.clone(),
                                                    format,
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }
                                    }
                                }),
                        ),
                )
        });
    }

    fn run_export(
        &mut self,
        sql: String,
        path: String,
        format: ExportFormat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if path.trim().is_empty() {
            window.push_notification(Notification::error(tr("notify.export.empty_path")), cx);
            return;
        }
        if self.exporting {
            return;
        }
        self.exporting = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let export_sql = sql.clone();
            let export_path = path.clone();
            let result =
                smol::unblock(move || crate::query::export(&export_sql, &export_path, format))
                    .await;
            this.update_in(cx, move |this, window, cx| {
                this.exporting = false;
                window.close_dialog(cx);
                cx.notify();
                match result {
                    Ok(()) => {
                        window.push_notification(
                            Notification::info(trf("notify.export.success", &[&path])),
                            cx,
                        );
                    }
                    Err(e) => {
                        window.push_notification(
                            Notification::error(trf("notify.export.failed", &[&e.to_string()])),
                            cx,
                        );
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn render_header(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let summary = match &self.view {
            ResultView::Rows(result) => {
                let delegate = self.table.read(cx).delegate();
                let total = format_thousands(result.row_count());
                Some(if !delegate.is_filtered() {
                    trf(
                        "results.summary",
                        &[&total, &result.columns.len().to_string()],
                    )
                } else if self.tab == ResultsTab::Table {
                    trf(
                        "results.filter.counts",
                        &[&format_thousands(delegate.visible_count()), &total],
                    )
                } else {
                    tr("results.filter.table_only").to_owned()
                })
            }
            _ => None,
        };
        let has_rows = summary.is_some();

        // The tab bar is the whole header, so its own bottom line runs the
        // panel's width and the selected tab's underline sits on it; a border
        // on a row around it drew a second line a few pixels lower.
        TabBar::new("results-tabs")
            .underline()
            .small()
            .w_full()
            .px_3()
            .selected_index(match self.tab {
                ResultsTab::Table => 0,
                ResultsTab::Chart => 1,
                ResultsTab::Overview => 2,
            })
            .on_click(cx.listener(|this, ix, _, cx| {
                this.tab = match ix {
                    0 => ResultsTab::Table,
                    1 => ResultsTab::Chart,
                    _ => ResultsTab::Overview,
                };
                if this.tab == ResultsTab::Overview {
                    this.load_overview(cx);
                }
                cx.notify();
            }))
            .child(Tab::new().label(tr("results.tab.table")))
            .child(Tab::new().label(tr("results.tab.chart")))
            .child(Tab::new().label(tr("results.tab.overview")))
            .suffix(
                h_flex()
                    .gap_3()
                    .items_center()
                    .when_some(summary, |this, summary| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(summary),
                        )
                    })
                    .child(
                        // A real toolbar, not an h_flex: roving arrow-key focus and
                        // the compact ghost treatment come with it.
                        Toolbar::new("results-export-toolbar")
                            .xsmall()
                            // Hidden, not greyed, without rows to export: two dead
                            // buttons over an empty panel only add noise. Hidden
                            // rather than removed, so the header keeps its height.
                            .when(!has_rows, |this| this.invisible())
                            .child(
                                ToolbarGroup::new("results-export-group")
                                    .gap_1()
                                    .child(
                                        Button::new("export-csv")
                                            .icon(gpui_kit::assets::IconName::Download)
                                            .label(tr("results.export_csv"))
                                            .disabled(!has_rows)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.open_export_dialog(
                                                    ExportFormat::Csv,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new("export-parquet")
                                            .icon(gpui_kit::assets::IconName::Download)
                                            .label(tr("results.export_parquet"))
                                            .disabled(!has_rows)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.open_export_dialog(
                                                    ExportFormat::Parquet,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    ),
                            ),
                    ),
            )
    }

    fn render_table_content(&mut self, cx: &mut Context<Self>) -> AnyElement {
        match &self.view {
            ResultView::Empty => empty_state(
                tr("results.empty.title"),
                Some(tr("results.empty.hint_prefix")),
                cx,
            ),
            ResultView::Running => running_state(cx),
            ResultView::Rows(result) => {
                let truncated = result.truncated;
                v_flex()
                    .key_context("ResultGrid")
                    .on_action(cx.listener(|this, _: &super::FindResult, window, cx| {
                        this.open_find(window, cx)
                    }))
                    .size_full()
                    .when(truncated, |this| {
                        this.child(
                            Alert::warning(
                                "truncated-notice",
                                // The real count: a wide result is cut by the
                                // cell budget well before the row cap.
                                trf(
                                    "results.truncated",
                                    &[&format_thousands(result.row_count())],
                                ),
                            )
                            .banner()
                            .small(),
                        )
                    })
                    .child(
                        h_flex()
                            .flex_1()
                            .min_h_0()
                            .items_stretch()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .relative()
                                    .child(
                                        DataTable::new(&self.table)
                                            .small()
                                            .stripe(true)
                                            .scrollbar_visible(true, false),
                                    )
                                    .child(horizontal_scrollbar(&self.table, cx)),
                            )
                            .children(self.render_details(cx)),
                    )
                    .child(if self.find_open {
                        self.render_find_bar(cx)
                    } else {
                        self.render_filter_bar(cx).into_any_element()
                    })
                    .into_any_element()
            }
            ResultView::Affected { count, elapsed_ms } => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .child(
                    Icon::new(IconName::CircleCheck)
                        .large()
                        .text_color(cx.theme().success),
                )
                .child(div().text_sm().child(trf(
                    "results.affected",
                    &[
                        &count.to_string(),
                        &crate::state::format_duration(*elapsed_ms as i64),
                    ],
                )))
                .into_any_element(),
            ResultView::Failed(message) => div()
                .size_full()
                .p_3()
                .child(
                    Alert::error("query-error", message.clone()).title(tr("results.failed.title")),
                )
                .into_any_element(),
            ResultView::Explain { lines, elapsed_ms } => v_flex()
                .size_full()
                .child(
                    h_flex().px_3().py_2().child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(trf(
                                "results.explain.elapsed",
                                &[&crate::state::format_duration(*elapsed_ms as i64)],
                            )),
                    ),
                )
                .child(
                    v_flex()
                        .id("explain-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .px_3()
                        .pb_3()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .children(lines.iter().map(|line| div().child(line.clone())))
                        .into_any_element(),
                )
                .into_any_element(),
            ResultView::Profile(profile) => render_profile(profile, cx),
        }
    }

    fn render_overview_content(&mut self, cx: &mut Context<Self>) -> AnyElement {
        match (&self.view, &self.overview) {
            (ResultView::Running, _) | (_, OverviewState::Loading) => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .child(
                    Icon::new(IconName::LoaderCircle)
                        .large()
                        .text_color(cx.theme().muted_foreground),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr("results.overview.running")),
                )
                .into_any_element(),
            (_, OverviewState::Failed(message)) => div()
                .size_full()
                .p_3()
                .child(
                    Alert::error("overview-error", message.clone())
                        .title(tr("results.failed.title")),
                )
                .into_any_element(),
            (_, OverviewState::Ready(overview)) => render_overview(overview, cx),
            (_, OverviewState::Idle) => empty_state(tr("results.overview.empty"), None, cx),
        }
    }

    fn render_chart_content(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let result = match &self.view {
            ResultView::Rows(result) => result.clone(),
            ResultView::Running => return running_state(cx),
            _ => {
                return empty_state(
                    tr("results.empty_chart.title"),
                    Some(tr("results.empty.hint_prefix")),
                    cx,
                )
            }
        };
        let encoding = self
            .chart_encoding
            .clone()
            .filter(|encoding| encoding.applies_to(&result.columns));
        // Derived once per result set, and per kind for a pick: walking every
        // row on each frame is what made a large result set unusable in the
        // chart tab.
        let data: Result<Rc<ChartData>, AnyElement> = match (&self.chart_data, &encoding) {
            (Some(data), _) => Ok(data.clone()),
            (None, None) => {
                let data = Rc::new(ChartData::prepare(&result));
                self.chart_data = Some(data.clone());
                self.load_full_series(&data, cx);
                Ok(data)
            }
            (None, Some(encoding)) => match &self.grouped {
                Grouped::Ready(grouped) => {
                    match ChartData::from_encoded(encoding, grouped, self.chart_kind) {
                        Ok(data) => {
                            let data = Rc::new(data);
                            self.chart_data = Some(data.clone());
                            Ok(data)
                        }
                        Err(message) => Err(chart_error(message)),
                    }
                }
                Grouped::Failed(message) => Err(chart_error(message.clone())),
                Grouped::Loading => Err(grouping_state(cx)),
                Grouped::Idle => {
                    self.load_grouped(encoding, &result.columns, cx);
                    Err(grouping_state(cx))
                }
            },
        };
        // Picks need a query to wrap; a `SHOW` or a `PRAGMA` keeps Auto.
        let pickable = self.chart_relation().is_some();
        let plottable = data.as_ref().is_ok_and(|data| data.is_plottable());
        if !pickable && !plottable {
            return match data {
                Ok(data) => ChartPanel::new(data, self.chart_kind).into_any_element(),
                Err(state) => state,
            };
        }

        let kinds = data
            .as_ref()
            .ok()
            .filter(|data| data.is_plottable())
            .map(|data| data.available_kinds());
        let body = match data {
            Ok(data) => ChartPanel::new(data, self.chart_kind).into_any_element(),
            Err(state) => state,
        };
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .px_4()
                    .pt_3()
                    .gap_2()
                    .flex_wrap()
                    .when_some(kinds, |this, kinds| {
                        let selected = kinds
                            .iter()
                            .position(|k| *k == self.chart_kind)
                            .unwrap_or(0);
                        let picker_kinds = kinds.clone();
                        this.child(
                            TabBar::new("chart-kinds")
                                .segmented()
                                .with_size(crate::ui::scale::compact_control())
                                .selected_index(selected)
                                .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                                    if let Some(kind) = picker_kinds.get(*ix) {
                                        this.chart_kind = *kind;
                                        // A pick's chart is prepared per kind,
                                        // from the grouped rows it keeps.
                                        if matches!(this.grouped, Grouped::Ready(_)) {
                                            this.chart_data = None;
                                        }
                                        cx.notify();
                                    }
                                }))
                                .children(kinds.iter().map(|kind| Tab::new().label(kind.label()))),
                        )
                    })
                    .when(pickable, |this| {
                        this.children(self.render_chart_picks(
                            &result.columns,
                            encoding.as_ref(),
                            cx,
                        ))
                    })
                    .when(pickable && encoding.is_some(), |this| {
                        this.child(
                            Button::new("chart-copy-dash")
                                .ghost()
                                .compact()
                                .xsmall()
                                .icon(IconName::Copy)
                                .label(tr("chart.copy_dash"))
                                .tooltip(tr("chart.copy_dash.tooltip"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some((_, _, text)) = this.chart_dash() {
                                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                                        window.push_notification(
                                            Notification::info(tr("notify.chart.dash_copied")),
                                            cx,
                                        );
                                    }
                                })),
                        )
                    }),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    /// The X, Y and Split menus: Auto until one is picked from; then each
    /// changes one part of the pick.
    fn render_chart_picks(
        &self,
        columns: &[ColumnMeta],
        encoding: Option<&Encoding>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(base) = encoding.cloned().or_else(|| Encoding::starting(columns)) else {
            return Vec::new();
        };
        let view = cx.entity().downgrade();
        let item = move |label: String, checked: bool, pick: Option<Encoding>| {
            let view = view.clone();
            PopupMenuItem::new(label)
                .checked(checked)
                .on_click(move |_, _, cx| {
                    if let Some(view) = view.upgrade() {
                        view.update(cx, |this, cx| this.set_encoding(pick.clone(), cx));
                    }
                })
        };
        let button = |id: &'static str, label: String| {
            Button::new(id)
                .ghost()
                .compact()
                .xsmall()
                .label(label)
                .dropdown_caret(true)
        };
        let auto = tr("chart.pick.auto").to_string();
        let columns: Rc<Vec<ColumnMeta>> = Rc::new(columns.to_vec());

        let x_label = encoding.map_or(auto.clone(), |e| e.x.clone());
        let x_menu = {
            let (columns, base, item) = (columns.clone(), base.clone(), item.clone());
            let picked = encoding.map(|e| e.x.clone());
            let auto = auto.clone();
            button("chart-pick-x", trf("chart.pick.x", &[&x_label])).dropdown_menu(
                move |menu, _, _| {
                    let mut menu = menu
                        .scrollable(true)
                        .max_h(px(360.))
                        .item(item(auto.clone(), picked.is_none(), None))
                        .separator();
                    for column in columns.iter() {
                        let mut pick = base.clone();
                        pick.x = column.name.clone();
                        if pick.series.as_deref() == Some(column.name.as_str()) {
                            pick.series = None;
                        }
                        let checked = picked.as_deref() == Some(column.name.as_str());
                        menu = menu.item(item(column.name.clone(), checked, Some(pick)));
                    }
                    menu
                },
            )
        };

        let y_label =
            encoding.map_or_else(|| tr("chart.pick.auto_y").to_string(), |e| e.value_name());
        let y_menu = {
            let (columns, base, item) = (columns.clone(), base.clone(), item.clone());
            let picked = encoding.cloned();
            button("chart-pick-y", trf("chart.pick.y", &[&y_label])).dropdown_menu(
                move |menu, _, _| {
                    let measured = picked.as_ref().and_then(|e| e.y.clone());
                    let counting = picked.as_ref().is_some_and(|e| e.y.is_none());
                    let mut menu = menu.scrollable(true).max_h(px(360.)).item(item(
                        tr("chart.pick.count").to_string(),
                        counting,
                        Some(Encoding {
                            y: None,
                            ..base.clone()
                        }),
                    ));
                    for column in columns.iter().filter(|c| c.kind == ColumnKind::Numeric) {
                        let checked = measured.as_deref() == Some(column.name.as_str());
                        let pick = Encoding {
                            y: Some(column.name.clone()),
                            ..base.clone()
                        };
                        menu = menu.item(item(column.name.clone(), checked, Some(pick)));
                    }
                    // How rows combine means something only for a column.
                    menu = menu.separator();
                    for agg in Aggregate::ALL {
                        let checked = measured.is_some() && base.agg == agg;
                        let pick = Encoding {
                            agg,
                            ..base.clone()
                        };
                        menu = menu.item(
                            item(agg.label().to_string(), checked, Some(pick))
                                .disabled(base.y.is_none()),
                        );
                    }
                    menu
                },
            )
        };

        let split_label = encoding
            .and_then(|e| e.series.clone())
            .unwrap_or_else(|| tr("chart.pick.none").to_string());
        let split_menu = {
            let (columns, base) = (columns.clone(), base.clone());
            let picked = encoding.and_then(|e| e.series.clone());
            button("chart-pick-split", trf("chart.pick.split", &[&split_label])).dropdown_menu(
                move |menu, _, _| {
                    let mut menu = menu.scrollable(true).max_h(px(360.)).item(item(
                        tr("chart.pick.none").to_string(),
                        picked.is_none(),
                        Some(Encoding {
                            series: None,
                            ..base.clone()
                        }),
                    ));
                    for column in columns.iter().filter(|c| c.name != base.x) {
                        let checked = picked.as_deref() == Some(column.name.as_str());
                        let pick = Encoding {
                            series: Some(column.name.clone()),
                            ..base.clone()
                        };
                        menu = menu.item(item(column.name.clone(), checked, Some(pick)));
                    }
                    menu
                },
            )
        };
        Vec::from([
            x_menu.into_any_element(),
            y_menu.into_any_element(),
            split_menu.into_any_element(),
        ])
    }

    /// Show the apply action only while the draft differs from the displayed filter.
    fn render_filter_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let pending = self.filter_input.read(cx).value().trim()
            != self.table.read(cx).delegate().filter.trim();

        h_flex()
            .w_full()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                Input::new(&self.filter_input)
                    .w(crate::ui::scale::design(200.))
                    .cleanable(true)
                    .small(),
            )
            .when(pending, |this| {
                this.child(
                    Button::new("apply-table-filter")
                        .small()
                        .outline()
                        .label(tr("results.filter.apply"))
                        .on_click(cx.listener(|this, _, _, cx| this.apply_filter(cx))),
                )
            })
            .child(
                Button::new("find-in-results")
                    .small()
                    .ghost()
                    .icon(IconName::Search)
                    .label(tr("results.find"))
                    .on_click(cx.listener(|this, _, window, cx| this.open_find(window, cx))),
            )
    }
}

impl Render for ResultsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self
            .find_input
            .read(cx)
            .presentation()
            .placeholder()
            .as_ref()
            != tr("results.find")
        {
            self.find_input.update(cx, |input, cx| {
                input.set_placeholder(tr("results.find"), window, cx)
            });
        }
        let placeholder = tr("results.filter.placeholder");
        if self
            .filter_input
            .read(cx)
            .presentation()
            .placeholder()
            .as_ref()
            != placeholder
        {
            self.filter_input.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx);
            });
        }
        v_flex()
            .relative()
            .size_full()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(crate::ui::tour::anchor(crate::ui::tour::Target::Results))
            .child(self.render_header(cx))
            .children(self.render_script_steps(cx))
            .child(div().flex_1().min_h_0().child(match self.tab {
                ResultsTab::Table => self.render_table_content(cx),
                ResultsTab::Chart => self.render_chart_content(cx),
                ResultsTab::Overview => self.render_overview_content(cx),
            }))
    }
}

fn shown_of(outcome: anyhow::Result<QueryOutcome>) -> Shown {
    match outcome {
        Ok(QueryOutcome::Rows(result)) => Shown::Rows(Arc::new(result)),
        Ok(QueryOutcome::Affected { count, elapsed_ms }) => Shown::Affected { count, elapsed_ms },
        Err(e) => Shown::Failed(e.to_string()),
    }
}

/// A cheap copy: result sets are shared, not duplicated.
fn shown_clone(shown: &Shown) -> Shown {
    match shown {
        Shown::Rows(result) => Shown::Rows(result.clone()),
        Shown::Affected { count, elapsed_ms } => Shown::Affected {
            count: *count,
            elapsed_ms: *elapsed_ms,
        },
        Shown::Failed(message) => Shown::Failed(message.clone()),
    }
}

/// Shared "query running" placeholder, used by both the table and chart tabs.
/// Width of an overview row's name column, and of its distribution.
const OVERVIEW_NAME_WIDTH: f32 = 180.;
const OVERVIEW_CHART_WIDTH: f32 = 168.;
const OVERVIEW_CHART_HEIGHT: f32 = 28.;

/// Every column of a result, one row each: its name and type, how much of it
/// is NULL, how many values it takes, its range, and its shape.
fn render_overview(
    overview: &crate::overview::Overview,
    cx: &mut Context<ResultsPanel>,
) -> AnyElement {
    let rows = overview.row_count.max(0) as u64;
    let lines = overview
        .columns
        .iter()
        .enumerate()
        .map(|(ix, column)| render_overview_column(ix, column, rows, cx))
        .collect::<Vec<_>>();
    v_flex()
        .size_full()
        .child(
            h_flex().px_3().py_2().child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(trf(
                        "results.overview.summary",
                        &[
                            &overview.label,
                            &group_digits(rows),
                            &overview.columns.len().to_string(),
                            &crate::state::format_duration(overview.elapsed_ms as i64),
                        ],
                    )),
            ),
        )
        .child(
            v_flex()
                .id("overview-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px_3()
                .pb_3()
                .children(lines),
        )
        .into_any_element()
}

fn render_overview_column(
    ix: usize,
    column: &crate::overview::ColumnOverview,
    rows: u64,
    cx: &mut Context<ResultsPanel>,
) -> impl IntoElement {
    use crate::overview::Distribution;
    let mono = cx.theme().mono_font_family.clone();
    let muted = cx.theme().muted_foreground;
    let null_pct = (column.null_fraction * 100.0).clamp(0.0, 100.0);
    let range = match (&column.min, &column.max) {
        (Some(min), Some(max)) if min != max => Some(format!("{min} – {max}")),
        (Some(min), _) => Some(min.clone()),
        _ => None,
    };

    let distribution = match &column.distribution {
        Distribution::Bins(bins) => {
            let peak = bins.iter().map(|(_, n)| *n).max().unwrap_or(0).max(1) as f32;
            let width = (OVERVIEW_CHART_WIDTH / bins.len().max(1) as f32 - 1.).max(1.);
            h_flex()
                .w(px(OVERVIEW_CHART_WIDTH))
                .h(px(OVERVIEW_CHART_HEIGHT))
                .flex_none()
                .items_end()
                .gap(px(1.))
                .children(bins.iter().map(|(_, n)| {
                    div()
                        .w(px(width))
                        // A bin with rows stays visible, however small.
                        .h(px(if *n == 0 {
                            0.
                        } else {
                            (OVERVIEW_CHART_HEIGHT * *n as f32 / peak).max(2.)
                        }))
                        .bg(cx.theme().primary.opacity(0.7))
                }))
                .into_any_element()
        }
        Distribution::Top(values) => {
            let estimated = values.iter().all(|(_, n)| n.is_none());
            v_flex()
                .w(px(OVERVIEW_CHART_WIDTH))
                .flex_none()
                .gap(px(2.))
                .when(estimated, |this| {
                    this.child(
                        div()
                            .text_color(muted)
                            .child(tr("results.overview.estimated")),
                    )
                })
                .children(values.iter().enumerate().map(|(rank, (value, n))| {
                    let share = n.map(|n| n as f32 / rows.max(1) as f32).unwrap_or(0.);
                    h_flex()
                        .id(("overview-top", ix * 16 + rank))
                        .w_full()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .relative()
                                .child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .bottom_0()
                                        .left_0()
                                        .w(relative(share))
                                        .bg(cx.theme().primary.opacity(0.15)),
                                )
                                .child(div().px_1().truncate().child(value.clone())),
                        )
                        .when_some(*n, |this, n| {
                            this.child(
                                div()
                                    .flex_none()
                                    .text_color(muted)
                                    .child(format!("{:.0}%", share * 100.)),
                            )
                            .tooltip(move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(group_digits(n))
                                    .build(window, cx)
                            })
                        })
                }))
                .into_any_element()
        }
        Distribution::None => div()
            .w(px(OVERVIEW_CHART_WIDTH))
            .flex_none()
            .into_any_element(),
    };

    h_flex()
        .id(("overview-column", ix))
        .w_full()
        .py_2()
        .gap_4()
        .items_center()
        .border_b_1()
        .border_color(cx.theme().border)
        .text_xs()
        .child(
            v_flex()
                .w(px(OVERVIEW_NAME_WIDTH))
                .flex_none()
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .truncate()
                        .child(column.name.clone()),
                )
                .child(
                    div()
                        .font_family(mono.clone())
                        .text_color(muted)
                        .truncate()
                        .child(column.data_type.clone()),
                ),
        )
        .child(
            v_flex()
                .w(px(96.))
                .flex_none()
                .gap_1()
                .child(
                    div()
                        .when(null_pct > 0., |d| d.text_color(cx.theme().warning))
                        .when(null_pct == 0., |d| d.text_color(muted))
                        .child(trf("results.overview.nulls", &[&format!("{null_pct:.1}%")])),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(4.))
                        .rounded_sm()
                        .bg(cx.theme().border)
                        .child(
                            div()
                                .h_full()
                                .rounded_sm()
                                .w(relative((null_pct / 100.) as f32))
                                .bg(cx.theme().warning),
                        ),
                ),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .text_color(muted)
                .child(div().child(trf(
                    "results.overview.distinct",
                    &[&group_digits(column.approx_unique.max(0) as u64)],
                )))
                .when_some(range, |this, range| {
                    this.child(
                        div()
                            .font_family(mono.clone())
                            .text_color(cx.theme().foreground)
                            .truncate()
                            .child(range),
                    )
                })
                .when_some(column.median.clone(), |this, median| {
                    this.child(
                        div()
                            .font_family(mono.clone())
                            .truncate()
                            .child(trf("results.overview.median", &[&median])),
                    )
                }),
        )
        .child(distribution)
}

/// Widest a time bar gets: the operator that took every second of the query.
const PROFILE_BAR_WIDTH: f32 = 96.;
/// How far each level of the plan tree is indented.
const PROFILE_INDENT: f32 = 16.;
/// An estimate this many times off the real row count, either way, is
/// flagged: that is the size of miss that makes a join build on the
/// wrong side.
const MISESTIMATE_FACTOR: f64 = 10.;

/// The plan tree, one line per operator: its own time as a share of the
/// query, the rows it produced against the optimizer's estimate, and what
/// it did (filters, keys, projections) beneath.
fn render_profile(profile: &QueryProfile, cx: &mut Context<ResultsPanel>) -> AnyElement {
    let mut lines = Vec::new();
    for root in &profile.roots {
        flatten_plan(root, 0, &mut lines);
    }
    let total = profile.operator_seconds.max(f64::EPSILON);
    let hottest = profile.hottest().map(|n| n as *const PlanNode);
    let hottest_label = profile.hottest().map(|n| {
        trf(
            "results.profile.hottest",
            &[&n.name, &crate::query::format_seconds(n.seconds)],
        )
    });

    let rows = lines.into_iter().enumerate().map(|(ix, (depth, node))| {
        let share = (node.seconds / total).clamp(0., 1.) as f32;
        let is_hottest = hottest == Some(node as *const PlanNode);
        let bar_color = if is_hottest {
            cx.theme().danger
        } else {
            cx.theme().primary
        };
        let misestimated = node.estimated.is_some_and(|est| {
            let (a, b) = (est.max(1) as f64, node.rows.max(1) as f64);
            a / b > MISESTIMATE_FACTOR || b / a > MISESTIMATE_FACTOR
        });
        v_flex()
            .id(("profile-node", ix))
            .py_1()
            .pl(px(depth as f32 * PROFILE_INDENT))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        div()
                            .w(px(PROFILE_BAR_WIDTH))
                            .h(px(6.))
                            .flex_none()
                            .rounded_sm()
                            .bg(cx.theme().border)
                            .child(
                                div()
                                    .h_full()
                                    .rounded_sm()
                                    .w(px(PROFILE_BAR_WIDTH * share))
                                    .bg(bar_color),
                            ),
                    )
                    .child(
                        div()
                            .w(px(64.))
                            .flex_none()
                            .text_right()
                            .when(is_hottest, |d| d.text_color(cx.theme().danger))
                            .child(crate::query::format_seconds(node.seconds)),
                    )
                    .child(
                        div()
                            .font_semibold()
                            .when(is_hottest, |d| d.text_color(cx.theme().danger))
                            .child(node.name.clone()),
                    )
                    .child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child(trf("results.profile.rows", &[&group_digits(node.rows)])),
                    )
                    .when_some(node.estimated, |row, est| {
                        row.child(
                            div()
                                .id(("profile-est", ix))
                                .text_color(if misestimated {
                                    cx.theme().warning
                                } else {
                                    cx.theme().muted_foreground
                                })
                                .child(trf("results.profile.estimated", &[&group_digits(est)]))
                                .when(misestimated, |d| {
                                    d.tooltip(|window, cx| {
                                        gpui_kit::component::tooltip::Tooltip::new(tr(
                                            "results.profile.misestimate",
                                        ))
                                        .build(window, cx)
                                    })
                                }),
                        )
                    }),
            )
            .children(node.details.iter().map(|(key, value)| {
                div()
                    .pl(px(PROFILE_BAR_WIDTH + 64. + 24.))
                    .text_color(cx.theme().muted_foreground)
                    .truncate()
                    .child(format!("{key}: {}", value.replace('\n', " ")))
            }))
    });

    v_flex()
        .size_full()
        .child(
            h_flex()
                .px_3()
                .py_2()
                .gap_3()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(trf(
                    "results.profile.summary",
                    &[
                        &crate::state::format_duration(profile.elapsed_ms as i64),
                        &crate::query::format_seconds(profile.operator_seconds),
                    ],
                ))
                .when_some(hottest_label, |row, label| {
                    row.child(div().text_color(cx.theme().danger).child(label))
                }),
        )
        .child(
            v_flex()
                .id("profile-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px_3()
                .pb_3()
                .font_family(cx.theme().mono_font_family.clone())
                .text_xs()
                .children(rows),
        )
        .into_any_element()
}

/// The plan in reading order, each operator with its depth in the tree.
fn flatten_plan<'a>(node: &'a PlanNode, depth: usize, out: &mut Vec<(usize, &'a PlanNode)>) {
    out.push((depth, node));
    for child in &node.children {
        flatten_plan(child, depth + 1, out);
    }
}

/// `1234567` → `1,234,567`.
fn group_digits(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (ix, ch) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// The chart tab while DuckDB groups the whole result for a pick.
fn grouping_state(cx: &mut Context<ResultsPanel>) -> AnyElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .child(
            Icon::new(IconName::LoaderCircle)
                .large()
                .text_color(cx.theme().muted_foreground),
        )
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr("chart.pick.grouping")),
        )
        .into_any_element()
}

/// Why a pick cannot be drawn, under the menus that can change it.
fn chart_error(message: String) -> AnyElement {
    div()
        .size_full()
        .p_3()
        .child(Alert::error("chart-error", message).title(tr("results.failed.title")))
        .into_any_element()
}

fn running_state(cx: &mut Context<ResultsPanel>) -> AnyElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .child(
            Icon::new(IconName::LoaderCircle)
                .large()
                .text_color(cx.theme().muted_foreground),
        )
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(tr("results.running")),
        )
        .into_any_element()
}

fn empty_state(title: &str, subtitle: Option<&str>, cx: &mut Context<ResultsPanel>) -> AnyElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .child(
            Icon::new(IconName::Inbox)
                .large()
                // Deliberately faded: the icon is decoration, not information.
                .text_color(cx.theme().muted_foreground.alpha(0.5)),
        )
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .child(title.to_string()),
        )
        .when_some(subtitle, |this, subtitle| {
            this.child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(subtitle.to_string()),
                    )
                    .children(
                        Keystroke::parse_with_os(RUN_QUERY_KEYSTROKE, cx.platform_info().os)
                            .ok()
                            .map(|k| Kbd::new(k).into_any_element()),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("results.empty.hint_suffix")),
                    ),
            )
        })
        .into_any_element()
}

fn format_thousands(n: usize) -> String {
    let mut s = n.to_string();
    let mut out = String::new();
    while s.len() > 3 {
        let split = s.len() - 3;
        out = format!(",{}{}", &s[split..], out);
        s.truncate(split);
    }
    format!("{s}{out}")
}

#[cfg(test)]
mod tests {
    use super::{
        filter_row_indices, fit_column_width, overview_relation, ResultTableDelegate,
        MAX_FIT_WIDTH, MIN_FIT_WIDTH,
    };
    use crate::query::{ColumnKind, ColumnMeta, QueryResult};
    use gpui_kit::component::table::ColumnSort;
    use std::sync::Arc;

    #[test]
    fn numeric_sort_orders_infinities_and_keeps_nulls_last() {
        let result = QueryResult {
            columns: vec![ColumnMeta {
                name: "n".into(),
                duck_type: "DOUBLE".into(),
                kind: ColumnKind::Numeric,
            }],
            rows: ["10", "-inf", "NULL", "2", "inf", "-1"]
                .into_iter()
                .map(|n| vec![n.into()])
                .collect(),
            elapsed_ms: 0,
            truncated: false,
        };
        assert_eq!(
            super::sorted_rows(&result, 0, ColumnSort::Ascending),
            [1, 5, 3, 0, 4, 2]
        );
        assert_eq!(
            super::sorted_rows(&result, 0, ColumnSort::Descending),
            [4, 0, 3, 5, 1, 2]
        );
    }

    #[gpui_kit::test]
    fn table_filter_can_be_applied_by_click_or_enter_and_cleared(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::component::{Theme, ThemeMode};
        use gpui_kit::test::TestWindowExt;
        use gpui_kit::AppContext;

        let (window, panel) = cx.update(|cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| super::ResultsPanel::new(window, cx))
            })
            .unwrap()
        });
        let rows = |cx: &gpui_kit::App| panel.read(cx).table.read(cx).delegate().visible_count();
        cx.update_window(window, |_, window, cx| {
            let result = QueryResult {
                columns: vec![ColumnMeta {
                    name: "channel".into(),
                    duck_type: "VARCHAR".into(),
                    kind: ColumnKind::Text,
                }],
                rows: vec![vec!["Mobile".into()], vec!["Web".into()]],
                elapsed_ms: 0,
                truncated: false,
            };
            panel.update(cx, |panel, cx| {
                panel.show(
                    &super::Shown::Rows(Arc::new(result)),
                    "SELECT channel",
                    window,
                    cx,
                );
                panel
                    .filter_input
                    .update(cx, |input, cx| input.focus(window, cx));
            });
            window.render_frame(cx);
            window.input("Web", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(rows(cx), 2);
            window.click("apply-table-filter", cx);
            assert_eq!(rows(cx), 1);
            window.render_frame(cx);
            assert!(window.try_find("apply-table-filter").is_none());
            panel
                .read(cx)
                .filter_input
                .clone()
                .update(cx, |input, cx| input.focus(window, cx));
            window.press("end", cx);
            window.input("x", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            assert_eq!(rows(cx), 0);
            window.click("clean", cx);
        })
        .unwrap();
        cx.update(|cx| assert_eq!(rows(cx), 2));
    }

    #[test]
    fn a_sorted_result_keeps_the_filter_and_a_new_result_drops_the_sort() {
        let column = |name: &str, kind| ColumnMeta {
            name: name.into(),
            duck_type: String::new(),
            kind,
        };
        let result = || {
            Arc::new(QueryResult {
                columns: vec![
                    column("name", ColumnKind::Text),
                    column("n", ColumnKind::Numeric),
                ],
                rows: [["web", "10"], ["app", "9"], ["web2", "100"]]
                    .iter()
                    .map(|row| row.iter().map(|cell| cell.to_string()).collect())
                    .collect(),
                elapsed_ms: 0,
                truncated: false,
            })
        };
        let shown = |table: &ResultTableDelegate| {
            (0..table.visible_count())
                .map(|row| table.source_row(row))
                .collect::<Vec<_>>()
        };
        let mut table = ResultTableDelegate::new();
        table.set_result(result());
        table.sort = Some((1, ColumnSort::Descending));
        table.resort();
        assert_eq!(shown(&table), [2, 0, 1]);
        table.set_filter("web".into());
        assert_eq!(shown(&table), [2, 0]);
        table.set_result(result());
        assert_eq!(shown(&table), [0, 1, 2]);
    }

    #[test]
    fn a_copied_row_and_column_follow_the_rows_shown() {
        let column = |name: &str, kind| ColumnMeta {
            name: name.into(),
            duck_type: String::new(),
            kind,
        };
        let mut table = ResultTableDelegate::new();
        table.set_result(Arc::new(QueryResult {
            columns: vec![
                column("name", ColumnKind::Text),
                column("n", ColumnKind::Numeric),
            ],
            rows: [["web", "10"], ["app", "9"], ["web2", "100"]]
                .iter()
                .map(|row| row.iter().map(|cell| cell.to_string()).collect())
                .collect(),
            elapsed_ms: 0,
            truncated: false,
        }));
        table.sort = Some((1, ColumnSort::Descending));
        table.resort();
        table.set_filter("web".into());
        assert_eq!(table.row_text(0), "web2	100");
        assert_eq!(
            table.column_text(0),
            "web2
web"
        );
        assert_eq!(table.cell(1, 1), "10");
    }

    #[test]
    fn an_overview_reads_a_statement_that_ends_in_a_comment() {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        for sql in [
            "SELECT 1 AS n -- latest",
            "SELECT 1 AS n; -- latest",
            "-- why\nSELECT 1 AS n",
        ] {
            let statement = crate::query::single_statement(sql).unwrap();
            let relation = overview_relation(statement);
            assert!(
                crate::overview::overview_of(&conn, &relation, "query").is_ok(),
                "{sql}"
            );
        }
    }

    fn rows() -> Vec<Vec<String>> {
        vec![
            vec!["2026-09-09".into(), "数码配件".into(), "1884201.40".into()],
            vec!["2026-09-09".into(), "生鲜食品".into(), "1402880.05".into()],
            vec!["2026-09-08".into(), "美妆个护".into(), "996447.12".into()],
        ]
    }

    #[test]
    fn empty_filter_is_unfiltered() {
        assert_eq!(filter_row_indices(&rows(), ""), None);
        assert_eq!(filter_row_indices(&rows(), "   "), None);
    }

    #[test]
    fn matches_any_cell_case_insensitively() {
        assert_eq!(filter_row_indices(&rows(), "数码"), Some(vec![0]));
        assert_eq!(filter_row_indices(&rows(), "2026-09-09"), Some(vec![0, 1]));
        assert_eq!(filter_row_indices(&rows(), "NULL"), Some(vec![]));
        // Case-insensitive on latin text.
        let latin = vec![vec!["Alpha".into()], vec!["beta".into()]];
        assert_eq!(filter_row_indices(&latin, "ALPHA"), Some(vec![0]));
        assert_eq!(filter_row_indices(&latin, "Eta"), Some(vec![1]));
    }

    #[test]
    fn preserves_source_order_and_indices() {
        let mapped = filter_row_indices(&rows(), "2026").unwrap();
        assert_eq!(mapped, vec![0, 1, 2]);
    }

    #[test]
    fn fitted_width_grows_with_content_and_counts_wide_characters_double() {
        let rows = rows();
        let date = fit_column_width("date", &rows, 0, 0.);
        let category = fit_column_width("category", &rows, 1, 0.);
        // "2026-09-09" is 10 narrow columns; "数码配件" is 4 wide ones, 8 columns.
        assert!(date > MIN_FIT_WIDTH, "{date}");
        assert!(category < date, "{category} vs {date}");
        assert_eq!(fit_column_width("a", &rows, 1, 30.), category + 30.);
    }

    #[test]
    fn fitted_width_stays_within_bounds() {
        let rows = vec![vec!["x".into(), "y".repeat(500)]];
        assert_eq!(fit_column_width("n", &rows, 0, 0.), MIN_FIT_WIDTH);
        assert_eq!(fit_column_width("n", &rows, 1, 0.), MAX_FIT_WIDTH);
        // The header alone can widen a column of short values.
        assert!(fit_column_width("a_rather_long_header", &rows, 0, 0.) > MIN_FIT_WIDTH);
    }
}

#[cfg(test)]
mod profile_render_tests {
    use gpui_kit::component::{Theme, ThemeMode};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        px, size, AppContext, Bounds, Point, TestAppContext, WindowBounds, WindowOptions,
    };

    use super::ResultsPanel;

    /// A real profile paints, and the panel's state summary — what
    /// `ducklocal open --state` hands an agent — carries every operator.
    #[gpui_kit::test]
    fn a_profile_paints_and_reports_every_operator(cx: &mut TestAppContext) {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE t AS SELECT range AS i, range % 7 AS g FROM range(50000)")
            .unwrap();
        let profile = crate::query::profile_of(
            &conn,
            "SELECT g, count(*) FROM t WHERE i > 10 GROUP BY g ORDER BY g",
        )
        .unwrap();
        fn count(node: &crate::query::PlanNode) -> usize {
            1 + node.children.iter().map(count).sum::<usize>()
        }
        let operators: usize = profile.roots.iter().map(count).sum();

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        let (window, panel) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: Point::default(),
                            size: size(px(1024.), px(600.)),
                        })),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| cx.new(|cx| ResultsPanel::new(window, cx)),
                )
            })
            .expect("open test window");

        cx.update_window(window, |_, window, cx| {
            panel.update(cx, |panel, cx| panel.set_profile(Ok(profile), window, cx));
            // Paints the tree: bars, estimates, details, the hottest line.
            window.render_frame(cx);
            let summary = panel.read(cx).summary();
            assert_eq!(summary["status"], "profile");
            fn count_json(node: &serde_json::Value) -> usize {
                1 + node["children"]
                    .as_array()
                    .map_or(0, |c| c.iter().map(count_json).sum())
            }
            let plan = summary["plan"].as_array().unwrap();
            assert_eq!(plan.iter().map(count_json).sum::<usize>(), operators);
        })
        .unwrap();
    }

    /// A real overview paints every shape of column: bins, counted and
    /// estimated common values, and a nested column with nothing to draw.
    #[gpui_kit::test]
    fn an_overview_paints_every_kind_of_column(cx: &mut TestAppContext) {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE t AS SELECT range AS id, range % 3 = 0 AS flag, \
             ['a', 'b'][range % 2 + 1] AS s, [range] AS l, \
             CASE WHEN range % 5 = 0 THEN NULL ELSE DATE '2026-01-01' + CAST(range AS INTEGER) END AS d \
             FROM range(20000)",
        )
        .unwrap();
        let overview = crate::overview::overview_of(&conn, "t", "t").unwrap();

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        let (window, panel) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: Point::default(),
                            size: size(px(1024.), px(600.)),
                        })),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| cx.new(|cx| ResultsPanel::new(window, cx)),
                )
            })
            .expect("open test window");
        cx.update_window(window, |_, window, cx| {
            panel.update(cx, |panel, cx| {
                panel.tab = super::ResultsTab::Overview;
                panel.overview = super::OverviewState::Ready(std::rc::Rc::new(overview));
                cx.notify();
            });
            window.render_frame(cx);
        })
        .unwrap();
    }
}
