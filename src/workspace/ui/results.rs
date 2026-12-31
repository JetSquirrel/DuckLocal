//! Results panel below the editor: 结果 / 图表 tabs, the data table, status
//! messages for affected rows and EXPLAIN output, error alerts, and the CSV /
//! Parquet export dialog.

use std::rc::Rc;

use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{self, Input, InputEvent, InputState};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::table::{
    Column, ColumnSort, DataTable, TableDelegate, TableEvent, TableState,
};
use gpui_kit::component::toolbar::{Toolbar, ToolbarGroup};
use gpui_kit::component::{
    h_flex, v_flex, ActiveTheme, Disableable, Icon, IconName, Selectable, Sizable, StyledExt,
    WindowExt,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::TestSupportExt as _;
use gpui_kit::*;

use crate::compute::query::{
    ColumnKind, ColumnMeta, Explained, ExportFormat, PlanNode, QueryOutcome, QueryProfile,
    QueryResult,
};
use crate::i18n::{tr, trf};
use crate::workspace::ui::cell_copy::{self, CopyFormat};
use crate::workspace::ui::cell_range::{as_tsv, CellRange, Step};
use crate::workspace::ui::cell_stats::{self, CellStats};
use crate::workspace::ui::chart::{parse_number, ChartData, ChartKind, ChartPanel};
use crate::workspace::ui::column_overview::{ColumnBeside, ColumnOverviewPanel};
use crate::workspace::ui::encoding::{Aggregate, Encoding};
use crate::workspace::ui::past_runs::PastRuns;
use crate::workspace::ui::result_filter::{self, Condition};
use crate::workspace::ui::RUN_QUERY_KEYSTROKE;
use gpui_kit::assets::IconName as AssetIconName;

/// Key context of the results table, around the component's own.
const TABLE_KEY_CONTEXT: &str = "ResultsTable";

/// Moves the selected cell, or with `extend` the far corner of the selection.
#[derive(Clone, Action, PartialEq, Eq, serde::Deserialize)]
#[action(namespace = ducklocal, no_json)]
struct MoveCell {
    step: Step,
    extend: bool,
}

/// Bound after the component's keys, which select whole rows.
pub(super) fn bindings(cx: &App) -> Vec<KeyBinding> {
    let table = format!("{TABLE_KEY_CONTEXT} > DataTable");
    let steps = [
        ("up", Step::Up),
        ("down", Step::Down),
        ("left", Step::Left),
        ("right", Step::Right),
        ("home", Step::RowStart),
        ("end", Step::RowEnd),
        ("pageup", Step::PageUp),
        ("pagedown", Step::PageDown),
    ];
    let mut keys = Vec::new();
    for (key, step) in steps {
        for (keys_pressed, extend) in [(key.to_string(), false), (format!("shift-{key}"), true)] {
            let action = MoveCell { step, extend };
            keys.push(super::bind(&keys_pressed, action, Some(&table), cx));
        }
    }
    // The Edit menu's own actions, so its items work on the table too.
    keys.push(super::bind("secondary-c", input::Copy, Some(&table), cx));
    keys.push(super::bind(
        "secondary-a",
        input::SelectAll,
        Some(&table),
        cx,
    ));
    keys
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResultsTab {
    Table,
    Chart,
    Overview,
    Plan,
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
    Rows(Rc<QueryResult>),
    Affected { count: u64, elapsed_ms: u128 },
    Failed(String),
}

/// What the plan tab shows: of the statement at the cursor, and not of the
/// result, which stays as it is under the other tabs.
pub(crate) enum PlanView {
    /// There was no statement to plan.
    Empty,
    /// Run is set to a remote target, whose plan this machine cannot tell.
    RemoteOnly,
    Running,
    /// The plan as estimated; the query did not run.
    Explained(Rc<Explained>),
    /// The plan as it ran, with what each operator cost.
    Profiled(Rc<QueryProfile>),
    Failed(String),
}

/// The plan tab asks for a plan. Whoever holds the editor answers with
/// [`ResultsPanel::start_plan`] and [`ResultsPanel::set_plan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlanRequest {
    Explain,
    Profile,
}

impl EventEmitter<PlanRequest> for ResultsPanel {}

/// What one statement of a run script left to show.
#[derive(Clone)]
enum Shown {
    Rows(Rc<QueryResult>),
    Affected { count: u64, elapsed_ms: u128 },
    Failed(String),
}

/// One statement of the last run script, as the step strip shows it.
#[derive(Clone)]
struct ScriptEntry {
    label: SharedString,
    /// The statement's own text: exports re-run it, not the whole script.
    sql: String,
    /// `None` for a statement an earlier failure kept from running.
    shown: Option<Shown>,
}

/// A run as the panel showed it, to show again.
struct Run {
    /// Its entry in the history, once that is written.
    history_id: Option<i64>,
    /// The wall clock when it finished, `14:32`.
    at: String,
    sql: String,
    /// The whole run's, for a run of one statement; `script` has several's.
    shown: Option<Shown>,
    script: Vec<ScriptEntry>,
    script_selected: usize,
    execution: Option<crate::compute::execution::Execution>,
    placement: Option<Placement>,
}

impl Run {
    /// What the run opened on.
    fn opened_on(&self) -> Option<&Shown> {
        match self.script.get(self.script_selected) {
            Some(entry) => entry.shown.as_ref(),
            None => self.shown.as_ref(),
        }
    }

    /// The result sets it holds.
    fn results(&self) -> impl Iterator<Item = &Rc<QueryResult>> {
        self.script
            .iter()
            .filter_map(|entry| entry.shown.as_ref())
            .chain(&self.shown)
            .filter_map(|shown| match shown {
                Shown::Rows(result) => Some(result),
                _ => None,
            })
    }

    /// `14:32 · SELECT … (120 rows)`.
    fn label(&self) -> String {
        let sql = crate::compute::script::summary(&self.sql, STEP_LABEL_CHARS);
        let outcome = match self.opened_on() {
            Some(Shown::Rows(result)) => trf(
                "results.script.rows",
                &[&group_digits(result.row_count() as u64)],
            ),
            Some(Shown::Failed(_)) => tr("results.script.failed").to_string(),
            _ => tr("results.script.done").to_string(),
        };
        format!("{} · {sql} ({outcome})", self.at)
    }
}

/// Roughly what `result`'s rows take in memory: a `String` a cell and, from
/// the first rows, its text.
fn approximate_bytes(result: &QueryResult) -> usize {
    let sample = &result.rows[..result.rows.len().min(FIT_SAMPLE_ROWS)];
    let sampled: usize = sample
        .iter()
        .flatten()
        .map(|cell| std::mem::size_of::<String>() + cell.len())
        .sum();
    sampled / sample.len().max(1) * result.rows.len()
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
    let unit = f32::from(crate::workspace::ui::scale::design(1.));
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
/// A chart's picks over the statement they draw, as what writes the `.dash`
/// blocks that keep the chart — under whichever name the dashboard they go
/// into has free.
struct ChartDash {
    encoding: Encoding,
    statement: String,
    /// The `.dash` plot type the pick draws as.
    kind: &'static str,
    title: String,
    ordered: bool,
}

impl ChartDash {
    /// What the blocks are called when nothing else needs the name: on the
    /// clipboard, and in a dashboard that has no `chart` yet.
    const NAME: &'static str = "chart";

    fn text(&self, name: &str) -> String {
        self.encoding
            .dash(name, &self.statement, self.kind, &self.title, self.ordered)
    }
}

fn overview_relation(statement: &str) -> String {
    format!("(\n{statement}\n)")
}

fn filter_row_indices(rows: &[Vec<String>], filter: &str) -> Option<Vec<usize>> {
    let needle = filter.trim().to_lowercase();
    if needle.is_empty() {
        return None;
    }
    let needle_is_ascii = needle.is_ascii();
    Some(
        rows.iter()
            .enumerate()
            .filter_map(|(ix, row)| {
                row.iter()
                    .any(|cell| cell_matches(cell, &needle, needle_is_ascii))
                    .then_some(ix)
            })
            .collect(),
    )
}

/// Case-insensitive substring test against an already-lowercased needle.
///
/// The ASCII path allocates nothing, which matters because this runs once per
/// cell of the whole result set every time the filter changes. Unicode
/// lowercasing of ASCII is plain ASCII lowercasing, so the two paths agree;
/// anything non-ASCII on either side takes the allocating fallback so that
/// case folding stays correct.
fn cell_matches(cell: &str, needle_lower: &str, needle_is_ascii: bool) -> bool {
    if needle_is_ascii && cell.is_ascii() {
        let haystack = cell.as_bytes();
        let needle = needle_lower.as_bytes();
        haystack.len() >= needle.len()
            && haystack
                .windows(needle.len())
                .any(|window| window.eq_ignore_ascii_case(needle))
    } else {
        cell.to_lowercase().contains(needle_lower)
    }
}

/// Test-only accessor for the perf probe harness.
#[cfg(test)]
pub fn filter_row_indices_probe(rows: &[Vec<String>], filter: &str) -> Option<Vec<usize>> {
    filter_row_indices(rows, filter)
}

/// Integer and fixed-point cells are printed as plain decimals. When two
/// such values round to the same float, compare their magnitudes exactly.
/// This also handles unsigned values beyond i128 without allocating.
fn compare_fixed(a: &str, b: &str) -> std::cmp::Ordering {
    fn magnitude(value: &str) -> (usize, &str, &str) {
        let unsigned = value.trim_start_matches(['-', '+']);
        let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
        let whole = whole.trim_start_matches('0');
        (whole.len(), whole, fraction.trim_end_matches('0'))
    }
    let order = magnitude(a).cmp(&magnitude(b));
    if a.starts_with('-') {
        order.reverse()
    } else {
        order
    }
}

/// The rows of `result` ordered by column `col`: numerically for a number
/// column, as text otherwise — ISO dates and times sort right as text. NULL
/// sorts last either way, and equal cells keep the query's order.
pub(crate) fn sorted_rows(result: &QueryResult, col: usize, sort: ColumnSort) -> Vec<usize> {
    use std::cmp::Ordering;
    if sort == ColumnSort::Default {
        return (0..result.rows.len()).collect();
    }
    let numeric = result
        .columns
        .get(col)
        .is_some_and(|c| c.kind == ColumnKind::Numeric);
    let fixed = result.columns.get(col).is_some_and(|c| {
        ["Int", "UInt", "Decimal"]
            .iter()
            .any(|prefix| c.duck_type.starts_with(prefix))
            || c.duck_type.ends_with("INT")
    });
    let mut keys: Vec<_> = result
        .rows
        .iter()
        .enumerate()
        .map(|(ix, row)| {
            let cell = row
                .get(col)
                .map(String::as_str)
                .filter(|&s| s != "NULL" || result.text_nulls.contains(&(ix, col)));
            let number = if numeric {
                cell.and_then(|s| s.parse::<f64>().ok().or_else(|| parse_number(s)))
            } else {
                None
            };
            (ix, cell, number)
        })
        .collect();
    keys.sort_by(|a, b| {
        let (Some(x), Some(y)) = (a.1, b.1) else {
            return b.1.is_some().cmp(&a.1.is_some());
        };
        let order = match (a.2, b.2) {
            (Some(n), Some(m))
                if fixed && n.to_bits() == m.to_bits() && n.is_finite() && x != y =>
            {
                compare_fixed(x, y)
            }
            (Some(n), Some(m)) => n.total_cmp(&m),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => x.cmp(y),
        };
        if sort == ColumnSort::Descending {
            order.reverse()
        } else {
            order
        }
    });
    keys.into_iter().map(|(ix, _, _)| ix).collect()
}

fn cell_index(row: usize, column: usize, columns: usize) -> usize {
    row * columns + column
}

pub struct ResultTableDelegate {
    /// All columns the table sees: the leading `#` row-number column plus the
    /// query's data columns. The order is a contract, not a preference —
    /// `data_col` subtracts the leading column back out, so data access
    /// always speaks in source column indices.
    columns: Vec<Column>,
    /// The result set, shared with the owning panel rather than copied — a
    /// full row set can be hundreds of megabytes. Filtering never mutates it.
    result: Option<Rc<QueryResult>>,
    filter: String,
    /// Values picked from the cells, on top of the filter's text.
    conditions: Vec<Condition>,
    /// Visible row -> source row. `None` = unfiltered (identity mapping).
    filtered: Option<Vec<usize>>,
    /// The data column a header click sorted, and which way.
    sort: Option<(usize, ColumnSort)>,
    /// All source rows in the active sort's order, keyed by `(col, sort)`,
    /// so changing the filter under a sort does not re-sort from scratch.
    sorted_order: Option<((usize, ColumnSort), Vec<usize>)>,
    /// The visible rows in sorted order when both a sort and a filter are
    /// active. `None` when unfiltered (use `sorted_order`) or unsorted.
    sorted: Option<Vec<usize>>,
    /// The (visible row, column) under the pointer: the one cell that gets a
    /// copy button. See `render_td`.
    hovered: Option<(usize, usize)>,
    /// The cells selected, as (visible row, column).
    selection: Option<CellRange>,
    /// The selection's numbers: added up when it changes, not every frame.
    stats: Option<CellStats>,
    /// The pointer is down and the selection follows it.
    dragging: Option<Dragging>,
}

/// What a drag selects: the cells it crosses, or — begun on the row numbers —
/// the whole of each row.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Dragging {
    Cells,
    Rows,
}

impl ResultTableDelegate {
    pub(crate) fn new() -> Self {
        Self {
            columns: Vec::new(),
            result: None,
            filter: String::new(),
            conditions: Vec::new(),
            filtered: None,
            sort: None,
            sorted_order: None,
            sorted: None,
            hovered: None,
            selection: None,
            stats: None,
            dragging: None,
        }
    }

    /// The columns a selection can cover: all but the row numbers. `None`
    /// when there is nothing to select.
    fn selectable_columns(&self) -> Option<std::ops::RangeInclusive<usize>> {
        (self.columns.len() > LEADING_COLUMNS && self.visible_count() > 0)
            .then(|| LEADING_COLUMNS..=self.columns.len() - 1)
    }

    /// The selection once the pointer, down for a `drag`, is on `row`, `col`,
    /// beginning at `anchor` or, without one, there.
    fn reach(
        &self,
        drag: Dragging,
        anchor: Option<(usize, usize)>,
        (row, col): (usize, usize),
    ) -> Option<CellRange> {
        let columns = self.selectable_columns()?;
        Some(match drag {
            Dragging::Cells => {
                let head = (row, col.max(*columns.start()));
                CellRange::new(anchor.unwrap_or(head), head)
            }
            Dragging::Rows => CellRange::new(
                (anchor.map_or(row, |(row, _)| row), *columns.end()),
                (row, *columns.start()),
            ),
        })
    }

    /// The cells selected, as text to paste.
    fn selection_text(&self) -> Option<String> {
        let range = self.selection?;
        Some(as_tsv(&range, |row, col| {
            self.cell(row, self.data_col(col))
        }))
    }

    fn set_selection(&mut self, range: Option<CellRange>) {
        self.selection = range;
        self.stats = range
            .filter(|range| !range.is_one())
            .and_then(|range| self.stats_of(&range));
    }

    /// The numbers among the cells of `range`: those of its numeric columns.
    fn stats_of(&self, range: &CellRange) -> Option<CellStats> {
        let result = self.result.as_ref()?;
        let columns: Vec<usize> = self
            .data_columns(range)
            .filter(|&col| result.columns[col].kind == ColumnKind::Numeric)
            .collect();
        cell_stats::of(
            range
                .rows()
                .flat_map(|row| columns.iter().filter_map(move |&col| self.value(row, col))),
        )
    }

    /// The source columns `range` covers.
    fn data_columns(&self, range: &CellRange) -> std::ops::RangeInclusive<usize> {
        self.data_col(*range.columns().start())..=self.data_col(*range.columns().end())
    }

    fn selected_columns(&self) -> Vec<&ColumnMeta> {
        match (&self.result, &self.selection) {
            (Some(result), Some(range)) => self
                .data_columns(range)
                .map(|col| &result.columns[col])
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The cells selected, written as `format`.
    fn selection_as(&self, format: CopyFormat) -> Option<String> {
        let range = self.selection?;
        let rows = range.rows().map(|row| {
            self.data_columns(&range)
                .map(|col| self.value(row, col))
                .collect()
        });
        Some(cell_copy::text(format, &self.selected_columns(), rows))
    }

    /// The column and values a condition from the cell at `row_ix`, `col`
    /// would be on: that cell's, or, when it is among several selected in
    /// its column, all of theirs.
    fn pick(&self, row_ix: usize, col: usize) -> Option<(usize, Vec<Option<String>>)> {
        if !result_filter::can_filter(self.result.as_ref()?.columns.get(col)?) {
            return None;
        }
        let picked = |rows: std::ops::RangeInclusive<usize>| {
            let mut seen = std::collections::HashSet::new();
            rows.map(|row| self.value(row, col))
                .filter(|value| seen.insert(*value))
                .take(result_filter::MAX_VALUES + 1)
                .map(|value| value.map(str::to_string))
                .collect::<Vec<_>>()
        };
        let values = self
            .selection
            .filter(|range| {
                range.rows().contains(&row_ix) && self.data_columns(range) == (col..=col)
            })
            .map(|range| picked(range.rows()))
            .filter(|values| values.len() <= result_filter::MAX_VALUES);
        Some((col, values.unwrap_or_else(|| picked(row_ix..=row_ix))))
    }

    /// Adds a condition. Only-these replaces what its column had; all-but
    /// adds to what its column already leaves out.
    fn add_condition(&mut self, condition: Condition) {
        let same = |c: &Condition| c.column == condition.column;
        if !condition.exclude {
            self.conditions.retain(|c| !same(c));
        }
        match self
            .conditions
            .iter_mut()
            .find(|c| same(c) && c.exclude && condition.exclude)
        {
            Some(present) => {
                for value in condition.values {
                    if !present.values.contains(&value) {
                        present.values.push(value);
                    }
                }
            }
            None => self.conditions.push(condition),
        }
        self.refilter();
    }

    fn remove_condition(&mut self, ix: usize) {
        if ix < self.conditions.len() {
            self.conditions.remove(ix);
            self.refilter();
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

    pub(crate) fn set_result(&mut self, result: Rc<QueryResult>) {
        let mut columns = Vec::with_capacity(result.columns.len() + LEADING_COLUMNS);
        columns.push(Self::index_column());
        columns.extend(result.columns.iter().enumerate().map(|(ix, column)| {
            // The component pads the cell, and `render_td` pads inside that.
            let inner = cell_paddings();
            let inner = f32::from(inner.left + inner.right);
            let extra = COPY_BUTTON_WIDTH + inner;
            let width = fit_column_width(&column.name, &result.rows, ix, extra);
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
        self.sorted_order = None;
        self.conditions.clear();
        self.set_filter(String::new());
    }

    fn rows(&self) -> &[Vec<String>] {
        self.result
            .as_ref()
            .map(|r| r.rows.as_slice())
            .unwrap_or(&[])
    }

    fn set_filter(&mut self, filter: String) {
        self.filter = filter;
        self.refilter();
    }

    /// Finds the rows the filter's text and the conditions keep.
    fn refilter(&mut self) {
        // Visible row indices are about to mean other rows.
        self.hovered = None;
        self.set_selection(None);
        self.dragging = None;
        let mut filtered = filter_row_indices(self.rows(), &self.filter);
        if let (Some(result), false) = (&self.result, self.conditions.is_empty()) {
            let kept = filtered.get_or_insert_with(|| (0..result.rows.len()).collect());
            kept.retain(|&row| {
                self.conditions.iter().all(|condition| {
                    let cell = result.rows[row].get(condition.column);
                    let null = result.is_sql_null(row, condition.column);
                    condition.keeps(cell.map(String::as_str).filter(|_| !null))
                })
            });
        }
        self.filtered = filtered;
        self.resort();
    }

    /// Lays the visible rows out in the sort's order. The sort runs once per
    /// `(col, sort)` and is cached in `sorted_order`, so changing the filter
    /// under an active sort filters the cached order without re-sorting.
    fn resort(&mut self) {
        self.sorted = match (&self.result, self.sort) {
            (Some(result), Some((col, sort))) if sort != ColumnSort::Default => {
                let needs_sort = self
                    .sorted_order
                    .as_ref()
                    .is_none_or(|(key, _)| *key != (col, sort));
                if needs_sort {
                    let order = sorted_rows(result, col, sort);
                    self.sorted_order = Some(((col, sort), order));
                }
                let (_, order) = self.sorted_order.as_ref().unwrap();
                self.filtered.as_ref().map(|kept| {
                    let mut keep = vec![false; result.rows.len()];
                    for &row in kept {
                        keep[row] = true;
                    }
                    order.iter().copied().filter(|&row| keep[row]).collect()
                })
            }
            _ => {
                self.sorted_order = None;
                None
            }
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
            .or_else(|| self.sorted_order.as_ref().map(|(_, order)| order))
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

    /// The same, or `None` for a NULL.
    fn value(&self, row_ix: usize, col: usize) -> Option<&str> {
        let null = self
            .result
            .as_ref()
            .is_some_and(|result| result.is_sql_null(self.source_row(row_ix), col));
        (!null).then(|| self.cell(row_ix, col))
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
        _cx: &mut Context<TableState<Self>>,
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
        self.set_selection(None);
        self.sort = Some((self.data_col(col_ix), sort));
        self.resort();
    }

    /// The same menu a dashboard table has: the cell under the pointer, its
    /// row, and its column in the order shown, each as a spreadsheet pastes
    /// it. Right-clicking the row number offers the row alone. Several cells
    /// selected can be copied in other formats, and a cell's value kept to or
    /// left out.
    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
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
        let selected = self.selection.filter(|range| {
            !range.is_one() && self.hovered.is_some_and(|cell| range.contains(cell))
        });
        if selected.is_some() {
            if let Some(text) = self.selection_text() {
                menu = menu.item(copy("results.selection.copy", text));
            }
            let columns = self.selected_columns();
            for format in CopyFormat::ALL {
                let table = cx.entity().downgrade();
                menu = menu.item(
                    PopupMenuItem::new(tr(format.label()))
                        .disabled(!format.takes(&columns))
                        .on_click(move |_, _, cx| {
                            let text = table
                                .upgrade()
                                .and_then(|table| table.read(cx).delegate().selection_as(format));
                            if let Some(text) = text {
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                            }
                        }),
                );
            }
            menu = menu.separator();
        }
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
        if let Some((column, values)) = col.and_then(|col| self.pick(row_ix, col)) {
            menu = menu.separator();
            let shown: Vec<&str> = values
                .iter()
                .map(|value| value.as_deref().unwrap_or("NULL"))
                .collect();
            let shown = crate::compute::script::summary(&shown.join(", "), STEP_LABEL_CHARS);
            for (label, icon, exclude) in [
                ("results.filter.only", AssetIconName::Funnel, false),
                ("results.filter.exclude", AssetIconName::FunnelX, true),
            ] {
                let table = cx.entity().downgrade();
                let condition = Condition {
                    column,
                    values: values.clone(),
                    exclude,
                };
                menu = menu.item(
                    PopupMenuItem::new(trf(label, &[&shown]))
                        .icon(icon)
                        .on_click(move |_, _, cx| {
                            table
                                .update(cx, |table, cx| {
                                    table.delegate_mut().add_condition(condition.clone());
                                    table.refresh(cx);
                                    // The panel shows the conditions.
                                    cx.emit(TableEvent::ClearSelection);
                                    cx.notify();
                                })
                                .ok();
                        }),
                );
            }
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
        let (paddings, align) = {
            let column = &self.columns[col_ix];
            (column.paddings, column.align)
        };
        let selected = self.selection.filter(|range| !range.is_one());
        let in_selection = if col_ix < LEADING_COLUMNS {
            selected.is_some_and(|range| range.rows().contains(&row_ix))
        } else {
            selected.is_some_and(|range| range.contains((row_ix, col_ix)))
        };
        let outlined = self
            .selection
            .is_some_and(|range| range.head() == (row_ix, col_ix));
        // The whole cell, the component's padding round ours included: no seam
        // in the selection, and none a click or a drag falls into.
        let padding = cell_paddings();
        let area = div()
            .id(("cell", cell_index(row_ix, col_ix, self.columns.len())))
            .absolute()
            .top(-padding.top)
            .bottom(-padding.bottom)
            .left(-padding.left)
            .right(-padding.right)
            .when(in_selection, |this| this.bg(cx.theme().tokens.table_active))
            .when(outlined, |this| {
                this.border_1().border_color(cx.theme().table_active_border)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |table, event: &MouseDownEvent, _, cx| {
                    let delegate = table.delegate_mut();
                    let drag = if col_ix < LEADING_COLUMNS {
                        Dragging::Rows
                    } else {
                        Dragging::Cells
                    };
                    let anchor = delegate
                        .selection
                        .filter(|_| event.modifiers.shift)
                        .map(|range| range.anchor());
                    delegate.dragging = Some(drag);
                    let range = delegate.reach(drag, anchor, (row_ix, col_ix));
                    select(table, range, cx);
                }),
            )
            .on_hover(cx.listener(move |table, hovering: &bool, _, cx| {
                let delegate = table.delegate_mut();
                if *hovering {
                    delegate.hovered = Some((row_ix, col_ix));
                    if let (Some(drag), Some(range)) = (delegate.dragging, delegate.selection) {
                        let range = delegate.reach(drag, Some(range.anchor()), (row_ix, col_ix));
                        select(table, range, cx);
                    }
                } else if delegate.hovered == Some((row_ix, col_ix)) {
                    delegate.hovered = None;
                } else {
                    return;
                }
                cx.notify();
            }));
        let base = h_flex()
            .size_full()
            .relative()
            .when_some(paddings, |this, paddings| this.paddings(paddings))
            .child(area);

        // Row-number column: the visible position (1-based), muted.
        if col_ix == 0 {
            return base
                .child(
                    Label::new((row_ix + 1).to_string())
                        .text_align(align)
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(cx.theme().muted_foreground)
                        .w_full(),
                )
                .into_any_element();
        }

        // One owned copy per cell, shared with the label and the copy handler;
        // `SharedString::clone` is a refcount bump, not another copy.
        let source_row = self.source_row(row_ix);
        let data_col = self.data_col(col_ix);
        let text: SharedString = self
            .rows()
            .get(source_row)
            .and_then(|row| row.get(data_col))
            .cloned()
            .unwrap_or_default()
            .into();
        let is_null = text == "NULL"
            && !self
                .result
                .as_ref()
                .is_some_and(|result| result.text_nulls.contains(&(source_row, data_col)));
        let id = cell_index(row_ix, col_ix, self.columns.len());
        let hovered = self.hovered == Some((row_ix, col_ix));

        // Only the hovered cell builds its copy button. A Button with its
        // icon and tooltip in every visible cell, hidden until hover, was
        // half of each scrolling frame on a wide result (60k x 30: 7.9 ms of
        // draw, 3.9 ms without). The other cells keep the button's width so
        // nothing reflows when the pointer arrives.
        base.child(
            Label::new(text.clone())
                .text_align(align)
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
                                cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
                            }),
                    ),
            )
        })
        .into_any_element()
    }
}

/// Selects `range` and says which cell it now reaches to.
fn select(
    table: &mut TableState<ResultTableDelegate>,
    range: Option<CellRange>,
    cx: &mut Context<TableState<ResultTableDelegate>>,
) {
    if table.delegate().selection == range {
        return;
    }
    table.delegate_mut().set_selection(range);
    cx.emit(match range.map(|range| range.head()) {
        Some((row, col)) => TableEvent::SelectCell(row, col),
        None => TableEvent::ClearSelection,
    });
    cx.notify();
}

/// Where a result's data came from, when that was not this machine, and
/// where it was computed. The panel says so beside the row count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    /// What holds the data, one label each: `S3`, `HTTP`, or an attached
    /// remote database's name.
    pub data: Vec<String>,
    /// An attached remote database is among them, and its extension may run
    /// part of the query there.
    pub remote_database: bool,
}

pub struct ResultsPanel {
    view: ResultView,
    /// Where the result shown ran, as the run said; `None` while a query
    /// runs and for a result that did not run here (a notebook's cache).
    execution: Option<crate::compute::execution::Execution>,
    /// Set by whoever ran the query, after it ran; `None` for data on this
    /// machine, and while a query runs.
    placement: Option<Placement>,
    /// The rows shown are a live preview's: the first ones, and no run's.
    is_preview: bool,
    /// Why the query being typed has no preview, by its string's key.
    preview_note: Option<&'static str>,
    tab: ResultsTab,
    /// Whether there is a plan tab: whoever made the panel answers its
    /// [`PlanRequest`]s.
    offers_plan: bool,
    plan: PlanView,
    /// The statement `plan` is of.
    plan_sql: String,
    /// Counts the plans asked for, so one that lands late is dropped.
    plan_request: u64,
    table: Entity<TableState<ResultTableDelegate>>,
    /// SQL that produced the current row set, kept for export.
    rows_sql: Option<String>,
    /// The overview tab: the current result's columns, profiled lazily.
    /// Cleared, and its work cancelled, whenever the result changes.
    overview: Entity<ColumnOverviewPanel>,
    /// The overview's details of the column clicked, beside the table.
    beside: Entity<ColumnBeside>,
    /// Whether they show. Kept across result sets; off until asked for, since
    /// the statistics run the query again.
    beside_shown: bool,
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
    /// The runs before this one, for a panel that keeps them.
    runs: PastRuns<Run>,
    keeps_runs: bool,
    export_input: Option<Entity<InputState>>,
    /// An export is in flight; the dialog's confirm button shows loading and
    /// duplicate submissions are ignored until it finishes.
    exporting: bool,
    filter_input: Entity<InputState>,
    /// The rows the last run opened on — its last result set, as a shell
    /// leaves the screen — whichever step the strip shows later: what a
    /// notebook plot draws.
    primary: Option<Rc<QueryResult>>,
    _subscriptions: Vec<Subscription>,
}

impl ResultsPanel {
    /// The grid's vertical and horizontal scroll offsets, for the scroll
    /// bench to tell whether a wheel event moved it.
    #[cfg(feature = "scroll-bench")]
    pub(crate) fn scroll_position(&self, cx: &App) -> (f32, f32) {
        let table = self.table.read(cx);
        let y = table
            .vertical_scroll_handle
            .0
            .borrow()
            .base_handle
            .offset()
            .y;
        let x = table.horizontal_scroll_handle.base_handle().offset().x;
        (f32::from(y), f32::from(x))
    }

    /// Scroll the grid back to its start on the axes named.
    #[cfg(feature = "scroll-bench")]
    pub(crate) fn scroll_back(&mut self, x: bool, y: bool, cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| {
            if y {
                table
                    .vertical_scroll_handle
                    .scroll_to_item(0, ScrollStrategy::Top);
            }
            if x {
                let handle = table.horizontal_scroll_handle.base_handle();
                handle.set_offset(point(px(0.), handle.offset().y));
            }
            cx.notify();
        });
    }

    /// What the panel shows, for `ducklocal open --state`: the result's shape and
    /// its first rows, or the error, or what the run changed.
    pub fn summary(&self) -> serde_json::Value {
        use serde_json::json;
        if let Some(plan) = self.plan_summary() {
            return plan;
        }
        let mut summary = match &self.view {
            ResultView::Empty => json!({"status": "empty"}),
            ResultView::Running => json!({"status": "running"}),
            ResultView::Rows(result) => {
                let (preview, preview_truncated) =
                    crate::workspace::handoff::bounded_preview(&result.rows);
                json!({
                    "status": "rows",
                    "columns": result.columns.iter().map(|c| json!({
                        "name": c.name,
                        "type": c.duck_type,
                    })).collect::<Vec<_>>(),
                    "row_count": result.rows.len(),
                    "truncated": result.truncated,
                    "preview": preview,
                    "preview_truncated": preview_truncated,
                    "elapsed_ms": result.elapsed_ms,
                })
            }
            ResultView::Affected { count, elapsed_ms } => json!({
                "status": "affected",
                "count": count,
                "elapsed_ms": elapsed_ms,
            }),
            ResultView::Failed(message) => json!({"status": "failed", "error": message}),
        };
        summary["view"] = json!(match self.tab {
            ResultsTab::Table => "table",
            ResultsTab::Chart => "chart",
            ResultsTab::Overview => "overview",
            ResultsTab::Plan => "plan",
        });
        if self.is_preview {
            summary["live_preview"] = json!(true);
        }
        if let Some(sql) = &self.rows_sql {
            summary["sql"] = json!(sql);
        }
        if let Some(execution) = &self.execution {
            summary["execution"] = execution.describe();
        }
        if let Some(dash) = self.chart_dash() {
            summary["chart"] = json!({
                "type": dash.kind,
                "x": dash.encoding.x,
                "y": dash.encoding.value_name(),
                "split": dash.encoding.series,
                "dash": dash.text(ChartDash::NAME),
            });
        }
        summary
    }

    /// [`summary`](Self::summary) while the plan tab is the one shown and has
    /// something to say.
    fn plan_summary(&self) -> Option<serde_json::Value> {
        use serde_json::json;
        fn node(n: &PlanNode) -> serde_json::Value {
            json!({
                "operator": n.name,
                "seconds": n.seconds,
                "rows": n.rows,
                "estimated": n.estimated,
                "children": n.children.iter().map(node).collect::<Vec<_>>(),
            })
        }
        if self.tab != ResultsTab::Plan {
            return None;
        }
        let mut summary = match &self.plan {
            PlanView::Empty | PlanView::RemoteOnly => return None,
            PlanView::Running => json!({"status": "running"}),
            PlanView::Explained(explained) => json!({
                "status": "explain",
                "plan": explained.lines,
                "elapsed_ms": explained.elapsed_ms,
            }),
            PlanView::Profiled(profile) => json!({
                "status": "profile",
                "plan": profile.roots.iter().map(node).collect::<Vec<_>>(),
                "operator_seconds": profile.operator_seconds,
                "elapsed_ms": profile.elapsed_ms,
            }),
            PlanView::Failed(message) => json!({"status": "failed", "error": message}),
        };
        summary["view"] = json!("plan");
        summary["sql"] = json!(self.plan_sql);
        Some(summary)
    }

    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // The cells are the selection (see `CellRange`): the component selects
        // a row, a column or one cell, and not several.
        let table = cx.new(|cx| {
            TableState::new(ResultTableDelegate::new(), window, cx)
                .row_selectable(false)
                .col_selectable(false)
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
        let clicks = cx.subscribe(&table, |this, table, event, cx| {
            match event {
                TableEvent::SelectCell(_, col) => {
                    let col = table.read(cx).delegate().data_col(*col);
                    this.inspect_column(col, cx);
                    // The bar under the table says how much is selected.
                    cx.notify();
                }
                TableEvent::ClearSelection => cx.notify(),
                _ => {}
            }
        });
        let overview = cx.new(|_| ColumnOverviewPanel::new());
        Self {
            view: ResultView::Empty,
            tab: ResultsTab::Table,
            offers_plan: false,
            plan: PlanView::Empty,
            plan_sql: String::new(),
            plan_request: 0,
            beside: cx.new(|cx| ColumnBeside::new(overview.clone(), cx)),
            beside_shown: false,
            overview,
            table,
            rows_sql: None,
            execution: None,
            placement: None,
            is_preview: false,
            preview_note: None,
            chart_data: None,
            chart_kind: ChartKind::default(),
            chart_request: 0,
            chart_encoding: None,
            grouped: Grouped::Idle,
            script: Vec::new(),
            script_selected: 0,
            runs: PastRuns::default(),
            keeps_runs: false,
            export_input: None,
            exporting: false,
            filter_input,
            primary: None,
            _subscriptions: vec![subscription, clicks],
        }
    }

    /// Keeps the results of earlier runs to go back to. A query tab does; a
    /// notebook has a panel a cell, and would keep every one's.
    pub fn keeping_runs(mut self) -> Self {
        self.keeps_runs = true;
        self
    }

    /// Has a plan tab. A query tab does, which can plan what is typed; a
    /// notebook's cells do not.
    pub(crate) fn offering_plan(mut self) -> Self {
        self.offers_plan = true;
        self
    }

    /// Whether the plan tab has, or is getting, the plan of `sql`.
    pub(crate) fn has_plan_of(&self, sql: &str) -> bool {
        self.plan_sql == sql
            && matches!(
                self.plan,
                PlanView::Running | PlanView::Explained(_) | PlanView::Profiled(_)
            )
    }

    /// A plan of `sql` is on its way: the number to hand
    /// [`set_plan`](Self::set_plan) with it.
    pub(crate) fn start_plan(&mut self, sql: &str, cx: &mut Context<Self>) -> u64 {
        self.plan_sql = sql.to_string();
        self.plan_request += 1;
        self.plan = PlanView::Running;
        cx.notify();
        self.plan_request
    }

    /// Show the plan asked for as `request`. `false`, and nothing shown, when
    /// another was asked for since.
    pub(crate) fn set_plan(
        &mut self,
        request: u64,
        plan: PlanView,
        cx: &mut Context<Self>,
    ) -> bool {
        if request != self.plan_request {
            return false;
        }
        self.plan = plan;
        cx.notify();
        true
    }

    /// Say why there is no plan to show.
    pub(crate) fn set_no_plan(&mut self, why: PlanView, cx: &mut Context<Self>) {
        let request = self.start_plan("", cx);
        self.set_plan(request, why, cx);
    }

    /// Puts what a run of `sql` just showed with the runs to go back to.
    fn keep_run(&mut self, sql: String, shown: Option<Shown>) {
        if !self.keeps_runs {
            return;
        }
        let run = Run {
            history_id: None,
            at: chrono::Local::now().format("%H:%M").to_string(),
            sql,
            shown,
            script: self.script.clone(),
            script_selected: self.script_selected,
            execution: None,
            placement: None,
        };
        let bytes = run.results().map(|result| approximate_bytes(result)).sum();
        let has_rows = run.results().next().is_some();
        self.runs.push(run, bytes, has_rows);
    }

    /// Show run `ix` again, as it was.
    fn show_run(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.runs.get(ix) else {
            return;
        };
        let (shown, sql) = (run.shown.clone(), run.sql.clone());
        let (script, selected) = (run.script.clone(), run.script_selected);
        self.execution = run.execution.clone();
        self.placement = run.placement.clone();
        self.runs.show(ix);
        self.leave_plan();
        self.script = script;
        match shown {
            Some(shown) => self.show(&shown, &sql, window, cx),
            None => self.select_step(selected, window, cx),
        }
    }

    /// The run now shown is entry `id` of the history.
    pub(crate) fn set_history_id(&mut self, id: Option<i64>) {
        if let Some(run) = self.runs.latest_shown_mut() {
            run.history_id = id;
        }
    }

    /// Show the run the history has as `id` again. `false`, and nothing
    /// changes, when its result is no longer kept.
    pub(crate) fn show_history_run(
        &mut self,
        id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let ix = (0..self.runs.len()).find(|&ix| {
            self.runs
                .get(ix)
                .is_some_and(|run| run.history_id == Some(id))
        });
        let Some(ix) = ix else {
            return false;
        };
        self.show_run(ix, window, cx);
        true
    }

    #[cfg(test)]
    pub(crate) fn show_latest_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_run(self.runs.len() - 1, window, cx);
    }

    /// Push the filter text down to the delegate and re-render the table.
    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let filter = self.filter_input.read(cx).value().to_string();
        self.table.update(cx, |table, cx| {
            table.delegate_mut().set_filter(filter);
            table.refresh(cx);
        });
        cx.notify();
    }

    /// The rows the last run opened on, when it returned any.
    pub fn primary_rows(&self) -> Option<Rc<QueryResult>> {
        self.primary.clone()
    }

    /// All statement outputs of the last run when it was a multi-statement script.
    pub(crate) fn script_outputs(
        &self,
    ) -> Vec<crate::workspace::notebook::export::Output<'static>> {
        use crate::workspace::notebook::export::Output;
        self.script
            .iter()
            .filter_map(|entry| match entry.shown.as_ref()? {
                Shown::Rows(rows) => Some(Output::Rows(rows.clone())),
                Shown::Affected { count, .. } => Some(Output::Affected(*count)),
                Shown::Failed(message) => Some(Output::Failed(message.clone())),
            })
            .collect()
    }

    /// What a single statement that returned no rows changed — its count and
    /// time — which a notebook says in one line rather than a whole panel.
    /// `None` for rows, a failure, or a script, whose steps the strip lists.
    pub fn affected(&self) -> Option<(u64, u128)> {
        match self.view {
            ResultView::Affected { count, elapsed_ms } if self.script.is_empty() => {
                Some((count, elapsed_ms))
            }
            _ => None,
        }
    }

    /// The error a run that failed shows; `None` otherwise.
    pub fn failure(&self) -> Option<String> {
        match &self.view {
            ResultView::Failed(message) => Some(message.clone()),
            _ => None,
        }
    }

    fn shown_rows(&self) -> Option<Rc<QueryResult>> {
        match &self.view {
            ResultView::Rows(result) => Some(result.clone()),
            _ => None,
        }
    }

    /// To the rows, from the plan tab, which has none of what a run shows.
    fn leave_plan(&mut self) {
        if self.tab == ResultsTab::Plan {
            self.tab = ResultsTab::Table;
        }
    }

    pub fn set_running(&mut self, cx: &mut Context<Self>) {
        self.leave_plan();
        self.primary = None;
        self.execution = None;
        self.placement = None;
        self.view = ResultView::Running;
        self.is_preview = false;
        self.preview_note = None;
        self.runs.show_none();
        // The query about to run waits for the window's connection: let go of
        // it now rather than after the batch in flight.
        self.overview.update(cx, |overview, cx| overview.clear(cx));
        self.script.clear();
        cx.notify();
    }

    /// Whether a live preview has a place here. The chart and the overview
    /// read the whole result, which typing is no reason to do.
    pub fn takes_preview(&self) -> bool {
        self.tab == ResultsTab::Table
    }

    /// Show the first rows of a query as it is typed. No run: it is not kept
    /// with the ones to go back to, and the last of those is still there.
    pub fn set_preview(
        &mut self,
        rows: QueryResult,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.takes_preview() {
            return;
        }
        self.script.clear();
        self.runs.show_none();
        self.execution = None;
        self.placement = None;
        self.show(&Shown::Rows(Rc::new(rows)), &sql, window, cx);
        self.is_preview = true;
        cx.notify();
    }

    /// Say why the query being typed has no preview, or stop saying it. What
    /// shows stays.
    pub fn set_preview_note(&mut self, note: Option<&'static str>, cx: &mut Context<Self>) {
        if self.preview_note != note {
            self.preview_note = note;
            cx.notify();
        }
    }

    /// Where the result now shown ran (`None` when it did not run here) and
    /// where it read its data.
    pub fn set_provenance(
        &mut self,
        execution: Option<crate::compute::execution::Execution>,
        placement: Option<Placement>,
        cx: &mut Context<Self>,
    ) {
        if self.execution != execution || self.placement != placement {
            self.execution = execution;
            self.placement = placement;
            if let Some(run) = self.runs.latest_shown_mut() {
                run.execution = self.execution.clone();
                run.placement = self.placement.clone();
            }
            cx.notify();
        }
    }

    pub fn set_outcome(
        &mut self,
        outcome: anyhow::Result<QueryOutcome>,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.script.clear();
        let shown = shown_of(outcome);
        self.show(&shown, &sql, window, cx);
        self.primary = self.shown_rows();
        self.keep_run(sql, Some(shown));
    }

    /// Show what a Run's script produced. One statement shows as it always
    /// has; several get a strip of steps above the result, opened on the
    /// first failure or else the last result set, as a shell would leave
    /// the screen.
    pub fn set_script(
        &mut self,
        steps: Vec<crate::compute::script::Step>,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = crate::compute::script::primary_step(&steps);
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
                    label: crate::compute::script::summary(text, STEP_LABEL_CHARS).into(),
                    sql: text.to_string(),
                    shown: step.outcome.map(shown_of),
                }
            })
            .collect();
        self.select_step(selected.unwrap_or(0), window, cx);
        self.primary = self.shown_rows();
        self.keep_run(sql, None);
    }

    fn select_step(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.script.get(ix) else {
            return;
        };
        let Some(shown) = &entry.shown else {
            return;
        };
        let (shown, sql) = (shown.clone(), entry.sql.clone());
        self.script_selected = ix;
        self.show(&shown, &sql, window, cx);
    }

    fn show(&mut self, shown: &Shown, sql: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.is_preview = false;
        self.preview_note = None;
        self.chart_data = None;
        self.chart_request += 1;
        self.grouped = Grouped::Idle;
        self.overview.update(cx, |overview, cx| overview.clear(cx));
        match shown {
            Shown::Rows(result) => {
                self.table.update(cx, |table, cx| {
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

    /// Show or hide the selected column's statistics beside the table.
    fn toggle_beside(&mut self, cx: &mut Context<Self>) {
        self.beside_shown = !self.beside_shown;
        let table = self.table.read(cx).delegate();
        if let Some(range) = table.selection {
            let col = table.data_col(range.head().1);
            self.inspect_column(col, cx);
        }
        cx.notify();
    }

    fn move_cell(&mut self, action: &MoveCell, _: &mut Window, cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| {
            let page = table.visible_range().rows().len();
            let delegate = table.delegate();
            let Some(columns) = delegate.selectable_columns() else {
                return;
            };
            let range = match delegate.selection {
                Some(range) => range.step(
                    action.step,
                    action.extend,
                    delegate.visible_count(),
                    columns,
                    page,
                ),
                None => CellRange::one((0, *columns.start())),
            };
            let (row, col) = range.head();
            select(table, Some(range), cx);
            // Only as far as it takes to show the cell.
            table
                .vertical_scroll_handle
                .scroll_to_item(row, ScrollStrategy::Nearest);
            table.scroll_to_col(col, cx);
        });
    }

    fn select_all_cells(&mut self, cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| {
            let delegate = table.delegate();
            let range = delegate.selectable_columns().map(|columns| {
                let last = delegate.visible_count() - 1;
                CellRange::new((last, *columns.end()), (0, *columns.start()))
            });
            select(table, range, cx);
        });
    }

    fn copy_cells(&mut self, cx: &mut Context<Self>) {
        match self.table.read(cx).delegate().selection_text() {
            Some(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            None => cx.propagate(),
        }
    }

    /// The pointer came up, over the table or not.
    fn end_drag(&mut self, cx: &mut Context<Self>) {
        self.table
            .update(cx, |table, _| table.delegate_mut().dragging = None);
    }

    /// Escape lets the selection go; without one it is somebody else's.
    fn clear_cells(&mut self, cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| {
            if table.delegate().selection.is_none() {
                cx.propagate();
            }
            select(table, None, cx);
        });
    }

    /// Column `col` was clicked: show its statistics, when they are asked
    /// for. The columns are read on the first click, not with every result.
    fn inspect_column(&mut self, col: usize, cx: &mut Context<Self>) {
        if !self.beside_shown || self.tab != ResultsTab::Table {
            return;
        }
        self.load_overview(cx);
        self.overview
            .update(cx, |overview, cx| overview.select(col, cx));
    }

    /// Show the overview tab for the next result: the sidebar's "Column
    /// overview" runs a query and wants its columns, not its rows.
    pub fn expect_overview(&mut self, cx: &mut Context<Self>) {
        self.tab = ResultsTab::Overview;
        cx.notify();
    }

    /// Show the current result's Overview, where a model for the file it
    /// reads is offered. `false` when there is no result to describe.
    pub fn show_overview(&mut self, cx: &mut Context<Self>) -> bool {
        if self.rows_sql.is_none() || !matches!(self.view, ResultView::Rows(_)) {
            return false;
        }
        self.tab = ResultsTab::Overview;
        self.load_overview(cx);
        cx.notify();
        true
    }

    /// List the current result's columns for the overview, unless that is
    /// done or under way. The query runs again: the overview describes the
    /// result, not the rows the grid kept. Columns are profiled as they are
    /// looked at, not here.
    fn load_overview(&mut self, cx: &mut Context<Self>) {
        if !self.overview.read(cx).is_idle() {
            return;
        }
        let Some(sql) = self
            .rows_sql
            .clone()
            .filter(|_| matches!(self.view, ResultView::Rows(_)))
        else {
            return;
        };
        if !crate::compute::query::is_subquery(&sql) {
            self.overview.update(cx, |overview, cx| {
                overview.fail(tr("results.overview.not_query"), cx)
            });
            return;
        }
        // The statement without its `;`, and the closing paren on a line of
        // its own: a trailing `-- note` would otherwise comment it out.
        let relation = match crate::compute::query::single_statement(&sql) {
            Ok(statement) => overview_relation(statement),
            Err(error) => {
                self.overview
                    .update(cx, |overview, cx| overview.fail(error.to_string(), cx));
                return;
            }
        };
        self.overview
            .update(cx, |overview, cx| overview.load(relation, cx));
    }

    /// The current result's query as a relation the chart can wrap, when it
    /// is one: a single `SELECT`-like statement, parenthesized.
    fn chart_relation(&self) -> Option<String> {
        let sql = self
            .rows_sql
            .as_deref()
            .filter(|sql| crate::compute::query::is_subquery(sql))?;
        let statement = crate::compute::query::single_statement(sql).ok()?;
        Some(overview_relation(statement))
    }

    /// The chart's column picks, when there are some the current result
    /// fits, as what writes the `.dash` blocks that keep them.
    fn chart_dash(&self) -> Option<ChartDash> {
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
            .filter(|sql| crate::compute::query::is_subquery(sql))?;
        let statement = crate::compute::query::single_statement(sql).ok()?;
        let kind = crate::workspace::ui::encoding::dash_kind(
            self.chart_kind,
            encoding.x_is_temporal(columns),
            encoding.series.is_some(),
        );
        let value = if kind == "histogram" {
            tr("chart.histogram.rows").to_string()
        } else {
            encoding.value_name()
        };
        let title = match &encoding.series {
            Some(split) => trf("chart.title.split", &[&value, &encoding.x, split]),
            None => trf("chart.title.by", &[&value, &encoding.x]),
        };
        Some(ChartDash {
            encoding: encoding.clone(),
            statement: statement.to_string(),
            kind,
            title,
            ordered: encoding.x_is_ordered(columns),
        })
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
        // A histogram bins x where the other kinds group it.
        let sql = if self.chart_kind == ChartKind::Histogram && encoding.binnable(columns) {
            crate::workspace::spec::histogram::sql(&encoding.x, &relation)
        } else {
            encoding.sql(&relation, encoding.x_is_ordered(columns))
        };
        let request = self.chart_request;
        self.grouped = Grouped::Loading;
        cx.spawn(async move |this, cx| {
            let result =
                crate::storage::epoch::unblock(move || crate::compute::query::run(&sql)).await;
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
            let result =
                crate::storage::epoch::unblock(move || crate::compute::query::run(&full_sql)).await;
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

    /// What the header says of a run made somewhere other than this
    /// machine, and its tooltip: the engine and where, then the provider's
    /// name for the run. `None` for a local run, which says nothing.
    fn remote_compute(&self) -> Option<(String, String)> {
        remote_compute_of(self.execution.as_ref()?)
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
                .w(crate::workspace::ui::scale::design(440.))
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
            let result = crate::storage::epoch::unblock(move || {
                crate::compute::query::export(&export_sql, &export_path, format)
            })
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
        // What the header says of the result has no place over a plan.
        let on_plan = self.tab == ResultsTab::Plan;
        let has_rows = !on_plan && matches!(self.view, ResultView::Rows(_));
        let summary = match &self.view {
            _ if on_plan => None,
            ResultView::Rows(result) => {
                let delegate = self.table.read(cx).delegate();
                let total = group_digits(result.row_count() as u64);
                if self.is_preview && !delegate.is_filtered() {
                    let key = if result.truncated {
                        "results.preview.cut"
                    } else {
                        "results.preview"
                    };
                    Some(trf(key, &[&total, &result.columns.len().to_string()]))
                } else if !delegate.is_filtered() {
                    Some(trf(
                        "results.summary",
                        &[&total, &result.columns.len().to_string()],
                    ))
                } else if self.tab == ResultsTab::Table {
                    Some(trf(
                        "results.filter.counts",
                        &[&group_digits(delegate.visible_count() as u64), &total],
                    ))
                } else {
                    None
                }
            }
            _ => None,
        };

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
                ResultsTab::Plan => 3,
            })
            .on_click(cx.listener(|this, ix, _, cx| {
                this.tab = match ix {
                    0 => ResultsTab::Table,
                    1 => ResultsTab::Chart,
                    2 => ResultsTab::Overview,
                    _ => ResultsTab::Plan,
                };
                match this.tab {
                    ResultsTab::Overview => this.load_overview(cx),
                    ResultsTab::Plan => cx.emit(PlanRequest::Explain),
                    ResultsTab::Table | ResultsTab::Chart => {}
                }
                cx.notify();
            }))
            .child(Tab::new().label(tr("results.tab.table")))
            .child(Tab::new().label(tr("results.tab.chart")))
            .child(Tab::new().label(tr("results.tab.overview")))
            .when(self.offers_plan, |bar| {
                bar.child(Tab::new().label(tr("results.tab.plan")))
            })
            .suffix(
                h_flex()
                    .gap_3()
                    .items_center()
                    .when_some(
                        self.placement.clone().filter(|_| !on_plan),
                        |this, placement| {
                            use crate::compute::execution::Target;
                            let data = placement.data.join(", ");
                            let (label, mut tip) = match self.execution.as_ref().map(|e| e.target) {
                                Some(Target::Local) => (
                                    trf("results.placement", &[&data, tr("results.compute.local")]),
                                    trf("results.placement.tooltip", &[&data]),
                                ),
                                // The window opens no provider, so none has a label
                                // of its own yet.
                                #[cfg(feature = "athena")]
                                Some(Target::Athena) => (
                                    trf("results.placement.data", &[&data]),
                                    trf("results.placement.tooltip.cached", &[&data]),
                                ),
                                #[cfg(test)]
                                Some(Target::Mock) => (
                                    trf("results.placement.data", &[&data]),
                                    trf("results.placement.tooltip.cached", &[&data]),
                                ),
                                // Not run here: say where its data is, and no more.
                                None => (
                                    trf("results.placement.data", &[&data]),
                                    trf("results.placement.tooltip.cached", &[&data]),
                                ),
                            };
                            if placement.remote_database {
                                tip.push(' ');
                                tip.push_str(tr("results.placement.remote_database"));
                            }
                            this.child(
                                div()
                                    .id("results-placement")
                                    .role(Role::Status)
                                    .aria_label(label.clone())
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(label)
                                    .tooltip(move |window, cx| {
                                        gpui_kit::component::tooltip::Tooltip::new(tip.clone())
                                            .build(window, cx)
                                    }),
                            )
                        },
                    )
                    .when_some(
                        self.remote_compute().filter(|_| !on_plan),
                        |this, (label, tip)| {
                            this.child(
                                div()
                                    .id("results-compute")
                                    .role(Role::Status)
                                    .aria_label(label.clone())
                                    .text_xs()
                                    .text_color(cx.theme().foreground)
                                    .child(label)
                                    .tooltip(move |window, cx| {
                                        gpui_kit::component::tooltip::Tooltip::new(tip.clone())
                                            .build(window, cx)
                                    }),
                            )
                        },
                    )
                    .when_some(self.preview_note.filter(|_| !on_plan), |this, note| {
                        this.child(
                            div()
                                .id("results-preview-note")
                                .role(Role::Status)
                                .aria_label(tr(note))
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr(note)),
                        )
                    })
                    .when_some(summary, |this, summary| {
                        this.child(
                            div()
                                .id("results-row-count")
                                .role(Role::Status)
                                .aria_label(summary.clone())
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(summary),
                        )
                    })
                    .children((!on_plan).then(|| self.render_runs_menu(cx)).flatten())
                    .when(has_rows && self.tab == ResultsTab::Table, |this| {
                        this.child(
                            Button::new("results-beside")
                                .ghost()
                                .compact()
                                .xsmall()
                                .icon(IconName::PanelRight)
                                .label(tr("results.beside"))
                                .selected(self.beside_shown)
                                .tooltip(tr("results.beside.tooltip"))
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_beside(cx))),
                        )
                    })
                    .child({
                        // One Export menu rather than a button per format: the
                        // header stays narrow and new formats slot in below.
                        let view = cx.entity().downgrade();
                        let item = move |label: &'static str, format: ExportFormat| {
                            let view = view.clone();
                            PopupMenuItem::new(tr(label)).on_click(move |_, window, cx| {
                                if let Some(view) = view.upgrade() {
                                    view.update(cx, |this, cx| {
                                        this.open_export_dialog(format, window, cx)
                                    });
                                }
                            })
                        };
                        Toolbar::new("results-export-toolbar")
                            .xsmall()
                            // Hidden, not greyed, without rows to export: a dead
                            // button over an empty panel only adds noise. Hidden
                            // rather than removed, so the header keeps its height.
                            .when(!has_rows, |this| this.invisible())
                            // `dropdown_menu` wraps the Button in a popover that is
                            // not `Sizable`, so the trigger goes in as content and
                            // carries the toolbar's ghost/compact look by hand.
                            .child(
                                ToolbarGroup::new("results-export-group").content(
                                    Button::new("results-export")
                                        .ghost()
                                        .compact()
                                        .xsmall()
                                        .icon(AssetIconName::Download)
                                        .label(tr("results.export"))
                                        .dropdown_caret(true)
                                        .disabled(!has_rows)
                                        .dropdown_menu(move |menu, _, _| {
                                            menu.item(item("results.export.csv", ExportFormat::Csv))
                                                .item(item(
                                                    "results.export.parquet",
                                                    ExportFormat::Parquet,
                                                ))
                                        }),
                                ),
                            )
                    }),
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
                // A preview is always cut, and its row count says so.
                let truncated = result.truncated && !self.is_preview;
                v_flex()
                    .size_full()
                    .when(truncated, |this| {
                        this.child(
                            Alert::warning(
                                "truncated-notice",
                                // The real count: a wide result is cut by the
                                // cell budget well before the row cap.
                                trf(
                                    "results.truncated",
                                    &[&group_digits(result.row_count() as u64)],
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
                            .w_full()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .relative()
                                    .key_context(TABLE_KEY_CONTEXT)
                                    .on_action(cx.listener(Self::move_cell))
                                    .on_action(cx.listener(|this, _: &input::Copy, _, cx| {
                                        this.copy_cells(cx)
                                    }))
                                    .on_action(cx.listener(|this, _: &input::SelectAll, _, cx| {
                                        this.select_all_cells(cx)
                                    }))
                                    .on_action(cx.listener(
                                        |this, _: &gpui_kit::base::actions::Cancel, _, cx| {
                                            this.clear_cells(cx)
                                        },
                                    ))
                                    .on_mouse_up(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| this.end_drag(cx)),
                                    )
                                    .on_mouse_up_out(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| this.end_drag(cx)),
                                    )
                                    .child(
                                        DataTable::new(&self.table)
                                            .small()
                                            // The panel has the edges.
                                            .bordered(false)
                                            .stripe(true)
                                            .scrollbar_visible(true, false),
                                    )
                                    .child(horizontal_scrollbar(&self.table, cx)),
                            )
                            .when(self.beside_shown, |this| this.child(self.beside.clone())),
                    )
                    .children(self.render_conditions(cx))
                    .child(self.render_filter_bar(cx))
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
                        &crate::workspace::state::format_duration(*elapsed_ms as i64),
                    ],
                )))
                .into_any_element(),
            ResultView::Failed(message) => failed_state(message),
        }
    }

    fn render_plan_content(&mut self, cx: &mut Context<Self>) -> AnyElement {
        match &self.plan {
            PlanView::Empty => empty_state(tr("results.plan.empty"), None, cx),
            PlanView::RemoteOnly => empty_state(tr("results.plan.local_only"), None, cx),
            PlanView::Running => running_state(cx),
            PlanView::Explained(explained) => render_explain(explained, cx),
            PlanView::Profiled(profile) => render_profile(profile, cx),
            PlanView::Failed(message) => failed_state(message),
        }
    }

    fn render_overview_content(&mut self, cx: &mut Context<Self>) -> AnyElement {
        match &self.view {
            ResultView::Running => running_state(cx),
            _ => self.overview.clone().into_any_element(),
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
                                .with_size(crate::workspace::ui::scale::compact_control())
                                .selected_index(selected)
                                .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                                    if let Some(kind) = picker_kinds.get(*ix) {
                                        let binned = |k: ChartKind| k == ChartKind::Histogram;
                                        let regroup = binned(this.chart_kind) != binned(*kind);
                                        this.chart_kind = *kind;
                                        if regroup {
                                            // Bins and groups are two
                                            // questions: ask DuckDB the other.
                                            this.chart_data = None;
                                            this.chart_request += 1;
                                            this.grouped = Grouped::Idle;
                                        } else if matches!(this.grouped, Grouped::Ready(_)) {
                                            // A pick's chart is prepared per
                                            // kind, from the grouped rows it
                                            // keeps.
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
                                    if let Some(dash) = this.chart_dash() {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            dash.text(ChartDash::NAME),
                                        ));
                                        window.push_notification(
                                            Notification::info(tr("notify.chart.dash_copied")),
                                            cx,
                                        );
                                    }
                                })),
                        )
                        .child({
                            // The same blocks, straight into a dashboard: an
                            // open one's source, or a new file.
                            let panel = cx.entity().downgrade();
                            Button::new("chart-add-dash")
                                .ghost()
                                .compact()
                                .xsmall()
                                .icon(AssetIconName::LayoutDashboard)
                                .label(tr("chart.add_dash"))
                                .tooltip(tr("chart.add_dash.tooltip"))
                                .dropdown_caret(true)
                                .dropdown_menu(move |menu, window, cx| {
                                    let panel = panel.clone();
                                    crate::workspace::ui::workspace::destination_menu(
                                        menu,
                                        crate::workspace::ui::workspace::TabKind::Dashboard,
                                        window,
                                        cx,
                                        move |workspace, to, window, cx| {
                                            let Some(dash) = panel
                                                .upgrade()
                                                .and_then(|panel| panel.read(cx).chart_dash())
                                            else {
                                                return;
                                            };
                                            workspace.update(cx, |workspace, cx| {
                                                workspace.send_to_dashboard(
                                                    to,
                                                    ChartDash::NAME,
                                                    |name| dash.text(name),
                                                    window,
                                                    cx,
                                                )
                                            });
                                        },
                                    )
                                })
                        })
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

    fn analysis_scope(&self, cx: &App) -> Option<String> {
        let ResultView::Rows(result) = &self.view else {
            return None;
        };
        let delegate = self.table.read(cx).delegate();
        if !delegate.is_filtered() {
            return None;
        }
        let key = match self.tab {
            ResultsTab::Table | ResultsTab::Plan => return None,
            ResultsTab::Chart => "results.filter.chart_scope",
            ResultsTab::Overview => "results.filter.overview_scope",
        };
        Some(trf(
            key,
            &[
                &group_digits(delegate.visible_count() as u64),
                &group_digits(result.row_count() as u64),
            ],
        ))
    }

    /// The query whose rows are those the table's filter keeps, over all of
    /// the result and not only the rows loaded. `None` without a filter, for
    /// a result no query can read from, and for one another engine ran, whose
    /// SQL this would not be.
    fn filtered_query(&self, cx: &App) -> Option<String> {
        let ResultView::Rows(result) = &self.view else {
            return None;
        };
        let table = self.table.read(cx).delegate();
        if !table.is_filtered() || self.remote_compute().is_some() {
            return None;
        }
        let sql = self
            .rows_sql
            .as_deref()
            .filter(|sql| crate::compute::query::is_subquery(sql))?;
        result_filter::query(
            crate::compute::query::single_statement(sql).ok()?,
            &result.columns,
            &result_filter::Shown {
                conditions: &table.conditions,
                text: &table.filter,
                sort: table.sort,
            },
        )
    }

    /// Opens that query in a tab of its own, and runs it.
    fn open_filtered_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sql) = self.filtered_query(cx) else {
            return;
        };
        // Past this panel's own update: the workspace may read it.
        window.defer(cx, move |window, cx| {
            if let Some(workspace) =
                crate::workspace::ui::workspace::Workspace::of_window(window, cx)
            {
                workspace.update(cx, |workspace, cx| {
                    let tab = workspace.open_query_tab(sql, None, window, cx);
                    workspace.run_query_tab(tab, window, cx);
                });
            }
        });
    }

    /// The conditions picked from cells, one chip each; a click takes one
    /// away.
    fn render_conditions(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let table = self.table.read(cx).delegate();
        let result = table.result.as_ref()?;
        if table.conditions.is_empty() {
            return None;
        }
        let labels: Vec<String> = table
            .conditions
            .iter()
            .map(|condition| condition.label(&result.columns))
            .collect();
        let chips = labels.into_iter().enumerate().map(|(ix, label)| {
            Button::new(("filter-condition", ix))
                .outline()
                .xsmall()
                .icon(IconName::Close)
                .label(label)
                .tooltip(tr("results.filter.remove"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.table.update(cx, |table, cx| {
                        table.delegate_mut().remove_condition(ix);
                        table.refresh(cx);
                        cx.notify();
                    });
                    cx.notify();
                }))
        });
        Some(
            h_flex()
                .w_full()
                .flex_wrap()
                .px_3()
                .pt_2()
                .gap_1()
                .border_t_1()
                .border_color(cx.theme().border)
                .children(chips)
                .into_any_element(),
        )
    }

    /// Which earlier result shows, over it, with the way back.
    fn render_past_run(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let message = trf("results.runs.showing", &[&self.runs.shown_past()?.label()]);
        Some(
            h_flex()
                .w_full()
                .px_3()
                .py_1()
                .gap_2()
                .bg(cx.theme().muted)
                .child(
                    div()
                        .id("past-run")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(message.clone())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .child(message),
                )
                .child(
                    Button::new("past-run-latest")
                        .xsmall()
                        .outline()
                        .label(tr("results.runs.latest"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.show_run(this.runs.len() - 1, window, cx)
                        })),
                )
                .into_any_element(),
        )
    }

    /// The menu of this tab's results, the newest on top, once there is
    /// another to go to.
    fn render_runs_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // A preview is no run, so the last one is already another.
        if self.runs.len() < if self.is_preview { 1 } else { 2 } {
            return None;
        }
        let count = self.runs.len().to_string();
        let label = match self.runs.shown() {
            Some(ix) => format!("{}/{count}", ix + 1),
            None => count,
        };
        let view = cx.entity().downgrade();
        Some(
            Button::new("results-runs")
                .ghost()
                .compact()
                .xsmall()
                .icon(AssetIconName::RotateCcwClock)
                .label(label)
                .tooltip(tr("results.runs.tooltip"))
                .dropdown_caret(true)
                .dropdown_menu(move |menu, _, cx| {
                    let Some(panel) = view.upgrade() else {
                        return menu;
                    };
                    let runs = &panel.read(cx).runs;
                    let mut menu = menu.scrollable(true).max_h(px(360.));
                    for (ix, run) in (0..runs.len())
                        .rev()
                        .filter_map(|ix| Some((ix, runs.get(ix)?)))
                    {
                        let view = view.clone();
                        let mut item = PopupMenuItem::new(run.label())
                            .checked(runs.shown() == Some(ix))
                            .on_click(move |_, window, cx| {
                                view.update(cx, |this, cx| this.show_run(ix, window, cx))
                                    .ok();
                            });
                        if runs.is_pinned(ix) {
                            item = item.icon(AssetIconName::Pin);
                        }
                        menu = menu.item(item);
                    }
                    let Some(ix) = runs.shown() else {
                        return menu;
                    };
                    let (label, icon) = if runs.is_pinned(ix) {
                        ("results.runs.unpin", AssetIconName::PinOff)
                    } else {
                        ("results.runs.pin", AssetIconName::Pin)
                    };
                    let view = view.clone();
                    menu.separator()
                        .item(
                            PopupMenuItem::new(tr(label))
                                .icon(icon)
                                .on_click(move |_, _, cx| {
                                    view.update(cx, |this, cx| {
                                        this.runs.toggle_pin(ix);
                                        cx.notify();
                                    })
                                    .ok();
                                }),
                        )
                })
                .into_any_element(),
        )
    }

    /// Show the apply action only while the draft differs from the displayed filter.
    fn render_filter_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let stats = self.table.read(cx).delegate().stats.clone();
        let applied = self.table.read(cx).delegate().filter.trim();
        let pending = self.filter_input.read(cx).value().trim() != applied;
        let selected = self
            .table
            .read(cx)
            .delegate()
            .selection
            .filter(|range| !range.is_one())
            .map(|range| {
                let (rows, columns) = range.size();
                let mut size = trf(
                    "results.selection.size",
                    &[&group_digits(rows as u64), &columns.to_string()],
                );
                // Of one number the four are that number.
                if let Some(stats) = stats.filter(|stats| stats.count > 1) {
                    // Said when the average is over fewer than the cells.
                    if stats.count < rows * columns {
                        size.push_str(" · ");
                        size.push_str(&trf(
                            "results.selection.count",
                            &[&group_digits(stats.count as u64)],
                        ));
                    }
                    size.push_str(" · ");
                    size.push_str(&trf(
                        "results.selection.stats",
                        &[&stats.sum, &stats.average, &stats.min, &stats.max],
                    ));
                }
                size
            });
        let to_query = self.filtered_query(cx).is_some();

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
                    .w(crate::workspace::ui::scale::design(200.))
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
            .when(pending && !applied.is_empty(), |bar| {
                let message = trf("results.filter.applied", &[applied]);
                bar.child(
                    div()
                        .id("current-table-filter")
                        .role(Role::Status)
                        .aria_label(message.clone())
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(message),
                )
            })
            .when(to_query, |bar| {
                bar.child(
                    Button::new("filter-to-query")
                        .small()
                        .ghost()
                        .icon(AssetIconName::SquareTerminal)
                        .label(tr("results.filter.to_query"))
                        .tooltip(tr("results.filter.to_query.tooltip"))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_filtered_query(window, cx)),
                        ),
                )
            })
            .child(div().flex_1())
            .when_some(selected, |bar, size| {
                bar.child(
                    div()
                        .id("selection-size")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(size.clone())
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(size),
                )
            })
    }
}

impl Render for ResultsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            .child(crate::workspace::ui::tour::anchor(
                crate::workspace::ui::tour::Target::Results,
            ))
            .child(self.render_header(cx))
            .when(self.tab != ResultsTab::Plan, |panel| {
                panel
                    .children(self.render_past_run(cx))
                    .children(self.render_script_steps(cx))
            })
            .when_some(self.analysis_scope(cx), |panel, message| {
                panel.child(
                    div()
                        .id("analysis-filter-scope")
                        .role(Role::Status)
                        .aria_label(message.clone())
                        .w_full()
                        .px_3()
                        .py_1()
                        .text_sm()
                        .bg(cx.theme().muted)
                        .child(message),
                )
            })
            .child(div().flex_1().min_h_0().child(match self.tab {
                ResultsTab::Table => self.render_table_content(cx),
                ResultsTab::Chart => self.render_chart_content(cx),
                ResultsTab::Overview => self.render_overview_content(cx),
                ResultsTab::Plan => self.render_plan_content(cx),
            }))
    }
}

fn shown_of(outcome: anyhow::Result<QueryOutcome>) -> Shown {
    match outcome {
        Ok(QueryOutcome::Rows(result)) => Shown::Rows(Rc::new(result)),
        Ok(QueryOutcome::Affected { count, elapsed_ms }) => Shown::Affected { count, elapsed_ms },
        Err(e) => Shown::Failed(e.to_string()),
    }
}

/// Widest a time bar gets: the operator that took every second of the query.
const PROFILE_BAR_WIDTH: f32 = 96.;
/// The time beside that bar.
const PROFILE_TIME_WIDTH: f32 = 64.;
/// How far apart the plan tree's columns stand: a branch is one further in.
const PLAN_INDENT: f32 = 16.;
/// The dot that stands for an operator, on its column's line.
const PLAN_DOT: f32 = 6.;
/// The space over and under a plan tree's row, and the height of its first
/// line: the dot stands at that line's middle. In rems, as the text is.
const PLAN_ROW_PAD: f32 = 0.375;
const PLAN_TITLE_HEIGHT: f32 = 1.25;
/// An estimate this many times off the real row count, either way, is
/// flagged: that is the size of miss that makes a join build on the
/// wrong side.
const MISESTIMATE_FACTOR: f64 = 10.;

/// The plan tree, one line per operator: its own time as a share of the
/// query, the rows it produced against the optimizer's estimate, and what
/// it did (filters, keys, projections) beneath.
fn render_profile(profile: &QueryProfile, cx: &mut Context<ResultsPanel>) -> AnyElement {
    let lines = plan_lines(&profile.roots);
    let total = profile.operator_seconds.max(f64::EPSILON);
    let hottest = profile.hottest().map(|n| n as *const PlanNode);
    let hottest_label = profile.hottest().map(|n| {
        trf(
            "results.profile.hottest",
            &[&n.name, &crate::compute::query::format_seconds(n.seconds)],
        )
    });

    let measure = measure_button(tr("results.plan.measure_again"), cx);
    let rows = lines.into_iter().enumerate().map(|(ix, line)| {
        let node = line.node;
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
        let title = h_flex()
            .h(rems(PLAN_TITLE_HEIGHT))
            .gap_3()
            .child(
                div()
                    .font_semibold()
                    .when(is_hottest, |d| d.text_color(cx.theme().danger))
                    .child(operator_label(&node.name)),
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
            });
        let dot = is_hottest.then(|| cx.theme().danger);
        // The bars and times stand in columns of their own, before the tree:
        // indented with it, one could not be read against another.
        h_flex()
            .id(("profile-node", ix))
            .items_stretch()
            .gap_3()
            .child(
                h_flex()
                    .flex_none()
                    .self_start()
                    .pt(rems(PLAN_ROW_PAD))
                    .h(rems(PLAN_ROW_PAD + PLAN_TITLE_HEIGHT))
                    .gap_3()
                    .child(
                        div()
                            .w(px(PROFILE_BAR_WIDTH))
                            .h(px(6.))
                            .flex_none()
                            .rounded_full()
                            .bg(cx.theme().border)
                            .child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .w(px(PROFILE_BAR_WIDTH * share))
                                    .bg(bar_color),
                            ),
                    )
                    .child(
                        div()
                            .w(px(PROFILE_TIME_WIDTH))
                            .flex_none()
                            .text_right()
                            .when(is_hottest, |d| d.text_color(cx.theme().danger))
                            .child(crate::compute::query::format_seconds(node.seconds)),
                    ),
            )
            .child(plan_row(&line, dot, cx).flex_1().child(title).children(
                node.details.iter().map(|(key, value)| {
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .truncate()
                        .child(format!("{key}: {}", value.replace('\n', " ")))
                }),
            ))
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
                        &crate::workspace::state::format_duration(profile.elapsed_ms as i64),
                        &crate::compute::query::format_seconds(profile.operator_seconds),
                    ],
                ))
                .when_some(hottest_label, |row, label| {
                    row.child(div().text_color(cx.theme().danger).child(label))
                })
                .child(div().flex_1())
                .child(measure),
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

/// An unrun plan: each operator under the one that reads it, with the
/// optimizer's row estimate and what it does. DuckDB's own box drawing is
/// kept for a plan its JSON did not give.
fn render_explain(explained: &Explained, cx: &mut Context<ResultsPanel>) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let header = h_flex()
        .px_3()
        .py_2()
        .gap_3()
        .child(
            div()
                .flex_1()
                .text_xs()
                .text_color(muted)
                .child(tr("results.plan.estimated")),
        )
        .child(measure_button(tr("results.plan.measure"), cx));
    let body = v_flex()
        .id("explain-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px_3()
        .pb_3()
        .text_xs();
    if explained.roots.is_empty() {
        return v_flex()
            .size_full()
            .child(header)
            .child(
                body.font_family(cx.theme().mono_font_family.clone())
                    .children(explained.lines.iter().map(|line| div().child(line.clone()))),
            )
            .into_any_element();
    }
    let rows = plan_lines(&explained.roots).into_iter().map(|line| {
        let node = line.node;
        plan_row(&line, None, cx)
            .gap_0p5()
            .child(
                h_flex()
                    .h(rems(PLAN_TITLE_HEIGHT))
                    .gap_2()
                    .items_baseline()
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .child(operator_label(&node.name)),
                    )
                    .when_some(node.estimated, |row, est| {
                        row.child(
                            div()
                                .text_color(muted)
                                .child(trf("results.explain.estimated", &[&group_digits(est)])),
                        )
                    }),
            )
            .children(node.details.iter().map(|(key, value)| {
                h_flex()
                    .gap_1()
                    .items_start()
                    .child(div().flex_none().text_color(muted).child(format!("{key}:")))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(value.replace('\n', " ")),
                    )
            }))
    });
    v_flex()
        .size_full()
        .child(header)
        .child(body.children(rows))
        .into_any_element()
}

/// Runs the query for what each operator of its plan costs.
fn measure_button(label: &'static str, cx: &mut Context<ResultsPanel>) -> Button {
    Button::new("measure-plan")
        .outline()
        .xsmall()
        .icon(AssetIconName::Gauge)
        .label(label)
        .tooltip(tr("results.plan.measure.tooltip"))
        .on_click(cx.listener(|_, _, _, cx| cx.emit(PlanRequest::Profile)))
}

/// `HASH_GROUP_BY` → `Hash Group By`, as DuckDB's own plan text names it.
fn operator_label(name: &str) -> String {
    name.split('_')
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            chars.next().map_or_else(String::new, |first| {
                first
                    .to_uppercase()
                    .chain(chars.flat_map(char::to_lowercase))
                    .collect()
            })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// An operator's line in the plan tree. One that feeds the operator above
/// alone stands right under it, in the same column; where several feed one, as
/// they do a join, each starts a branch one column further in. So the tree
/// goes only as far right as the plan forks, not as far as it is long.
struct PlanLine<'a> {
    node: &'a PlanNode,
    column: usize,
    link: PlanLink,
    /// The columns whose lines pass this one by, on the way to a later branch.
    passing: Vec<usize>,
}

/// How an operator hangs from the one that reads it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum PlanLink {
    Root,
    Straight,
    /// One of several; `last` when no other follows it.
    Branch {
        last: bool,
    },
}

/// The plan in reading order, each operator placed in the tree.
fn plan_lines(roots: &[PlanNode]) -> Vec<PlanLine<'_>> {
    fn walk<'a>(
        node: &'a PlanNode,
        column: usize,
        link: PlanLink,
        passing: &mut Vec<usize>,
        out: &mut Vec<PlanLine<'a>>,
    ) {
        out.push(PlanLine {
            node,
            column,
            link,
            passing: passing.clone(),
        });
        // What stands under this one is passed by the line to its siblings.
        let passed = link == PlanLink::Branch { last: false };
        if passed {
            passing.push(column - 1);
        }
        if let [only] = node.children.as_slice() {
            walk(only, column, PlanLink::Straight, passing, out);
        } else {
            for (ix, child) in node.children.iter().enumerate() {
                let last = ix + 1 == node.children.len();
                walk(child, column + 1, PlanLink::Branch { last }, passing, out);
            }
        }
        if passed {
            passing.pop();
        }
    }
    let mut out = Vec::new();
    for root in roots {
        walk(root, 0, PlanLink::Root, &mut Vec::new(), &mut out);
    }
    out
}

/// A plan tree's row, to be filled with what it says: its dot, and the lines
/// that tie it to the operators it reads and is read by. Rows stand with no
/// gap between them, so that the lines meet.
fn plan_row(line: &PlanLine, dot: Option<Hsla>, cx: &App) -> Div {
    let color = cx.theme().muted_foreground.opacity(0.35);
    let middle = rems(PLAN_ROW_PAD + PLAN_TITLE_HEIGHT / 2.);
    let x = |column: usize| px(column as f32 * PLAN_INDENT + PLAN_DOT / 2.);
    let down = |column: usize| div().absolute().left(x(column)).w(px(1.)).bg(color);
    let mut lines: Vec<Div> = line
        .passing
        .iter()
        .map(|&column| down(column).top_0().bottom_0())
        .collect();
    match line.link {
        PlanLink::Root => {}
        PlanLink::Straight => lines.push(down(line.column).top_0().h(middle)),
        PlanLink::Branch { last } => {
            let from = line.column - 1;
            lines.push(if last {
                down(from).top_0().h(middle)
            } else {
                down(from).top_0().bottom_0()
            });
            lines.push(
                div()
                    .absolute()
                    .left(x(from))
                    .top(middle)
                    .w(px(PLAN_INDENT))
                    .h(px(1.))
                    .bg(color),
            );
        }
    }
    if !line.node.children.is_empty() {
        lines.push(down(line.column).top(middle).bottom_0());
    }
    v_flex()
        .relative()
        .min_w_0()
        .py(rems(PLAN_ROW_PAD))
        .pl(px(line.column as f32 * PLAN_INDENT + PLAN_DOT + 10.))
        .children(lines)
        .child(
            div()
                .absolute()
                .left(px(line.column as f32 * PLAN_INDENT))
                .top(middle)
                .mt(px(-PLAN_DOT / 2.))
                .size(px(PLAN_DOT))
                .rounded_full()
                .bg(dot.unwrap_or(cx.theme().muted_foreground)),
        )
}

/// See [`ResultsPanel::remote_compute`].
fn remote_compute_of(execution: &crate::compute::execution::Execution) -> Option<(String, String)> {
    let described = execution.describe();
    if described["target"] == "local" {
        return None;
    }
    let engine =
        crate::workspace::ui::run_target::engine_name(described["engine"].as_str().unwrap_or(""));
    let place = [
        described["region"].as_str(),
        described["workgroup"].as_str(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("/");
    let name = if place.is_empty() {
        engine
    } else {
        format!("{engine} · {place}")
    };
    let mut tip = trf("results.compute.remote.tooltip", &[&name]);
    if let Some(id) = described["execution_id"].as_str() {
        tip.push(' ');
        tip.push_str(&trf("results.compute.remote.id", &[id]));
    }
    Some((trf("results.compute.remote", &[&name]), tip))
}

/// `1234567` → `1,234,567`.
pub(crate) fn group_digits(n: impl Into<u128>) -> String {
    let digits = n.into().to_string();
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

fn failed_state(message: &str) -> AnyElement {
    div()
        .size_full()
        .p_3()
        .child(
            Alert::error("query-error", with_date_part_hint(message))
                .title(tr("results.failed.title")),
        )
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

/// A failed query's message, with a line on quoting the date part when
/// the failure was SQL Server's `date_trunc(month, …)` habit, on single
/// quotes when a string was written in double ones, or on where to go when
/// a `SET` was refused because DuckDB reads the setting only as it opens.
fn with_date_part_hint(message: &str) -> String {
    if let Some(part) = crate::compute::query::unquoted_date_part(message) {
        return format!(
            "{message}\n\n{}",
            trf(
                "results.failed.date_part_hint",
                &[&part.to_ascii_lowercase()]
            )
        );
    }
    if let Some(text) = crate::compute::query::double_quoted_string(message) {
        let quoted = format!("'{}'", text.replace('\'', "''"));
        return format!(
            "{message}\n\n{}",
            trf("results.failed.double_quote_hint", &[&quoted])
        );
    }
    if let Some(setting) = crate::compute::query::open_time_setting(message) {
        let hint = match setting {
            "allow_unsigned_extensions" => tr("results.failed.unsigned_setting_hint").to_string(),
            "allow_community_extensions" | "enable_external_access" => {
                trf("results.failed.turned_off_setting_hint", &[setting])
            }
            _ => trf("results.failed.open_time_setting_hint", &[setting]),
        };
        return format!("{message}\n\n{hint}");
    }
    message.to_string()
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

#[cfg(test)]
mod tests {
    /// What the failed-query alert shows under DuckDB's own words when a
    /// `SET` is refused because the database is already open.
    #[test]
    fn a_set_refused_while_the_database_is_open_says_where_to_go() {
        use crate::i18n::{tr, trf};
        let shown = |message: &str| super::with_date_part_hint(message);
        let unsigned = "Invalid Input Error: Cannot change allow_unsigned_extensions setting while database is running";
        assert_eq!(
            shown(unsigned),
            format!(
                "{unsigned}\n\n{}",
                tr("results.failed.unsigned_setting_hint")
            )
        );
        let external =
            "Invalid Input Error: Cannot enable external access while database is running";
        assert_eq!(
            shown(external),
            format!(
                "{external}\n\n{}",
                trf(
                    "results.failed.turned_off_setting_hint",
                    &["enable_external_access"]
                )
            )
        );
        let access = "Invalid Input Error: Cannot change access_mode setting while database is running - it must be set when opening or attaching the database";
        assert_eq!(
            shown(access),
            format!(
                "{access}\n\n{}",
                trf("results.failed.open_time_setting_hint", &["access_mode"])
            )
        );
        let other = "Syntax Error: Must have at least 1 thread!";
        assert_eq!(shown(other), other);
    }

    #[test]
    fn a_remote_run_names_where_it_ran_and_its_execution() {
        use crate::compute::execution::Place;
        let ran = crate::compute::script::run_on(&Place::Mock, "SELECT * FROM people");
        let (label, tip) = super::remote_compute_of(&ran.execution).unwrap();
        assert_eq!(label, crate::i18n::trf("results.compute.remote", &["Mock"]));
        assert!(tip.contains("mock-1"), "{tip}");
        // A local run says nothing more than it did.
        let local = crate::compute::script::run_of(
            &duckdb::Connection::open_in_memory().unwrap(),
            "SELECT 1",
        );
        assert!(super::remote_compute_of(&local.execution).is_none());
    }
    use super::{
        filter_row_indices, fit_column_width, overview_relation, ResultTableDelegate,
        MAX_FIT_WIDTH, MIN_FIT_WIDTH,
    };
    use crate::compute::query::{ColumnKind, ColumnMeta, QueryResult};
    use crate::test_support::Opened as _;
    use gpui_kit::component::table::ColumnSort;
    use std::rc::Rc;

    #[test]
    fn wide_rows_have_distinct_cell_ids() {
        assert_ne!(
            super::cell_index(0, 10_000, 10_001),
            super::cell_index(1, 0, 10_001)
        );
    }

    #[test]
    fn sorting_keeps_adjacent_large_ids_and_decimals_distinct() {
        for (ty, higher, lower) in [
            ("Int64", "9007199254740993", "9007199254740992"),
            ("Int64", "-9007199254740992", "-9007199254740993"),
            ("UInt64", "18446744073709551615", "18446744073709551614"),
            (
                "Decimal128(22, 2)",
                "10000000000000000.00",
                "9999999999999999.99",
            ),
        ] {
            let result = QueryResult {
                columns: vec![ColumnMeta {
                    name: "id".into(),
                    duck_type: ty.into(),
                    kind: ColumnKind::Numeric,
                }],
                rows: [higher, lower, "NULL", lower]
                    .map(|v| vec![v.to_string()])
                    .into(),
                elapsed_ms: 0,
                truncated: false,
                text_nulls: Default::default(),
            };
            assert_eq!(
                super::sorted_rows(&result, 0, ColumnSort::Ascending),
                [1, 3, 0, 2]
            );
            assert_eq!(
                super::sorted_rows(&result, 0, ColumnSort::Descending),
                [0, 1, 3, 2]
            );
        }
    }

    #[test]
    fn numeric_sort_orders_infinities_text_and_nulls() {
        let result = QueryResult {
            columns: vec![ColumnMeta {
                name: "v".into(),
                duck_type: "DOUBLE".into(),
                kind: ColumnKind::Numeric,
            }],
            rows: ["8", "ZZ", "-inf", "inf", "NULL"]
                .iter()
                .map(|value| vec![value.to_string()])
                .collect(),
            elapsed_ms: 0,
            truncated: false,
            text_nulls: Default::default(),
        };
        assert_eq!(
            super::sorted_rows(&result, 0, ColumnSort::Ascending),
            [2, 0, 3, 1, 4]
        );
        assert_eq!(
            super::sorted_rows(&result, 0, ColumnSort::Descending),
            [1, 3, 0, 2, 4]
        );
    }

    #[gpui_kit::test]
    fn header_clicks_sort_real_bigint_results(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::component::{Theme, ThemeMode};
        use gpui_kit::test::TestWindowExt;
        use gpui_kit::AppContext;

        let (window, panel) = cx
            .update(|cx| {
                gpui_kit::init(cx);
                Theme::change(ThemeMode::Light, None, cx);
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| super::ResultsPanel::new(window, cx))
                })
            })
            .opened(cx)
            .unwrap();
        let sql = "SELECT * FROM (VALUES (1), (9007199254740993), (9007199254740992)) t(id)";
        let crate::compute::query::QueryOutcome::Rows(result) =
            crate::compute::query::run_of(&duckdb::Connection::open_in_memory().unwrap(), sql)
                .unwrap()
        else {
            panic!("expected rows")
        };
        cx.update_window(window, |_, window, cx| {
            panel.update(cx, |panel, cx| {
                panel.show(&super::Shown::Rows(Rc::new(result)), sql, window, cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        for expected in [[1, 2, 0], [0, 2, 1], [0, 1, 2]] {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.click(("icon-sort", 1usize), cx);
                let table = panel.read(cx).table.read(cx).delegate();
                assert_eq!([0, 1, 2].map(|row| table.source_row(row)), expected);
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn table_filter_can_be_applied_by_click_or_enter_and_cleared(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::component::{Theme, ThemeMode};
        use gpui_kit::test::TestWindowExt;
        use gpui_kit::AppContext;

        let (window, panel) = cx
            .update(|cx| {
                gpui_kit::init(cx);
                Theme::change(ThemeMode::Light, None, cx);
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| super::ResultsPanel::new(window, cx))
                })
            })
            .opened(cx)
            .unwrap();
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
                text_nulls: Default::default(),
            };
            panel.update(cx, |panel, cx| {
                panel.show(
                    &super::Shown::Rows(Rc::new(result)),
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
            Rc::new(QueryResult {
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
                text_nulls: Default::default(),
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
        table.set_result(Rc::new(QueryResult {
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
            text_nulls: Default::default(),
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
            let statement = crate::compute::query::single_statement(sql).unwrap();
            let relation = overview_relation(statement);
            assert!(
                crate::compute::overview::overview_of(&conn, &relation).is_ok(),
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
    use crate::test_support::Opened as _;
    use gpui_kit::component::{Theme, ThemeMode};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        px, size, AppContext, Bounds, Point, TestAppContext, WindowBounds, WindowOptions,
    };

    use super::ResultsPanel;

    /// A chain of operators stands in one column; only a join's sides start
    /// columns of their own, and the line to the second passes all of the
    /// first.
    #[test]
    fn a_plan_goes_right_only_where_it_forks() {
        use super::{plan_lines, PlanLink, PlanNode};
        fn node(name: &str, children: Vec<PlanNode>) -> PlanNode {
            PlanNode {
                name: name.into(),
                seconds: 0.,
                rows: 0,
                estimated: None,
                details: Vec::new(),
                children,
            }
        }
        let left = node("filter", vec![node("scan a", vec![])]);
        let right = node("group", vec![node("scan b", vec![])]);
        let roots = [node(
            "order",
            vec![node("project", vec![node("join", vec![left, right])])],
        )];
        let placed: Vec<_> = plan_lines(&roots)
            .into_iter()
            .map(|line| (line.node.name.clone(), line.column, line.link, line.passing))
            .collect();
        let branch = |last| PlanLink::Branch { last };
        let expected = [
            ("order", 0, PlanLink::Root, vec![]),
            ("project", 0, PlanLink::Straight, vec![]),
            ("join", 0, PlanLink::Straight, vec![]),
            ("filter", 1, branch(false), vec![]),
            ("scan a", 1, PlanLink::Straight, vec![0]),
            ("group", 1, branch(true), vec![]),
            ("scan b", 1, PlanLink::Straight, vec![]),
        ]
        .map(|(name, column, link, passing)| (name.to_string(), column, link, passing));
        assert_eq!(placed, expected);
    }

    /// A real profile paints, and the panel's state summary — what
    /// `ducklocal open --state` hands an agent — carries every operator.
    #[gpui_kit::test]
    fn a_profile_paints_and_reports_every_operator(cx: &mut TestAppContext) {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE t AS SELECT range AS i, range % 7 AS g FROM range(50000)")
            .unwrap();
        let profile = crate::compute::query::profile_of(
            &conn,
            "SELECT g, count(*) FROM t WHERE i > 10 GROUP BY g ORDER BY g",
        )
        .unwrap();
        fn count(node: &crate::compute::query::PlanNode) -> usize {
            1 + node.children.iter().map(count).sum::<usize>()
        }
        let operators: usize = profile.roots.iter().map(count).sum();

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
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
            .opened(cx)
            .expect("open test window");

        cx.update_window(window, |_, window, cx| {
            panel.update(cx, |panel, cx| {
                let request = panel.start_plan("SELECT 1", cx);
                panel.tab = super::ResultsTab::Plan;
                assert_eq!(panel.summary()["status"], "running");
                let plan = super::PlanView::Profiled(std::rc::Rc::new(profile));
                assert!(panel.set_plan(request, plan, cx));
                let late = super::PlanView::Failed("late".into());
                assert!(!panel.set_plan(request - 1, late, cx));
            });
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

    /// Cells are selected as in a spreadsheet — dragged over, shift-clicked,
    /// by the row numbers or the keyboard — and copied as one pastes them.
    #[gpui_kit::test]
    fn cells_are_selected_together_and_copied(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let _guard = crate::compute::db::connection_guard();
        crate::compute::db::open_memory().unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
        });
        let (window, panel) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ResultsPanel::new(window, cx))
                })
            })
            .opened(cx)
            .expect("open test window");
        let sql = "SELECT range AS id, 'k' || range AS kind, range * 2 AS twice FROM range(6)";
        let outcome = crate::compute::query::run(sql);
        cx.update_window(window, |_, window, cx| {
            panel.update(cx, |panel, cx| {
                panel.set_outcome(outcome, sql.to_string(), window, cx)
            });
            window.render_frame(cx);
        })
        .unwrap();
        let cell = |row: u64, col: u64| ("table-cell", (row << 32) | col);
        let copied = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            cx.update(|cx| {
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("nothing".into()))
            });
            cx.simulate_keystrokes(window, "secondary-c");
            cx.run_until_parked();
            cx.update(|cx| cx.read_from_clipboard().unwrap().text().unwrap())
        };

        // Dragged from the bottom right to the top left.
        cx.update_window(window, |_, window, cx| {
            window.drag_to(cell(2, 2), cell(1, 1), cx);
        })
        .unwrap();
        assert_eq!(copied(cx), "1\tk1\n2\tk2");
        // The drag is over: the pointer passing by selects nothing more.
        cx.update_window(window, |_, window, cx| window.hover(cell(4, 3), cx))
            .unwrap();
        assert_eq!(copied(cx), "1\tk1\n2\tk2");

        // Shift reaches from where the selection began.
        let shift = gpui_kit::Modifiers {
            shift: true,
            ..Default::default()
        };
        cx.update_window(window, |_, window, cx| {
            window.click(cell(0, 2), cx);
            window.click_with_modifiers(cell(1, 3), shift, cx);
        })
        .unwrap();
        assert_eq!(copied(cx), "k0\t0\nk1\t2");
        cx.simulate_keystrokes(window, "shift-left");
        assert_eq!(copied(cx), "k0\nk1");
        cx.simulate_keystrokes(window, "down");
        assert_eq!(copied(cx), "k2");

        // The row numbers are their whole rows.
        cx.update_window(window, |_, window, cx| {
            window.drag_to(cell(0, 0), cell(1, 0), cx);
        })
        .unwrap();
        assert_eq!(copied(cx), "0\tk0\t0\n1\tk1\t2");

        cx.simulate_keystrokes(window, "secondary-a");
        assert_eq!(copied(cx).lines().count(), 6);
        cx.simulate_keystrokes(window, "escape");
        assert_eq!(copied(cx), "nothing");
    }

    /// With column stats on, a click in the table shows the statistics of the
    /// column clicked, over the whole result; off, a click asks for nothing.
    #[gpui_kit::test]
    fn a_clicked_column_shows_its_statistics_beside_the_table(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let _guard = crate::compute::db::connection_guard();
        crate::compute::db::open_memory().unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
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
            .opened(cx)
            .expect("open test window");
        let sql = "SELECT range AS id, ['a', 'b'][range % 2 + 1] AS kind FROM range(10)";
        let outcome = crate::compute::query::run(sql);
        let click = |cx: &mut TestAppContext, col: usize| {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                // The table's own cell — its first row, its column packed low —
                // by its edge: the copy button can be in the middle.
                let edge = Point {
                    x: px(3.),
                    y: px(10.),
                };
                window.click_at(("table-cell", col as u64), edge, cx);
                window.render_frame(cx);
            })
            .unwrap();
            cx.run_until_parked();
        };
        let selected =
            |cx: &mut TestAppContext| cx.update(|cx| panel.read(cx).overview.read(cx).selected());
        cx.update_window(window, |_, window, cx| {
            panel.update(cx, |panel, cx| {
                panel.set_outcome(outcome, sql.to_string(), window, cx)
            });
            window.render_frame(cx);
        })
        .unwrap();

        click(cx, 2);
        assert!(cx.update(|cx| panel.read(cx).overview.read(cx).is_idle()));

        cx.update_window(window, |_, window, cx| window.click("results-beside", cx))
            .unwrap();
        assert!(cx.update(|cx| panel.read(cx).beside_shown));
        for (col, name) in [(2, "kind"), (1, "id")] {
            click(cx, col);
            for _ in 0..500 {
                cx.run_until_parked();
                if selected(cx) == Some((name.to_string(), true)) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert_eq!(selected(cx), Some((name.to_string(), true)));
            cx.update_window(window, |_, window, cx| window.render_frame(cx))
                .unwrap();
        }
        // The row numbers are no column: the last one stays.
        click(cx, 0);
        assert_eq!(selected(cx), Some(("id".to_string(), true)));
        // The keyboard moves along the row, and the statistics with it.
        click(cx, 1);
        cx.simulate_keystrokes(window, "right");
        cx.run_until_parked();
        assert_eq!(selected(cx), Some(("kind".to_string(), true)));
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
        let (shell, mut columns) = crate::compute::overview::overview_of(&conn, "t").unwrap();
        // Three profiled, one not yet, one failed.
        columns.truncate(3);

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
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
            .opened(cx)
            .expect("open test window");
        cx.update_window(window, |_, window, cx| {
            panel.update(cx, |panel, cx| {
                panel.tab = super::ResultsTab::Overview;
                // The columns as a model reads them: a label, a measure,
                // one it does not name.
                let meanings = crate::workspace::model_meanings::Meanings {
                    model: "things".into(),
                    path: "model.ossie.yaml".into(),
                    metrics: 2,
                    columns: (0..shell.columns.len())
                        .map(|ix| {
                            (ix < 2).then(|| crate::workspace::model_meanings::Meaning {
                                label: Some(format!("名字 {ix}")),
                                measure: ix == 0,
                            })
                        })
                        .collect(),
                };
                panel.overview.update(cx, |overview, cx| {
                    overview.show_profiled(
                        "t",
                        shell.clone(),
                        columns.clone(),
                        crate::workspace::model_meanings::Described::Model(meanings),
                        cx,
                    )
                });
                cx.notify();
            });
            // The list, its header and the first column's details.
            window.render_frame(cx);
            assert!(window.find("overview-model").bounds().size.width > px(0.));

            // With no model, the offer to make one.
            panel.update(cx, |panel, cx| {
                panel.overview.update(cx, |overview, cx| {
                    overview.show_profiled(
                        "t",
                        shell,
                        columns,
                        crate::workspace::model_meanings::Described::Offer {
                            table: "t".into(),
                            file: "/data/t.csv".into(),
                        },
                        cx,
                    )
                });
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.find("overview-make-model").bounds().size.width > px(0.));
        })
        .unwrap();
    }
}
