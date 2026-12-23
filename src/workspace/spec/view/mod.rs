//! The view half of a `.dash` spec: the file as a workspace tab.
//!
//! `mod.rs` checks a spec without a window; this module draws one. A
//! `Dashboard` parses and validates its file, runs every query on the window's
//! connection, and lays the plots out on a twelve-column grid (see `grid.rs`):
//! each plot spans its `width` from its `left` and stands its `height`, and
//! a grid taller than the tab scrolls. A plot's grip moves it and its corner
//! resizes it, the others making room as it goes; letting go writes the
//! layout into the source as an unsaved edit, and saving keeps it. The data a plot draws is
//! `prepare`'s business; the view only renders what it prepares. A plot whose
//! query failed, or whose columns do not resolve, shows the reason in its own
//! panel: one bad plot never takes the dashboard down. And a reload follows
//! the app rule: a spec that no longer validates never replaces a working
//! dashboard — the previous one stays up and the reason appears above it.
//!
//! One chart note: the catalog's `BarChart` and `LineChart` draw a single
//! series and its one multi-series chart fills areas, so every `bar`, a
//! pivoted `line` and every `scatter` are drawn by the plots in `plot.rs` —
//! grouped bars, bare lines, unconnected dots — on the same primitives the
//! catalog charts compose.
//!
//! A `filter` block makes a plot pickable: a click on a bar, or on a table's
//! row, picks a value, and every query that reads `$name` re-runs with it —
//! only those, and only when the SQL they would run has changed; the picking
//! plot's own queries never narrow (see `filter.rs`). The picks show as chips
//! above the plots, each clearing its own; a click on the picked bar again
//! clears it too.
//!
//! The toolbar's source toggle swaps the whole body for the spec's text in an
//! editor — not a read-only one: the source is where a dashboard is fixed.
//! Edits are written back with the save button or ⌘S, and a save reloads; a
//! save whose spec no longer validates keeps the last working dashboard up
//! and says why above it. While the buffer holds unsaved edits the tab shows
//! a dirty dot, and an external change to the file is a conflict banner
//! rather than a silent overwrite; with a clean buffer it just reloads.

mod chart;
mod glide;
mod presence;
mod review;
mod table;

pub(crate) use chart::{standalone_plot, standalone_plot_height};
pub(crate) use table::{completion_response, is_spec_completion_trigger, SpecCompletionProvider};

#[cfg(test)]
use chart::CARD_VALUE_MIN;
use chart::{
    card_value_size, chart_element, empty_chart, info_mark, render_card, render_text, CARD_INSET,
    CARD_PADDING, CARD_VALUE_MAX, PIE_RADIUS,
};
use review::Review;
use table::SpecTableDelegate;

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use super::format::short_text;
use super::presence::Presence;
use super::proposal::{self, Proposal};
use super::wheel::WheelLatch;
use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::base::{InteractiveElementExt as _, ScrollBounce};
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Editor, EditorState, Input, InputEvent, InputState, TabSize};
use gpui_kit::component::menu::DropdownMenu;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::table::{DataTable, TableEvent, TableState};
use gpui_kit::component::{h_flex, v_flex, ActiveTheme, Icon, IconName, Sizable, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::TestSupportExt as _;
use gpui_kit::*;

use crate::compute::query::{QueryOutcome, QueryResult};
use crate::i18n::{tr, trf};
use crate::workspace::spec::comment_card::CommentCard;
use crate::workspace::spec::comments::{self, Author, Comments};
use crate::workspace::spec::filter::Pick;
use crate::workspace::spec::grid::{self, Placement, Rect, Slot};
use crate::workspace::spec::model::{self, Spec};
use crate::workspace::spec::plot::{heat_key, GroupedBars};
use crate::workspace::spec::prepare::{
    keep_series_colors, keep_series_order, prepare, sort_series_by_name, PreparedPlot,
};
use crate::workspace::spec::watch::{Debounce, FileStamp, POLL_INTERVAL};
use crate::workspace::ui::chart::{legend_row, map_notes, picking_legend_row, pie_parts, PieLook};

/// A plot panel's default height and the least it is drawn at; the most
/// is what a blown-up plot takes in a notebook.
const PLOT_DEFAULT: f32 = 300.;
const PLOT_MIN: f32 = 160.;
const PLOT_MAX: f32 = 800.;
/// A row of nothing but cards holds one number each: it starts short.
const CARD_DEFAULT: f32 = 104.;
/// A card with a note under its value needs a line more.
const CARD_NOTED: f32 = 124.;
const CARD_MIN: f32 = 80.;
/// A row of nothing but text panels heads what follows: a title and a line.
const TEXT_DEFAULT: f32 = 76.;
/// A text panel's measures at the default interface size, for sizing its row
/// to its words: padding and gaps, the title's line, one line of words, and
/// one character's average width at the words' size.
const TEXT_PADDING: f32 = 30.;
const TEXT_TITLE: f32 = 34.;
const TEXT_LINE: f32 = 24.;
const TEXT_CHAR: f32 = 8.5;
/// The width a text panel is taken to have before the first layout.
const TEXT_ROOM_GUESS: f32 = 900.;
const TEXT_MIN: f32 = 40.;
/// The space between two plots' cards, and between the cards and the tab's
/// edges.
const PAGE_GAP: f32 = 4.;
/// The margin either side of a tab's grid. The tab's scrollbar stands in the
/// right one: over the panels it took the presses meant for their corners.
const PAGE_MARGIN: f32 = 12.;
/// How near a panel's right or bottom edge the pointer takes hold of it.
const EDGE_HOLD: f32 = 6.;
/// The room an embedded dashboard takes while it has no rows to measure:
/// loading, empty, or a spec that did not read.
const EMBEDDED_MIN_HEIGHT: f32 = 160.;
/// The strip along a panel's top that moves it: down to the title, and
/// across to where the panel's buttons begin.
const MOVE_STRIP_HEIGHT: f32 = 20.;
const MOVE_STRIP_END: f32 = 88.;
/// Where a panel's title line ends, which the grip stands beside.
const TITLE_BOTTOM: f32 = 41.;

/// A table plot's chrome around its rows — title, header row, padding — and
/// one row's height, for sizing a row of tables to its content; a table is
/// never drawn shorter than its chrome and one row.
const TABLE_CHROME: f32 = 84.;
const TABLE_ROW: f32 = 30.;

/// A `.dash` file open as a tab: its plots, and the run that produced them.
pub struct Dashboard {
    /// The spec's text when it is not a file's: a notebook's dash cell (see
    /// `Dashboard::embedded`). `path` is then the notebook, for relative
    /// paths to start beside.
    inline: Option<String>,
    /// How tall the rows stood together when last drawn, for an embedded
    /// dashboard's host to give it that much room.
    content_height: f32,
    /// The tab's id, baked into element ids so two dashboards never share
    /// a scroller.
    id: u64,
    path: PathBuf,
    /// Why nothing can be drawn: the spec itself did not read, parse or
    /// validate, and no earlier spec is still drawable. Per-plot failures live
    /// on the plot instead.
    spec_error: Option<String>,
    /// Why what is shown is out of date, while an earlier run still draws.
    stale_reason: Option<String>,
    plots: Vec<PreparedPlot>,
    /// The successful query results by query name, for the `table` plots that
    /// render the grid directly.
    results: HashMap<String, Arc<QueryResult>>,
    /// Table entities, one per table plot. They need a window to create, so
    /// they are built lazily at render and dropped on every landed run.
    tables: Vec<Option<Entity<TableState<SpecTableDelegate>>>>,
    running: bool,
    /// Whether the body shows the spec's source instead of the plots.
    showing_source: bool,
    /// The spec text as last read from (or written to) disk, or why it could
    /// not be read: the baseline the editor's dirty state is measured against.
    source: Option<Result<String, String>>,
    /// The editor the source view draws in, built lazily like the tables;
    /// `source_version`/`editor_version` pair so a re-read pushes to the
    /// editor once, and no render resets its scroll or cursor.
    source_editor: Option<Entity<EditorState>>,
    source_version: u64,
    editor_version: u64,
    /// The file's stamp as last written by us or reloaded by the watcher, so
    /// our own save does not come back as an "external" change.
    known_stamp: FileStamp,
    /// The file changed on disk while the buffer held unsaved edits. Shown as
    /// a banner; the buffer is never overwritten to resolve it — saving is
    /// the resolution.
    conflict: bool,
    /// Polls the spec file for external changes. Dropping it ends the
    /// watcher, which is how closing the tab stops watching.
    watcher: Option<Task<()>>,
    /// Which scroller the wheel gesture in progress moves: a table plot, or
    /// the stack it sits in (see `wheel`).
    wheel: WheelLatch,
    /// The spec the plots on screen came from: which filters exist and which
    /// plot each picks on.
    spec: Option<Arc<Spec>>,
    /// What each filter has picked, by filter name. Survives reloads for as
    /// long as the filter does.
    picks: HashMap<String, Pick>,
    /// Each query's last outcome and the SQL that produced it: a re-run after
    /// a pick reuses every query whose SQL the pick did not change.
    outcomes: Outcomes,
    /// A pick changed while a run was in flight: run again when it lands.
    refilter_pending: bool,
    /// A reload was requested while a run was in flight: run again when it lands.
    reload_pending: bool,
    /// The picks the plots on screen were drawn with, to tell which queries
    /// a new pick will re-run.
    ran_picks: HashMap<String, Pick>,
    /// What each typed filter has had typed into it and applied, by filter
    /// name; one not here reads its `default`. Blank is "filter nothing".
    typed: HashMap<String, String>,
    /// The typed text the plots on screen were drawn with.
    ran_typed: HashMap<String, String>,
    /// Each typed filter's box, by filter name, made when the spec first
    /// names it.
    typed_inputs: HashMap<String, (Entity<InputState>, Subscription)>,
    /// Why the text in a typed filter's box was not applied, by filter name.
    typed_errors: HashMap<String, String>,
    /// The queries the run in flight runs again rather than reuses, by name:
    /// their plots show that what they draw is about to change.
    pending: HashSet<String>,
    /// When every query last read its data afresh — a reload, not a pick
    /// that reused some results — for the toolbar's "updated" line.
    fetched_at: Option<std::time::SystemTime>,
    /// Redraws now and then so the "updated" line keeps up with the clock.
    _fresh_tick: Option<Task<()>>,
    /// Where each pickable plot was last laid out, by plot name, for a click
    /// to find its bar.
    plot_bounds: HashMap<String, Rc<Cell<Option<Bounds<Pixels>>>>>,
    /// The slice each pie's key has picked out, by plot name. A view of the
    /// pie, not a filter: no query runs again.
    pie_picked: HashMap<String, SharedString>,
    /// Row-selection subscriptions of the pickable tables, by table entity;
    /// dropped with them.
    table_subscriptions: Vec<(EntityId, Subscription)>,
    /// The plots turned over to show their SQL, by plot name.
    sql_shown: HashSet<String>,
    sql_styles: super::highlight::SqlStyleCache,
    /// The plot blown up to fill the dashboard, by plot name; Esc or its
    /// button puts it back on the grid.
    maximized: Option<String>,
    /// Takes Esc while a plot is blown up.
    focus: FocusHandle,
    /// Each card's value size for this frame, by plot index: the smallest
    /// any card in its grid row needs, so a row of numbers reads as one.
    card_sizes: HashMap<usize, f32>,
    /// The review threads on the plots, as last read from the comments file
    /// beside the spec (see `comments`), and why it could not be read.
    comments: Comments,
    comments_error: Option<String>,
    /// The plot whose comment card is open, by plot name.
    comment_open: Option<String>,
    /// Each plot's comment card, by plot name; built lazily at render, since
    /// its text box needs a window, and kept so a half-written comment
    /// survives the card closing.
    comment_cards: HashMap<String, Entity<CommentCard>>,
    /// Agents at work on this dashboard and what their edits changed (see
    /// `presence`).
    presence: Presence,
    /// Whether the timer that ends quiet sessions and counts how long the
    /// changed plots have been in view is running.
    presence_ticking: bool,
    _presence_tick: Option<Task<()>>,
    /// Where each plot with a change mark was last drawn, to tell whether
    /// the person can see it.
    card_bounds: HashMap<String, Rc<Cell<Option<Bounds<Pixels>>>>>,
    /// When the plots were last painted, and whether the window had focus
    /// then: a hidden tab or an unfocused window shows nobody anything.
    painted: Rc<Cell<Option<Instant>>>,
    window_active: Rc<Cell<bool>>,
    /// The run in flight was started by an edit on disk, whose changed plots
    /// are marked when it lands.
    external_reload: bool,
    /// Each plot's definition as last drawn — its block and its query's SQL —
    /// to tell which plots an edit on disk changed.
    plot_prints: HashMap<String, String>,
    /// Each plot's block as last drawn, as written: what "Open in a
    /// notebook" carries over as a plot cell.
    plot_blocks: HashMap<String, String>,
    /// The change an agent proposes and nobody has decided on yet, and why
    /// the file beside the spec could not be read, if it could not.
    proposal: Option<Proposal>,
    proposal_error: Option<String>,
    /// The spec has moved on since the proposal was made.
    proposal_stale: bool,
    /// The proposal under review, in place of the plots.
    review: Option<Review>,
    /// Where each plot stood when last drawn, in placement order: what a
    /// drag starts from.
    placed: Vec<(usize, Rect)>,
    /// The layout the last drag left, by plot name in placement order, every
    /// slot's left and height set. Drawn until the file holds it: it is an
    /// unsaved edit in the source until then.
    layout_edit: Option<Vec<(String, Slot)>>,
    /// The panel being moved or resized.
    drag: Option<GridDrag>,
    /// Panels on their way to where a drag put them.
    glides: glide::Glides,
    /// The grid's bounds as last laid out, to read columns off a drag.
    grid_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

/// What a held panel is held by, and so what the pointer changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hold {
    /// Its grip: where it stands.
    Grip,
    /// Its bottom-right corner: both its width and its height.
    Corner,
    /// Its right edge: its width.
    Right,
    /// Its bottom edge: its height.
    Bottom,
}

impl Hold {
    fn cursor(self) -> CursorStyle {
        match self {
            Hold::Grip => CursorStyle::ClosedHand,
            Hold::Corner => CursorStyle::ResizeUpLeftDownRight,
            Hold::Right => CursorStyle::ResizeLeftRight,
            Hold::Bottom => CursorStyle::ResizeUpDown,
        }
    }
}

/// A panel on the move, or being resized by its corner or an edge.
struct GridDrag {
    ix: usize,
    hold: Hold,
    /// The pointer where it went down, and how far the stack was scrolled.
    start: Point<Pixels>,
    start_scroll: Pixels,
    /// Every panel as it stood when the drag began, in reading order, each
    /// with its left set and its height in whole rows; and where each stood.
    base: Vec<(usize, Slot)>,
    base_rects: Vec<Rect>,
    /// Where the dragged panel stood.
    from: Rect,
    /// How far the pointer has carried it, in grid pixels.
    delta: Point<Pixels>,
    /// The layout letting go now would leave, in placement order.
    preview: Vec<(usize, Slot)>,
}

impl GridDrag {
    /// Where the held panel is drawn: as far as the pointer took it, not
    /// snapped. `column` is a column's width in pixels.
    fn spot(&self, column: f32, min_height: f32) -> glide::Spot {
        let mut spot = glide::Spot::from(self.from);
        let across = if column > 0. {
            self.delta.x.as_f32() / column
        } else {
            0.
        };
        let down = self.delta.y.as_f32();
        if self.hold == Hold::Grip {
            spot.x += across;
            spot.y += down;
        } else {
            let room = model::GRID_COLUMNS as f32 - spot.x;
            spot.w = (spot.w + across).clamp(1., room);
            spot.h = (spot.h + down).max(min_height);
        }
        spot
    }
}

/// What a dashboard asks of the workspace around it.
pub enum DashboardEvent {
    /// Open this SQL in a new query tab, under this title.
    OpenSql { sql: String, title: String },
}

impl EventEmitter<DashboardEvent> for Dashboard {}

/// Each query's outcome by name, with the SQL that ran.
type Outcomes = HashMap<String, (String, Result<Arc<QueryResult>, String>)>;

impl Dashboard {
    pub fn new(id: u64, path: PathBuf, cx: &mut Context<Self>) -> Self {
        let mut this = Self::blank(id, path, cx);
        this.load_comments();
        this.load_proposal();
        this.watch(cx);
        this.reload(cx);
        this
    }

    /// A dashboard whose spec is `source` rather than a file's: a notebook's
    /// dash cell. `base` is the file its relative paths start beside — the
    /// notebook. Nothing is watched and there are no comments or proposals:
    /// the cell's text is the spec, and the notebook is the document.
    pub fn embedded(id: u64, base: PathBuf, source: String, cx: &mut Context<Self>) -> Self {
        let mut this = Self::blank(id, base, cx);
        this.inline = Some(source);
        this.reload(cx);
        this
    }

    /// An embedded dashboard's spec changed: run what it now says, keeping
    /// every query whose SQL it left as it was.
    pub fn set_inline_source(&mut self, source: String, cx: &mut Context<Self>) {
        if self.inline.as_deref() == Some(source.as_str()) {
            return;
        }
        self.inline = Some(source);
        self.refilter(cx);
    }

    /// How tall an embedded dashboard's rows stand together, as last drawn:
    /// the host gives it that much room, and the page scrolls, not the
    /// dashboard.
    pub fn content_height(&self) -> f32 {
        self.content_height
    }

    fn blank(id: u64, path: PathBuf, cx: &mut Context<Self>) -> Self {
        let known_stamp = FileStamp::capture(&path);
        Self {
            inline: None,
            content_height: EMBEDDED_MIN_HEIGHT,
            id,
            path,
            spec_error: None,
            stale_reason: None,
            plots: Vec::new(),
            results: HashMap::new(),
            tables: Vec::new(),
            running: false,
            showing_source: false,
            source: None,
            source_editor: None,
            source_version: 0,
            editor_version: 0,
            known_stamp,
            conflict: false,
            watcher: None,
            wheel: WheelLatch::default(),
            spec: None,
            picks: HashMap::new(),
            outcomes: HashMap::new(),
            refilter_pending: false,
            reload_pending: false,
            ran_picks: HashMap::new(),
            typed: HashMap::new(),
            ran_typed: HashMap::new(),
            typed_inputs: HashMap::new(),
            typed_errors: HashMap::new(),
            pending: HashSet::new(),
            fetched_at: None,
            _fresh_tick: None,
            plot_bounds: HashMap::new(),
            pie_picked: HashMap::new(),
            table_subscriptions: Vec::new(),
            sql_shown: HashSet::new(),
            sql_styles: Default::default(),
            maximized: None,
            focus: cx.focus_handle(),
            card_sizes: HashMap::new(),
            comments: Comments::default(),
            comments_error: None,
            comment_open: None,
            comment_cards: HashMap::new(),
            presence: Presence::default(),
            presence_ticking: false,
            _presence_tick: None,
            card_bounds: HashMap::new(),
            painted: Rc::new(Cell::new(None)),
            window_active: Rc::new(Cell::new(false)),
            external_reload: false,
            plot_prints: HashMap::new(),
            plot_blocks: HashMap::new(),
            proposal: None,
            proposal_error: None,
            proposal_stale: false,
            review: None,
            placed: Vec::new(),
            layout_edit: None,
            drag: None,
            glides: glide::Glides::default(),
            grid_bounds: Rc::new(Cell::new(None)),
        }
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    /// When the data on screen was last read in full, if it has been.
    pub fn fetched_at(&self) -> Option<std::time::SystemTime> {
        self.fetched_at
    }

    /// The queries a run with `reuse` will run again: every one on a reload,
    /// and on a pick only those whose picks it changes.
    fn queries_to_rerun(&self, reuse: &Outcomes) -> HashSet<String> {
        match self.spec.as_ref() {
            Some(spec) => rerun_set(
                spec,
                reuse.is_empty(),
                (&self.picks, &self.typed),
                (&self.ran_picks, &self.ran_typed),
            ),
            None => HashSet::new(),
        }
    }

    /// What the tab shows, for `ducklocal open --state`: each plot and whether it
    /// drew, and every filter with the value it has picked, if any.
    pub fn summary(&self) -> serde_json::Value {
        use serde_json::json;
        let filters = self.spec.as_ref().map_or_else(Vec::new, |spec| {
            spec.filters
                .iter()
                .map(|filter| {
                    if let Some(typed) = &filter.typed {
                        // What the queries read now: as typed, or the default.
                        let text = self.typed.get(&filter.name).or(typed.default.as_ref());
                        return json!({
                            "name": filter.name,
                            "type": typed.kind.name(),
                            "column": filter.column,
                            "default": typed.default,
                            "text": text,
                            "picked": text.is_some_and(|text| !text.trim().is_empty()),
                            "error": self.typed_errors.get(&filter.name),
                        });
                    }
                    let pick = self.picks.get(&filter.name);
                    json!({
                        "name": filter.name,
                        "plot": filter.plot,
                        "column": filter.column,
                        "picked": pick.is_some(),
                        "multiple": filter.multiple,
                        "value": pick.and_then(|pick| pick.values.first().cloned().flatten()),
                        "values": pick.map(|pick| pick.values.clone()),
                    })
                })
                .collect()
        });
        json!({
            "running": self.running,
            "error": self.spec_error,
            "stale": self.stale_reason,
            "plots": self.plots.iter().map(|plot| json!({
                "name": plot.name,
                "type": plot.kind,
                "title": plot.title,
                "query": plot.query,
                "failure": plot.failure,
                "rows": self.results.get(&plot.query).map(|r| r.rows.len()),
                "scope": plot.scope(self.results.get(&plot.query).map(Arc::as_ref)),
                "open_comments": self.comments.open_on(&plot.name),
            })).collect::<Vec<_>>(),
            "filters": filters,
            "comments_file": comments::path_for(&self.path),
            "proposal": self.proposal.as_ref().map(|proposal| json!({
                "id": proposal.id,
                "status": proposal.status,
                "stale": self.proposal_stale,
                "reviewing": self.review.is_some(),
            })),
        })
    }

    /// The dashboard as it stands — the picks in force, each plot as last
    /// run — as one HTML page. `None` while there is nothing drawn to export:
    /// the first run has not landed, or the spec does not parse.
    pub fn export_html(&self) -> Option<String> {
        if self.spec_error.is_some() || self.plots.is_empty() {
            return None;
        }
        let picks: Vec<String> = self
            .spec
            .as_ref()
            .map(|spec| {
                spec.filters
                    .iter()
                    .filter_map(|filter| {
                        if let Some(typed) = &filter.typed {
                            let text = self.typed.get(&filter.name).or(typed.default.as_ref())?;
                            return (!text.trim().is_empty())
                                .then(|| format!("{}: {}", filter.column, text.trim()));
                        }
                        let pick = self.picks.get(&filter.name)?;
                        let values: Vec<String> = pick.values.iter().map(pick_text).collect();
                        Some(format!("{} = {}", filter.column, values.join(", ")))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let title = self
            .path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        Some(super::html::render(
            &title,
            &self.plots,
            &self.results,
            &picks,
        ))
    }

    pub fn is_showing_source(&self) -> bool {
        self.showing_source
    }

    /// The source editor, once the source view has been opened — for the
    /// workspace to focus when its tab comes forward.
    pub fn source_editor(&self) -> Option<Entity<EditorState>> {
        self.source_editor.clone()
    }

    /// The buffer holds edits the file does not: the editor differs from the
    /// text as last read from (or written to) disk.
    pub fn is_dirty(&self, cx: &App) -> bool {
        match (&self.source_editor, &self.source) {
            (Some(editor), Some(Ok(text))) => editor.read(cx).value().as_str() != text.as_str(),
            _ => false,
        }
    }

    /// Swap the body between the plots and the spec's source. Opening the
    /// source re-reads the file — unless the buffer holds unsaved edits,
    /// which a view switch must never throw away.
    pub fn toggle_source(&mut self, cx: &mut Context<Self>) {
        self.showing_source = !self.showing_source;
        if self.showing_source && !self.is_dirty(cx) {
            self.read_source();
        }
        cx.notify();
    }

    /// Write the editor's text back to the spec file and reload. A save whose
    /// spec no longer validates keeps the last working dashboard up, per the
    /// reload rule. Returns why the write itself failed, for a notification.
    pub fn save(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let (Some(editor), Some(Ok(_))) = (&self.source_editor, &self.source) else {
            return Ok(());
        };
        let text = editor.read(cx).value().to_string();
        std::fs::write(&self.path, &text).map_err(|error| {
            trf(
                "dashboard.save_failed",
                &[&self.path.to_string_lossy(), &error.to_string()],
            )
        })?;
        self.source_version += 1;
        self.source = Some(Ok(text));
        // The editor already holds what was written: mark the versions in
        // sync rather than pushing the text back and resetting the cursor.
        self.editor_version = self.source_version;
        self.known_stamp = FileStamp::capture(&self.path);
        self.conflict = false;
        self.reload(cx);
        Ok(())
    }

    /// Poll the spec file and reload when an external change settles. A dirty
    /// buffer is never overwritten: the change is a conflict banner instead,
    /// and our own saves are filtered out by their stamp.
    fn watch(&mut self, cx: &mut Context<Self>) {
        let watched = self.path.clone();
        let comments_path = comments::path_for(&self.path);
        let proposal_path = proposal::path_for(&self.path);
        let watcher = cx.spawn(async move |this, cx| {
            let mut stamp = FileStamp::capture(&watched);
            let mut debounce = Debounce::new();
            // The comments file is followed too, so an agent's reply shows
            // on its plot without a reload.
            let mut comments_stamp = FileStamp::capture(&comments_path);
            let mut comments_debounce = Debounce::new();
            // And the proposal file, so one offers itself as soon as it lands.
            let mut proposal_stamp = FileStamp::capture(&proposal_path);
            let mut proposal_debounce = Debounce::new();
            let paths = std::sync::Arc::new((proposal_path, comments_path, watched));
            loop {
                smol::Timer::after(POLL_INTERVAL).await;
                let paths = paths.clone();
                let prev_proposal = proposal_stamp.clone();
                let prev_comments = comments_stamp.clone();
                let prev_spec = stamp.clone();
                let (next, next_comments, next_spec) = crate::storage::epoch::unblock(move || {
                    (
                        FileStamp::refresh(&paths.0, Some(&prev_proposal)),
                        FileStamp::refresh(&paths.1, Some(&prev_comments)),
                        FileStamp::refresh(&paths.2, Some(&prev_spec)),
                    )
                })
                .await;
                let changed = next != proposal_stamp;
                proposal_stamp = next;
                if proposal_debounce.observe(Instant::now(), changed)
                    && this
                        .update(cx, |this, cx| {
                            this.load_proposal();
                            cx.notify();
                        })
                        .is_err()
                {
                    break;
                }
                let next = next_comments;
                let changed = next != comments_stamp;
                comments_stamp = next;
                if comments_debounce.observe(Instant::now(), changed)
                    && this
                        .update(cx, |this, cx| {
                            this.load_comments();
                            cx.notify();
                        })
                        .is_err()
                {
                    break;
                }
                let next = next_spec;
                let changed = next != stamp;
                stamp = next.clone();
                if !debounce.observe(Instant::now(), changed) {
                    continue;
                }
                if this
                    .update(cx, |this, cx| this.external_changed(next, cx))
                    .is_err()
                {
                    // The tab is gone, so there is nothing to reload into.
                    break;
                }
            }
        });
        self.watcher = Some(watcher);
    }

    /// The file moved on disk. A clean buffer just follows it; a dirty one is
    /// told about the conflict and keeps its edits.
    fn external_changed(&mut self, stamp: FileStamp, cx: &mut Context<Self>) {
        if stamp == self.known_stamp {
            // Our own save, coming back around the poll.
            return;
        }
        self.known_stamp = stamp;
        self.load_proposal();
        if self.is_dirty(cx) {
            self.conflict = true;
            cx.notify();
            return;
        }
        self.conflict = false;
        self.read_source();
        self.external_reload = true;
        self.reload(cx);
    }

    /// Threads an agent answered that are still open: a question back to the
    /// person, or a request it could not carry out.
    fn waiting_threads(&self) -> usize {
        self.comments
            .threads
            .iter()
            .filter(|thread| {
                !thread.resolved
                    && thread
                        .comments
                        .last()
                        .is_some_and(|comment| comment.author == comments::Author::Agent)
            })
            .count()
    }

    /// Re-read the comments file. A file that does not read keeps the threads
    /// last shown, and says why on the comments faces.
    fn load_comments(&mut self) {
        self.set_comments(comments::load(&self.path));
    }

    /// The threads on the plots, for the comment cards.
    pub fn comments(&self) -> &Comments {
        &self.comments
    }

    pub fn comments_error(&self) -> Option<String> {
        self.comments_error.clone()
    }

    fn plot_titles(&self) -> HashMap<String, String> {
        self.plots
            .iter()
            .map(|p| {
                let title = if p.title.is_empty() {
                    p.name.clone()
                } else {
                    p.title.clone()
                };
                (p.name.clone(), title)
            })
            .collect()
    }

    /// A plot's title, for the comment card to quote; its name when the plot
    /// is gone.
    pub fn plot_title(&self, plot: &str) -> SharedString {
        self.plots
            .iter()
            .find(|p| p.name == plot)
            .map(|p| SharedString::from(p.title.to_string()))
            .unwrap_or_else(|| SharedString::from(plot.to_string()))
    }

    pub fn close_comments(&mut self, cx: &mut Context<Self>) {
        self.comment_open = None;
        cx.notify();
    }

    /// Post a comment on `plot`: a reply to `replying`, or a new thread.
    /// Written straight to the comments file; `false` when it could not be,
    /// with the reason kept for the card to show.
    pub fn post_comment(
        &mut self,
        plot: &str,
        replying: Option<&str>,
        text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let result = comments::update(&self.path, |c| match replying {
            Some(id) => c.reply(id, Author::User, text),
            None => {
                c.add(plot, Author::User, text);
                Ok(())
            }
        });
        let posted = self.set_comments(result.map(|((), comments)| comments));
        cx.notify();
        posted
    }

    pub fn set_resolved(&mut self, id: &str, resolved: bool, cx: &mut Context<Self>) {
        let result = comments::update(&self.path, |c| c.set_resolved(id, resolved));
        self.set_comments(result.map(|((), comments)| comments));
        cx.notify();
    }

    fn set_comments(&mut self, result: Result<Comments, String>) -> bool {
        match result {
            Ok(loaded) => {
                self.comments = loaded;
                self.comments_error = None;
                true
            }
            Err(error) => {
                self.comments_error = Some(error);
                false
            }
        }
    }

    /// Read the spec file for the source view; a failure is kept as the
    /// message the view shows instead of the source.
    fn read_source(&mut self) {
        self.source_version += 1;
        self.source = Some(std::fs::read_to_string(&self.path).map_err(|error| {
            trf(
                "dashboard.source.unreadable",
                &[&self.path.to_string_lossy(), &error.to_string()],
            )
        }));
    }

    /// Re-read the spec and re-run every query on the window's connection: the
    /// toolbar's reload, and what a change of database asks for. If a run is
    /// already in flight, queue one reload to run as soon as it lands.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.running {
            self.reload_pending = true;
            return;
        }
        if self.showing_source && !self.is_dirty(cx) {
            // The source view shows the file as it is now, not as it was when
            // toggled open — but a dirty buffer is the user's work, and a
            // reload is no reason to lose it.
            self.read_source();
        }
        // A reload re-reads the data as well as the spec: nothing is reused.
        self.start_run(HashMap::new(), cx);
    }

    /// Re-run after a pick changed: every query whose SQL the picks leave as
    /// it was keeps its result, so only the narrowed plots redraw.
    fn refilter(&mut self, cx: &mut Context<Self>) {
        if self.running {
            self.refilter_pending = true;
            return;
        }
        self.start_run(self.outcomes.clone(), cx);
    }

    fn start_run(&mut self, reuse: Outcomes, cx: &mut Context<Self>) {
        self.running = true;
        self.pending = self.queries_to_rerun(&reuse);
        let fresh = reuse.is_empty();
        cx.notify();
        let path = self.path.clone();
        let picks = self.picks.clone();
        let ran_picks = picks.clone();
        let typed = self.typed.clone();
        let ran_typed = typed.clone();
        let inline = self.inline.clone();
        cx.spawn(async move |this, cx| {
            let run = crate::storage::epoch::unblock(move || {
                load(&path, inline.as_deref(), (&picks, &typed), &reuse)
            })
            .await;
            this.update(cx, |this, cx| {
                this.running = false;
                this.pending.clear();
                if run.spec_error.is_none() {
                    this.ran_picks = ran_picks;
                    this.ran_typed = ran_typed;
                    if fresh {
                        this.fetched_at = Some(std::time::SystemTime::now());
                        this.keep_fresh_line_ticking(cx);
                    }
                }
                match run.spec_error {
                    // A reload that failed never replaces a working dashboard:
                    // the previous one stays up and the reason appears above
                    // it — the difference between a typo while editing and
                    // losing the dashboard to it.
                    Some(error) if !this.plots.is_empty() => {
                        this.stale_reason = Some(error);
                    }
                    spec_error => {
                        this.spec_error = spec_error;
                        this.stale_reason = None;
                        // A table whose query came back as the very same
                        // result keeps its entity: its scroll position and
                        // its selected row — the pick — are the user's.
                        let tables = run
                            .plots
                            .iter()
                            .map(|plot| {
                                let old = this
                                    .plots
                                    .iter()
                                    .position(|p| p.name == plot.name && p.kind == "table")?;
                                let same = match (
                                    this.results.get(&plot.query),
                                    run.results.get(&plot.query),
                                ) {
                                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                                    _ => false,
                                };
                                same.then(|| this.tables.get(old).cloned().flatten())
                                    .flatten()
                            })
                            .collect::<Vec<_>>();
                        this.table_subscriptions.retain(|(id, _)| {
                            tables
                                .iter()
                                .flatten()
                                .any(|table| table.entity_id() == *id)
                        });
                        this.tables = tables;
                        let titles = this.plot_titles();
                        let mut plots = run.plots;
                        for plot in &mut plots {
                            if let Some(before) = this.plots.iter().find(|p| p.name == plot.name) {
                                keep_series_order(plot, &before.series_names);
                                keep_series_colors(plot, before);
                            }
                        }
                        let live_queries: HashSet<_> =
                            plots.iter().map(|p| p.query.as_str()).collect();
                        this.sql_styles.retain(|query| live_queries.contains(query));
                        let live_plots: HashSet<&str> =
                            plots.iter().map(|p| p.name.as_str()).collect();
                        this.plot_bounds
                            .retain(|name, _| live_plots.contains(name.as_str()));
                        this.card_bounds
                            .retain(|name, _| live_plots.contains(name.as_str()));
                        this.comment_cards
                            .retain(|name, _| live_plots.contains(name.as_str()));
                        this.pie_picked
                            .retain(|name, _| live_plots.contains(name.as_str()));
                        this.sql_shown
                            .retain(|name| live_plots.contains(name.as_str()));
                        this.plots = plots;
                        // A drag's layout is drawn until the file holds it:
                        // a clean buffer has been saved, or let go of.
                        this.drag = None;
                        if !this.is_dirty(cx) {
                            this.layout_edit = None;
                        }
                        this.results = run.results;
                        this.outcomes = run.outcomes;
                        this.spec = run.spec;
                        // An edit on disk: the plots it changed, added and
                        // took out are an agent's, when one has been at work.
                        let prints = run.prints;
                        if std::mem::take(&mut this.external_reload) {
                            let before = &this.plot_prints;
                            let mut changed = Vec::new();
                            let mut added = Vec::new();
                            for (name, print) in &prints {
                                match before.get(name) {
                                    None => added.push(name.clone()),
                                    Some(old) if old != print => changed.push(name.clone()),
                                    Some(_) => {}
                                }
                            }
                            let mut removed: Vec<(String, String)> = before
                                .keys()
                                .filter(|name| !prints.contains_key(*name))
                                .map(|name| {
                                    let title =
                                        titles.get(name).cloned().unwrap_or_else(|| name.clone());
                                    (name.clone(), title)
                                })
                                .collect();
                            changed.sort();
                            added.sort();
                            removed.sort();
                            this.presence
                                .edited(&changed, &added, &removed, Instant::now());
                            this.keep_presence_fresh(cx);
                        }
                        this.plot_prints = prints;
                        this.plot_blocks = run.blocks;
                        // A pick whose filter is gone from the spec goes too.
                        let spec = this.spec.clone();
                        let filter_named = |name: &String| {
                            spec.as_ref()
                                .is_some_and(|spec| spec.filters.iter().any(|f| &f.name == name))
                        };
                        this.picks.retain(|name, _| filter_named(name));
                        this.typed.retain(|name, _| filter_named(name));
                    }
                }
                if std::mem::take(&mut this.reload_pending) {
                    this.refilter_pending = false;
                    this.reload(cx);
                } else if std::mem::take(&mut this.refilter_pending) {
                    this.refilter(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Whether a click on this plot picks a value: some filter names it.
    fn is_pickable(&self, plot: &str) -> bool {
        self.spec
            .as_ref()
            .is_some_and(|spec| spec.filters.iter().any(|f| f.plot == plot))
    }

    /// The bands a bar plot shows as picked: the values of a filter that
    /// picks the plot's own x.
    fn picked_bands(&self, plot: &PreparedPlot) -> Vec<SharedString> {
        let Some(spec) = self.spec.as_ref() else {
            return Vec::new();
        };
        spec.filters
            .iter()
            .filter(|f| f.plot == plot.name && f.column.eq_ignore_ascii_case(&plot.label_name))
            .find_map(|f| self.picks.get(&f.name))
            .map(|pick| {
                pick.values
                    .iter()
                    .map(|value| SharedString::from(pick_text(value)))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Pick `value` for `filter`: one that takes several adds it, or takes it
    /// out when it is in already; another replaces its pick, or with `toggle`
    /// clears it when `value` is what it has. Whether anything changed.
    fn pick(&mut self, filter: &model::Filter, value: Option<String>, toggle: bool) -> bool {
        if filter.multiple {
            let pick = self
                .picks
                .entry(filter.name.clone())
                .or_insert_with(|| Pick {
                    column: filter.column.clone(),
                    values: Vec::new(),
                });
            pick.toggle(value);
            if pick.values.is_empty() {
                self.picks.remove(&filter.name);
            }
            return true;
        }
        let pick = Pick {
            column: filter.column.clone(),
            values: vec![value],
        };
        if self.picks.get(&filter.name) == Some(&pick) {
            if toggle {
                self.picks.remove(&filter.name);
            }
            toggle
        } else {
            self.picks.insert(filter.name.clone(), pick);
            true
        }
    }

    /// A click on a pickable bar plot: the band under it becomes the pick —
    /// or, when it is the band already picked, the pick is cleared.
    fn bar_clicked(&mut self, ix: usize, position: Point<Pixels>, cx: &mut Context<Self>) {
        let plot = &self.plots[ix];
        let Some(bounds) = self.plot_bounds.get(&plot.name).and_then(|cell| cell.get()) else {
            return;
        };
        let local = point(position.x - bounds.origin.x, position.y - bounds.origin.y);
        let Some(band) = GroupedBars::new("dashboard-hit", plot).band_at(local, bounds) else {
            return;
        };
        let Some(result) = self.results.get(&plot.query).cloned() else {
            return;
        };
        // The row the bar came from: the first whose x is the band.
        let Some(x) = result
            .columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(&plot.label_name))
        else {
            return;
        };
        let Some(row) = result.rows.iter().position(|row| {
            row.get(x)
                .is_some_and(|cell| cell.as_str() == band.as_ref())
        }) else {
            return;
        };
        let name = plot.name.clone();
        self.pick_row(&name, &result, row, true, cx);
    }

    /// Pick, for every filter on `plot`, its column's value in `row`. With
    /// `toggle`, a pick that is already the one made clears instead.
    fn pick_row(
        &mut self,
        plot: &str,
        result: &QueryResult,
        row: usize,
        toggle: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(spec) = self.spec.clone() else {
            return;
        };
        let mut changed = false;
        for filter in spec.filters.iter().filter(|f| f.plot == plot) {
            let Some(column) = result
                .columns
                .iter()
                .position(|c| c.name.eq_ignore_ascii_case(&filter.column))
            else {
                continue;
            };
            let Some(cell) = result.rows.get(row).and_then(|r| r.get(column)) else {
                continue;
            };
            let value = (!result.is_sql_null(row, column)).then(|| cell.clone());
            changed |= self.pick(filter, value, toggle);
        }
        if changed {
            self.refilter(cx);
            cx.notify();
        }
    }

    /// Clear one filter's pick, or every pick; a table it was picked on lets
    /// go of its selected row.
    fn clear_picks(&mut self, only: Option<&str>, cx: &mut Context<Self>) {
        let cleared: Vec<String> = self
            .picks
            .keys()
            .filter(|name| only.is_none_or(|only| only == name.as_str()))
            .cloned()
            .collect();
        if cleared.is_empty() {
            return;
        }
        for name in &cleared {
            self.picks.remove(name);
        }
        if let Some(spec) = self.spec.clone() {
            for filter in spec.filters.iter().filter(|f| cleared.contains(&f.name)) {
                for (ix, plot) in self.plots.iter().enumerate() {
                    if plot.name == filter.plot {
                        if let Some(Some(table)) = self.tables.get(ix) {
                            table.update(cx, |table, cx| table.clear_selection(cx));
                        }
                    }
                }
            }
        }
        self.refilter(cx);
        cx.notify();
    }

    /// The picks in force, as chips above the plots: each says what it
    /// narrows to and clears on its ✕.
    fn render_picks(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.picks.is_empty() {
            return None;
        }
        let spec = self.spec.clone()?;
        let chips = spec
            .filters
            .iter()
            .filter_map(|filter| Some((filter, self.picks.get(&filter.name)?)))
            .enumerate()
            .map(|(ix, (filter, pick))| {
                let name = filter.name.clone();
                let value = pick
                    .values
                    .iter()
                    .map(pick_text)
                    .collect::<Vec<_>>()
                    .join(", ");
                Button::new(("dashboard-pick", ix))
                    .outline()
                    .xsmall()
                    .label(format!("{} = {value}", filter.column))
                    .icon(IconName::Close)
                    .tooltip(tr("dashboard.filter.clear"))
                    .on_click(cx.listener(move |this, _, _, cx| this.clear_picks(Some(&name), cx)))
            })
            .collect::<Vec<_>>();
        let several = chips.len() > 1;
        Some(
            h_flex()
                .flex_none()
                .flex_wrap()
                .gap_2()
                .px_3()
                .py_1p5()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr("dashboard.filter.label")),
                )
                .children(chips)
                .when(several, |this| {
                    this.child(
                        Button::new("dashboard-picks-clear")
                            .ghost()
                            .xsmall()
                            .label(tr("dashboard.filter.clear_all"))
                            .on_click(cx.listener(|this, _, _, cx| this.clear_picks(None, cx))),
                    )
                })
                .into_any_element(),
        )
    }

    /// One panel of the grid: the plot, or — turned over by the SQL button
    /// in its top-right corner — the SQL behind it. Beside that button, the
    /// comment button opens the plot's comment card over the dashboard.
    /// Both stay out of the way until the pointer is over the plot, except
    /// that a plot with open threads keeps their count in sight.
    fn render_plot(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let group = SharedString::from(format!("dashboard-plot-{ix}"));
        let shown = self.sql_shown.contains(&self.plots[ix].name);
        let face = if shown {
            self.render_sql(ix, cx)
        } else {
            self.render_plot_face(ix, window, cx)
        };
        let name = self.plots[ix].name.clone();
        let toggle = Button::new(("dashboard-sql", ix))
            .xsmall()
            .ghost()
            // The glyph a query tab wears: this plot's query. Back is the
            // chart's own glyph, as the spec view's button has it.
            .icon(if shown {
                AssetIcon::ChartNoAxesColumn
            } else {
                AssetIcon::SquareTerminal
            })
            .tooltip(if shown {
                tr("dashboard.sql.hide_tooltip")
            } else {
                tr("dashboard.sql.show_tooltip")
            })
            .on_click(cx.listener({
                let name = name.clone();
                move |this, _, _, cx| {
                    if !this.sql_shown.remove(&name) {
                        this.sql_shown.insert(name.clone());
                    }
                    cx.notify();
                }
            }));
        let is_max = self.maximized.as_deref() == Some(name.as_str());
        let maximize = Button::new(("dashboard-maximize", ix))
            .xsmall()
            .ghost()
            .icon(Icon::new(if is_max {
                AssetIcon::Minimize2
            } else {
                AssetIcon::Maximize2
            }))
            .tooltip(if is_max {
                tr("dashboard.restore_plot.tooltip")
            } else {
                tr("dashboard.maximize.tooltip")
            })
            .on_click(cx.listener({
                let name = name.clone();
                move |this, _, window, cx| {
                    this.toggle_maximized(&name, window, cx);
                }
            }));
        // A text panel runs no query: there is no SQL to show.
        let has_sql = self.plots[ix].kind != "text";
        // An embedded dashboard is part of a notebook, which has no review
        // threads of its own to keep.
        let comments = if self.inline.is_some() {
            div().into_any_element()
        } else {
            self.render_comment_button(ix, window, cx)
        };
        let open = self.comments.open_on(&name);
        let commenting = self.comment_open.as_deref() == Some(name.as_str());
        let hover_only = |this: Div, keep: bool| {
            if keep {
                this
            } else {
                this.opacity(0.)
                    .group_hover(group.clone(), |style| style.opacity(1.))
            }
        };
        let rerunning = self.running
            && self.plots[ix].kind != "text"
            && self.pending.contains(&self.plots[ix].query);
        // On the grid of a tab — not blown up, not inside a notebook — the
        // grip carries the plot to another place. It stands in the margin
        // before the title, away from the buttons: among them it read as one
        // more to click. The empty strip over the title carries it too. It
        // shows only near the title: on every card the pointer crossed, it
        // was noise over the data.
        let held = self.drag.as_ref().is_some_and(|drag| drag.ix == ix);
        let movable = self.inline.is_none() && self.maximized.is_none();
        let head = SharedString::from(format!("{group}-head"));
        let handle = |id: &'static str, cx: &mut Context<Self>| {
            div()
                .when(!held, |this| {
                    this.opacity(0.)
                        .group_hover(head.clone(), |style| style.opacity(1.))
                })
                .id((id, ix))
                .test_support()
                .absolute()
                .top_0()
                .left_0()
                .cursor_grab()
                .tooltip(|window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(tr("dashboard.move.tooltip"))
                        .build(window, cx)
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.begin_drag(ix, Hold::Grip, event.position, cx);
                    }),
                )
        };
        let grips = movable.then(|| {
            div()
                .group(head.clone())
                .absolute()
                .top_0()
                .left_0()
                .right(px(MOVE_STRIP_END))
                .h(px(TITLE_BOTTOM))
                .child(
                    handle("dashboard-move-strip", cx)
                        .right_0()
                        .h(px(MOVE_STRIP_HEIGHT)),
                )
                .child(
                    handle("dashboard-move", cx)
                        .w(px(CARD_INSET))
                        .h(px(TITLE_BOTTOM))
                        .flex()
                        .items_end()
                        .justify_center()
                        .pb(px(5.))
                        .child(
                            Icon::new(AssetIcon::GripVertical)
                                .xsmall()
                                .text_color(cx.theme().muted_foreground),
                        ),
                )
        });
        div()
            .size_full()
            .relative()
            .group(group.clone())
            .child(face)
            .when(rerunning, |this| this.child(self.render_rerunning(ix, cx)))
            .children(grips)
            .child(
                h_flex()
                    .absolute()
                    .top_1p5()
                    .right_2()
                    .gap_0p5()
                    .child(hover_only(div(), open > 0 || commenting).child(comments))
                    .when(has_sql, |this| {
                        this.child(
                            hover_only(div(), shown)
                                .rounded(cx.theme().radius)
                                .bg(cx.theme().background)
                                .child(toggle),
                        )
                    })
                    .child(
                        hover_only(div(), is_max)
                            .rounded(cx.theme().radius)
                            .bg(cx.theme().background)
                            .child(maximize),
                    ),
            )
            .into_any_element()
    }

    /// A veil over a plot whose query is running again: what it draws is
    /// about to change, so it steps back and a small spinner says why. Like
    /// the loading state, it waits out the runs that land within a few
    /// frames, so a quick pick never flickers.
    fn render_rerunning(&self, ix: usize, cx: &App) -> AnyElement {
        let delay = LOADING_DELAY.as_secs_f32() / LOADING_FADE.as_secs_f32();
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            // Just inside the panel's border, as a card's strip is.
            .rounded(cx.theme().radius - px(1.))
            .bg(crate::workspace::ui::palette::panel(cx).opacity(0.6))
            .child(Spinner::new().small().color(cx.theme().muted_foreground))
            .with_animation(
                SharedString::from(format!("dashboard-rerun-{}-{ix}", self.id)),
                Animation::new(LOADING_FADE)
                    .with_easing(move |t| ((t - delay) / (1. - delay)).clamp(0., 1.)),
                |this, opacity| this.opacity(opacity),
            )
            .into_any_element()
    }

    /// Keep the toolbar's "updated" line current: a redraw every so often
    /// while the tab is open. Started on the first fresh run; dropping the
    /// dashboard drops the task.
    fn keep_fresh_line_ticking(&mut self, cx: &mut Context<Self>) {
        if self._fresh_tick.is_some() {
            return;
        }
        self._fresh_tick = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(FRESH_TICK).await;
            if this.update(cx, |_, cx| cx.notify()).is_err() {
                break;
            }
        }));
    }

    /// Blow plot `name` up to fill the dashboard, or put it back.
    fn toggle_maximized(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.maximized.as_deref() == Some(name) {
            self.maximized = None;
        } else {
            self.maximized = Some(name.to_string());
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    /// The blown-up plot's index; `None` once a reload drops it.
    fn maximized_ix(&self) -> Option<usize> {
        let name = self.maximized.as_deref()?;
        self.plots.iter().position(|plot| plot.name == name)
    }

    /// The blown-up plot alone, as a card filling the dashboard.
    fn render_maximized(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.plots[ix].kind == "card" {
            let room = self
                .wheel
                .viewport()
                .get()
                .map(|viewport| viewport.size.width.as_f32() - CARD_PADDING - PAGE_GAP);
            let size = card_value_size(self.plots[ix].card.as_deref().unwrap_or_default(), room);
            self.card_sizes.insert(ix, size);
        }
        let boxed = self.plots[ix].kind != "text";
        div()
            .size_full()
            .p(px(PAGE_GAP))
            .child(
                div()
                    .size_full()
                    .relative()
                    .overflow_hidden()
                    .when(boxed, |this| {
                        this.bg(crate::workspace::ui::palette::panel(cx))
                            .border_1()
                            .border_color(cx.theme().border)
                            .rounded(cx.theme().radius)
                    })
                    .child(self.render_plot(ix, window, cx))
                    .children(self.render_plot_presence(ix, cx)),
            )
            .into_any_element()
    }

    /// The font size at which card `ix`'s value fits `columns` of the
    /// dashboard's last laid-out width, less its padding.
    fn card_value_size(&self, ix: usize, columns: u8) -> f32 {
        let plot = &self.plots[ix];
        let room = self
            .grid_width()
            .map(|width| width * columns as f32 / model::GRID_COLUMNS as f32 - CARD_PADDING);
        card_value_size(plot.card.as_deref().unwrap_or_default(), room)
    }

    /// How wide the grid is, as far as the last frame tells.
    fn grid_width(&self) -> Option<f32> {
        let margins = if self.inline.is_none() {
            2. * PAGE_MARGIN
        } else {
            0.
        };
        let viewport = self.wheel.viewport().get()?;
        Some(viewport.size.width.as_f32() - margins)
    }

    /// The height a row of text panels needs for its title and words at the
    /// width each has and the interface size in use: a fixed height clipped
    /// a second line, and every line at a larger size.
    fn text_row_height(&self, row: &[usize]) -> f32 {
        let scale = f32::from(crate::workspace::ui::scale::design(1.));
        let viewport = self.grid_width();
        row.iter()
            .map(|&ix| {
                let plot = &self.plots[ix];
                let room = viewport.map_or(TEXT_ROOM_GUESS, |width| {
                    width * plot.width as f32 / model::GRID_COLUMNS as f32
                        - 2. * (CARD_INSET + 1.)
                        - PAGE_GAP
                });
                let per_line = (room / (TEXT_CHAR * scale)).max(8.);
                let lines: f32 = plot
                    .text
                    .as_deref()
                    .unwrap_or_default()
                    .lines()
                    .map(|line| {
                        let width = unicode_width::UnicodeWidthStr::width(line) as f32;
                        (width / per_line).ceil().max(1.)
                    })
                    .sum();
                let title = if plot.title.is_empty() {
                    0.
                } else {
                    TEXT_TITLE
                };
                (TEXT_PADDING + title + lines * TEXT_LINE) * scale
            })
            .fold(TEXT_DEFAULT, f32::max)
    }

    /// The height a grid row of nothing but drawn tables needs to show every
    /// row of the longest, up to a chart's default height; `None` for any
    /// other row.
    fn table_row_height(&self, row: &[usize]) -> Option<f32> {
        let rows = row
            .iter()
            .map(|&ix| {
                let plot = &self.plots[ix];
                if plot.kind != "table" || plot.failure.is_some() {
                    return None;
                }
                let result = self.results.get(&plot.query)?;
                // A truncated result carries a banner above the grid.
                Some(result.rows.len() + usize::from(result.truncated))
            })
            .collect::<Option<Vec<_>>>()?;
        let longest = rows.into_iter().max()? as f32;
        Some((TABLE_CHROME + longest * TABLE_ROW).min(PLOT_DEFAULT))
    }

    /// Each plot's height when the spec leaves it out, by index, with the
    /// page gap: the height its grid row had before plots could say their
    /// own — a row of cards as tall as a card, of text as its words, of short
    /// tables as their rows, and a chart's otherwise.
    fn default_heights(&self) -> Vec<f32> {
        let mut heights = vec![PLOT_DEFAULT + PAGE_GAP; self.plots.len()];
        for row in grid_rows(self.plots.iter().map(|plot| plot.width)) {
            let all = |kind: &str| row.iter().all(|&ix| self.plots[ix].kind == kind);
            // A heading row with a card beside it is a row of cards.
            let cards = row
                .iter()
                .all(|&ix| matches!(self.plots[ix].kind.as_str(), "card" | "text"));
            let height = if all("text") {
                self.text_row_height(&row)
            } else if cards {
                let noted = row
                    .iter()
                    .any(|&ix| self.plots[ix].note.is_some() || self.plots[ix].delta.is_some());
                if noted {
                    CARD_NOTED
                } else {
                    CARD_DEFAULT
                }
            } else if let Some(height) = self.table_row_height(&row) {
                // A row of short tables is as tall as its rows, not a
                // chart's height of empty space under them.
                height
            } else {
                PLOT_DEFAULT
            };
            for ix in row {
                heights[ix] = height + PAGE_GAP;
            }
        }
        heights
    }

    /// The least height plot `ix` is drawn at, with the page gap: a height
    /// written smaller, or dragged smaller, stops here.
    fn min_height(&self, ix: usize) -> f32 {
        let least = match self.plots[ix].kind.as_str() {
            "text" => TEXT_MIN,
            "card" => CARD_MIN,
            "table" => TABLE_CHROME + TABLE_ROW,
            _ => PLOT_MIN,
        };
        least + PAGE_GAP
    }

    /// The least whole grid rows plot `ix` stands.
    fn min_rows(&self, ix: usize) -> u8 {
        (self.min_height(ix) / grid::GRID_ROW).ceil() as u8
    }

    /// Each plot's slot in placement order: as the drag in progress would
    /// leave it, as the last drag left it, or as the spec says.
    fn layout_slots(&self) -> Vec<(usize, Slot)> {
        if let Some(drag) = &self.drag {
            return drag.preview.clone();
        }
        let defaults = self.default_heights();
        let from_spec = |ix: usize| {
            let plot = &self.plots[ix];
            let height = plot
                .height
                .map_or(defaults[ix], |rows| rows as f32 * grid::GRID_ROW);
            Slot {
                left: plot.left,
                width: plot.width,
                height: height.max(self.min_height(ix)),
            }
        };
        let Some(edit) = &self.layout_edit else {
            return (0..self.plots.len())
                .map(|ix| (ix, from_spec(ix)))
                .collect();
        };
        let mut slots: Vec<(usize, Slot)> = edit
            .iter()
            .filter_map(|(name, slot)| {
                let ix = self.plots.iter().position(|plot| &plot.name == name)?;
                let height = slot.height.max(self.min_height(ix));
                Some((ix, Slot { height, ..*slot }))
            })
            .collect();
        for ix in 0..self.plots.len() {
            if !slots.iter().any(|&(placed, _)| placed == ix) {
                slots.push((ix, from_spec(ix)));
            }
        }
        slots
    }

    /// The plots on the grid, each where its slot puts it, and — while one
    /// is dragged — that one under the pointer over the place it would drop
    /// into. Records where everything stood, for the next drag to start
    /// from, and how tall it all stands, for an embedded dashboard's host.
    fn render_grid(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let slots = self.layout_slots();
        let rects = grid::place(&slots.iter().map(|&(_, slot)| slot).collect::<Vec<_>>());
        self.placed = slots.iter().map(|&(ix, _)| ix).zip(rects).collect();
        // Cards side by side share one value size: one shrunk alone left its
        // number smaller and its label lower than its neighbours'.
        self.card_sizes.clear();
        let mut lines: Vec<(f32, Vec<(usize, u8)>)> = Vec::new();
        for &(ix, rect) in &self.placed {
            if self.plots[ix].kind != "card" {
                continue;
            }
            match lines.iter_mut().find(|(y, _)| (y - rect.y).abs() < 0.5) {
                Some((_, cards)) => cards.push((ix, rect.w)),
                None => lines.push((rect.y, vec![(ix, rect.w)])),
            }
        }
        for (_, cards) in lines {
            let size = cards
                .iter()
                .map(|&(ix, w)| self.card_value_size(ix, w))
                .fold(CARD_VALUE_MAX, f32::min);
            self.card_sizes
                .extend(cards.into_iter().map(|(ix, _)| (ix, size)));
        }
        // The tab scrolls rather than squeezing a dozen plots into one
        // screen; the rest of a taller tab stays below the last plot, as on
        // a page. An embedded dashboard reports how tall its plots stand,
        // for the notebook to give it that room; a change is drawn next frame.
        let stack = self
            .placed
            .iter()
            .map(|(_, rect)| rect.bottom())
            .fold(0., f32::max)
            + PAGE_GAP;
        if (self.content_height - stack).abs() > 0.5 {
            self.content_height = stack;
            cx.notify();
        }
        let editable = self.inline.is_none();
        let column = self.grid_bounds.get().map_or(0., |bounds| {
            bounds.size.width.as_f32() / model::GRID_COLUMNS as f32
        });
        let now = cx.background_executor().now();
        // The held panel stays under the pointer, over an outline of the slot
        // it would drop into; the others slide out of its way, and let go it
        // slides into the slot.
        let held = self.drag.as_ref().map(|drag| {
            let spot = drag.spot(column, self.min_height(drag.ix));
            (drag.ix, spot)
        });
        if let Some((ix, spot)) = held {
            self.glides.hold(ix, spot, now);
        }
        let settling = self.glides.settling(now);
        let moving = (held.is_some() || settling.is_some()) && !cx.reduce_motion();
        let share = |columns: f32| relative(columns / model::GRID_COLUMNS as f32);
        let stand = |cell: Div, spot: glide::Spot| {
            cell.left(share(spot.x))
                .top(px(spot.y))
                .w(share(spot.w))
                .h(px(spot.h))
        };
        let mut cells = Vec::with_capacity(self.placed.len() + 1);
        let mut lifted = None;
        for (ix, rect) in self.placed.clone() {
            let slot = glide::Spot::from(rect);
            if let Some((_, spot)) = held.filter(|&(held, _)| held == ix) {
                let outline = div().absolute().p(px(PAGE_GAP / 2.)).child(
                    div()
                        .size_full()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(cx.theme().drag_border)
                        .bg(cx.theme().drop_target),
                );
                cells.push(stand(outline, slot).into_any_element());
                let cell = self.render_cell(ix, editable, window, cx);
                lifted = Some(
                    stand(cell, spot)
                        .opacity(0.9)
                        .shadow_lg()
                        .into_any_element(),
                );
                continue;
            }
            let spot = self.glides.spot(ix, slot, moving, now);
            let cell = self.render_cell(ix, editable, window, cx);
            let cell = stand(cell, spot).into_any_element();
            if settling == Some(ix) {
                lifted = Some(cell);
            } else {
                cells.push(cell);
            }
        }
        if moving && self.glides.under_way(now) {
            window.request_animation_frame();
        }
        let bounds = self.grid_bounds.clone();
        let dragging = self.drag.is_some();
        let hold = self.drag.as_ref().map(|drag| drag.hold);
        let view = cx.entity().downgrade();
        div()
            .w_full()
            .h(px(stack))
            .p(px(PAGE_GAP / 2.))
            .when(editable, |this| this.px(px(PAGE_MARGIN)))
            .when_some(hold, |this, hold| this.cursor(hold.cursor()))
            .child(
                div()
                    .relative()
                    .size_full()
                    .child(
                        canvas(
                            move |b, _, _| bounds.set(Some(b)),
                            move |_, _, window, _| {
                                // While a panel is held, the whole window
                                // reports where the pointer goes and where
                                // it lets go — it may leave the grid.
                                if !dragging {
                                    return;
                                }
                                let moved = view.clone();
                                window.on_mouse_event(
                                    move |event: &MouseMoveEvent, phase, window, cx| {
                                        if phase == DispatchPhase::Bubble {
                                            moved
                                                .update(cx, |this, cx| {
                                                    this.drag_to(event, window, cx)
                                                })
                                                .ok();
                                        }
                                    },
                                );
                                let released = view.clone();
                                window.on_mouse_event(
                                    move |event: &MouseUpEvent, phase, window, cx| {
                                        if phase == DispatchPhase::Bubble
                                            && event.button == MouseButton::Left
                                        {
                                            released
                                                .update(cx, |this, cx| this.end_drag(window, cx))
                                                .ok();
                                        }
                                    },
                                );
                            },
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    )
                    .children(cells)
                    .children(lifted),
            )
            .into_any_element()
    }

    /// One panel of the grid, to be put in place: a plot is a card of its
    /// own, a text panel heads the page on the page itself. Editable, its
    /// corner resizes it.
    fn render_cell(
        &mut self,
        ix: usize,
        editable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let boxed = self.plots[ix].kind != "text";
        let group = SharedString::from(format!("dashboard-cell-{ix}"));
        let handles = editable.then(|| {
            [
                self.render_resize_edge(ix, Hold::Right, cx),
                self.render_resize_edge(ix, Hold::Bottom, cx),
                self.render_resize_corner(ix, cx),
            ]
        });
        div()
            .absolute()
            .p(px(PAGE_GAP / 2.))
            .group(group)
            .child(
                div()
                    .size_full()
                    .relative()
                    .overflow_hidden()
                    .when(boxed, |this| {
                        this.bg(crate::workspace::ui::palette::panel(cx))
                            .border_1()
                            .border_color(cx.theme().border)
                            .rounded(cx.theme().radius)
                    })
                    .child(self.render_plot(ix, window, cx))
                    .children(self.render_plot_presence(ix, cx))
                    .children(self.record_card_bounds(ix)),
            )
            .children(self.render_presence_tag(ix, cx))
            .children(handles.into_iter().flatten())
    }

    /// A panel's right or bottom edge, which resizes it one way.
    fn render_resize_edge(&self, ix: usize, hold: Hold, cx: &mut Context<Self>) -> AnyElement {
        let right = hold == Hold::Right;
        div()
            .id((
                if right {
                    "dashboard-resize-right"
                } else {
                    "dashboard-resize-bottom"
                },
                ix,
            ))
            .test_support()
            .absolute()
            .right_0()
            .bottom_0()
            .map(|this| {
                if right {
                    this.top_0().w(px(EDGE_HOLD))
                } else {
                    this.left_0().h(px(EDGE_HOLD))
                }
            })
            .cursor(hold.cursor())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.begin_drag(ix, hold, event.position, cx);
                }),
            )
            .into_any_element()
    }

    /// The mark in a panel's bottom-right corner that resizes it, in sight
    /// while the pointer is over that corner or the panel is being resized.
    fn render_resize_corner(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let resizing = self
            .drag
            .as_ref()
            .is_some_and(|drag| drag.ix == ix && drag.hold != Hold::Grip);
        div()
            .id(("dashboard-resize", ix))
            .test_support()
            .absolute()
            .right_0()
            .bottom_0()
            .size(px(20.))
            .cursor(Hold::Corner.cursor())
            .when(!resizing, |this| {
                this.opacity(0.).hover(|style| style.opacity(1.))
            })
            .child(
                div()
                    .absolute()
                    .right(px(PAGE_GAP / 2. + 4.))
                    .bottom(px(PAGE_GAP / 2. + 4.))
                    .size(px(8.))
                    .border_r_2()
                    .border_b_2()
                    .border_color(cx.theme().muted_foreground)
                    // Concentric with the panel's corner, 4px outside it.
                    .rounded_br(cx.theme().radius - px(4.)),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.begin_drag(ix, Hold::Corner, event.position, cx);
                }),
            )
            .into_any_element()
    }

    /// Take hold of panel `ix` — by its grip to move it, by its corner or an
    /// edge to resize it. Every panel's height is rounded to whole grid rows and its
    /// column fixed, as letting go will write them, so what moves while the
    /// panel is held is what will be saved.
    fn begin_drag(
        &mut self,
        ix: usize,
        hold: Hold,
        pointer: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if self.grid_bounds.get().is_none() {
            return;
        }
        let rounded: Vec<(usize, Rect)> = self
            .placed
            .iter()
            .map(|&(i, rect)| {
                let rows = grid::rows(rect.h).max(self.min_rows(i));
                (
                    i,
                    Rect {
                        h: rows as f32 * grid::GRID_ROW,
                        ..rect
                    },
                )
            })
            .collect();
        let rects: Vec<Rect> = rounded.iter().map(|&(_, rect)| rect).collect();
        let base: Vec<(usize, Slot)> = grid::reading_order(&rects)
            .into_iter()
            .map(|k| {
                let (i, rect) = rounded[k];
                let slot = Slot {
                    left: Some(rect.x),
                    width: rect.w,
                    height: rect.h,
                };
                (i, slot)
            })
            .collect();
        let base_rects = grid::place(&base.iter().map(|&(_, slot)| slot).collect::<Vec<_>>());
        let Some(at) = base.iter().position(|&(i, _)| i == ix) else {
            return;
        };
        self.drag = Some(GridDrag {
            ix,
            hold,
            start: pointer,
            start_scroll: self.wheel.stack().offset().y,
            from: base_rects[at],
            preview: base.clone(),
            base,
            base_rects,
            delta: Point::default(),
        });
        cx.notify();
    }

    /// The pointer moved with a panel held: carry it, or resize it, snapped
    /// to the grid, and lay the others out around where it would drop.
    fn drag_to(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        // A button let go outside the window never reported its release.
        if event.pressed_button != Some(MouseButton::Left) {
            self.end_drag(window, cx);
            return;
        }
        let (Some(bounds), Some(ix)) = (self.grid_bounds.get(), self.drag.as_ref().map(|d| d.ix))
        else {
            return;
        };
        let column = bounds.size.width.as_f32() / model::GRID_COLUMNS as f32;
        if column <= 0. {
            return;
        }
        self.scroll_toward(event.position);
        let min_rows = self.min_rows(ix);
        let offset = self.wheel.stack().offset().y;
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        // Pointer travel, plus whatever the stack scrolled under it.
        let delta = point(
            event.position.x - drag.start.x,
            event.position.y - drag.start.y + (drag.start_scroll - offset),
        );
        let delta = match drag.hold {
            Hold::Right => point(delta.x, px(0.)),
            Hold::Bottom => point(px(0.), delta.y),
            Hold::Grip | Hold::Corner => delta,
        };
        drag.delta = delta;
        let from = drag.from;
        if drag.hold != Hold::Grip {
            let right = (from.x + from.w) as f32 + delta.x.as_f32() / column;
            let width = (right.round() - from.x as f32)
                .clamp(1., (model::GRID_COLUMNS - from.x) as f32) as u8;
            let rows = grid::rows(from.h + delta.y.as_f32()).max(min_rows);
            let slot = Slot {
                left: Some(from.x),
                width,
                height: rows as f32 * grid::GRID_ROW,
            };
            drag.preview = drag
                .base
                .iter()
                .map(|&(i, s)| if i == ix { (i, slot) } else { (i, s) })
                .collect();
        } else {
            let left = (from.x as f32 + delta.x.as_f32() / column)
                .round()
                .clamp(0., (model::GRID_COLUMNS - from.w) as f32) as u8;
            let (others, rects): (Vec<(usize, Slot)>, Vec<Rect>) = drag
                .base
                .iter()
                .zip(&drag.base_rects)
                .filter(|((i, _), _)| *i != ix)
                .map(|(slot, rect)| (*slot, *rect))
                .unzip();
            let at = grid::insertion(&rects, from.y + delta.y.as_f32());
            let slot = Slot {
                left: Some(left),
                width: from.w,
                height: from.h,
            };
            let mut preview = others;
            preview.insert(at, (ix, slot));
            drag.preview = preview;
        }
        cx.notify();
    }

    /// A held panel near the top or bottom of the tab scrolls it that way,
    /// so a panel can be carried past what the tab shows.
    fn scroll_toward(&self, pointer: Point<Pixels>) {
        let Some(viewport) = self.wheel.viewport().get() else {
            return;
        };
        let edge = px(40.);
        let step = if pointer.y < viewport.top() + edge {
            px(16.)
        } else if pointer.y > viewport.bottom() - edge {
            px(-16.)
        } else {
            return;
        };
        let scroll = self.wheel.stack();
        let mut offset = scroll.offset();
        offset.y = (offset.y + step).clamp(-scroll.max_offset().y, px(0.));
        scroll.set_offset(offset);
    }

    /// Let go of the held panel: keep the layout it left, and write it into
    /// the source — every plot's column, width and height, in the order they
    /// stand — as an unsaved edit.
    fn end_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        self.glides.release(drag.ix, cx.background_executor().now());
        cx.notify();
        if drag.preview == drag.base {
            return;
        }
        let rects = grid::place(
            &drag
                .preview
                .iter()
                .map(|&(_, slot)| slot)
                .collect::<Vec<_>>(),
        );
        let edit: Vec<(String, Slot)> = grid::reading_order(&rects)
            .into_iter()
            .map(|k| {
                let rect = rects[k];
                let slot = Slot {
                    left: Some(rect.x),
                    width: rect.w,
                    height: rect.h,
                };
                (self.plots[drag.preview[k].0].name.clone(), slot)
            })
            .collect();
        let placements: Vec<Placement> = edit
            .iter()
            .map(|(name, slot)| Placement {
                name: name.clone(),
                left: slot.left.unwrap_or(0),
                width: slot.width,
                height: grid::rows(slot.height),
            })
            .collect();
        self.layout_edit = Some(edit);
        if let Err(reason) = self.write_layout(&placements, window, cx) {
            window.push_notification(
                Notification::error(trf("dashboard.layout.unwritten", &[&reason])),
                cx,
            );
        }
    }

    /// Write `placements` into the source buffer — the person's edits when
    /// it holds some, the file as it is now otherwise. Why not, when the
    /// source cannot be read or does not parse.
    fn write_layout(
        &mut self,
        placements: &[Placement],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if !self.is_dirty(cx) {
            self.read_source();
        }
        if let Some(Err(message)) = &self.source {
            return Err(message.clone());
        }
        let editor = self
            .synced_source_editor(window, cx)
            .ok_or_else(|| tr("dashboard.spec_failed").to_string())?;
        let current = editor.read(cx).value().to_string();
        let text = grid::apply(&current, placements)?;
        if text != current {
            editor.update(cx, |state, cx| state.set_value(text, window, cx));
        }
        Ok(())
    }

    /// The comment button and the card it opens: a speech bubble, with the
    /// count of open threads beside it once there are any.
    fn render_comment_button(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = self.plots[ix].name.clone();
        let open = self.comments.open_on(&name);
        let is_open = self.comment_open.as_deref() == Some(name.as_str());
        let card = match self.comment_cards.get(&name) {
            Some(card) => card.clone(),
            None => {
                let dashboard = cx.entity().downgrade();
                let plot = name.clone();
                let card = cx.new(|cx| CommentCard::new(dashboard, plot, window, cx));
                self.comment_cards.insert(name.clone(), card.clone());
                card
            }
        };
        let button = Button::new(("dashboard-comments", ix))
            .xsmall()
            .map(|this| {
                if open > 0 {
                    this.outline()
                } else {
                    this.ghost()
                }
            })
            .icon(Icon::new(AssetIcon::MessageSquare))
            .when(open > 0, |this| this.label(open.to_string()))
            .tooltip(tr("dashboard.comments.show_tooltip"));
        let focus_card = card.clone();
        Popover::new(("dashboard-comment-card", ix))
            .anchor(Anchor::TopRight)
            .open(is_open)
            .on_open_change(cx.listener(move |this, open: &bool, window, cx| {
                this.comment_open = open.then(|| name.clone());
                if *open {
                    CommentCard::focus(&focus_card, window, cx);
                }
                cx.notify();
            }))
            .trigger(button)
            .content(move |_, _, _| card.clone())
            .into_any_element()
    }

    /// The SQL a plot's query last ran — sources and the current picks
    /// included, so it runs as it stands in a query tab — or, before it has
    /// run, the query as written.
    fn plot_sql(&self, ix: usize) -> String {
        let plot = &self.plots[ix];
        self.outcomes
            .get(&plot.query)
            .map(|(sql, _)| sql.clone())
            .or_else(|| {
                self.spec.as_ref().and_then(|spec| {
                    spec.queries
                        .iter()
                        .find(|q| q.name == plot.query)
                        .map(|q| q.text())
                })
            })
            .unwrap_or_default()
            .trim()
            .to_string()
    }

    /// Plot `ix` as notebook cells: its SQL as `plot_sql` gives it, in a
    /// cell named after its query, and — for a chart a notebook can draw —
    /// a plot cell of its block, drawing that cell. A table is the SQL
    /// cell's own result, so it brings no plot cell.
    pub fn notebook_cells(&self, ix: usize) -> Vec<crate::workspace::notebook::Cell> {
        let Some(plot) = self.plots.get(ix) else {
            return Vec::new();
        };
        let name =
            Some(plot.query.clone()).filter(|name| crate::workspace::notebook::is_cell_name(name));
        let mut cells = vec![crate::workspace::notebook::Cell {
            kind: crate::workspace::notebook::CellKind::Sql,
            source: self.plot_sql(ix),
            name: name.clone(),
        }];
        let drawn = match (&name, plot.kind.as_str()) {
            (_, "table" | "text") | (None, _) => None,
            (Some(name), _) => self.plot_blocks.get(&plot.name).and_then(|block| {
                crate::workspace::notebook::plot::from_dash_block(block, name, &plot.title)
            }),
        };
        if let Some(source) = drawn {
            cells.push(crate::workspace::notebook::Cell {
                kind: crate::workspace::notebook::CellKind::Plot,
                source,
                name: None,
            });
        }
        cells
    }

    fn render_sql(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let title = self.plots[ix].title.clone();
        let sql = self.plot_sql(ix);
        let styles =
            self.sql_styles
                .styles(&self.plots[ix].query, &sql, &cx.theme().highlight_theme);
        let copied = sql.clone();
        let opened = sql.clone();
        let tab_title = title.clone();
        // Headed as the plot's face is, so flipping to the SQL does not move
        // the title.
        v_flex()
            .size_full()
            .px(px(CARD_INSET))
            .pt_4()
            .pb(px(CARD_INSET))
            .gap_2()
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::MEDIUM)
                    .text_ellipsis()
                    .pr_16()
                    .child(title),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new(("dashboard-sql-copy", ix))
                            .xsmall()
                            .ghost()
                            .icon(IconName::Copy)
                            .label(tr("dashboard.sql.copy"))
                            .on_click(move |_, _, cx: &mut App| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
                            }),
                    )
                    .child(
                        Button::new(("dashboard-sql-open", ix))
                            .xsmall()
                            .ghost()
                            .label(tr("dashboard.sql.open"))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(DashboardEvent::OpenSql {
                                    sql: opened.clone(),
                                    title: tab_title.clone(),
                                })
                            })),
                    )
                    // A notebook's own dash cell already opens its SQL in
                    // that notebook; a dashboard tab sends it to any.
                    .when(self.inline.is_none(), |this| {
                        let dashboard = cx.entity().downgrade();
                        this.child(
                            Button::new(("dashboard-sql-notebook", ix))
                                .xsmall()
                                .ghost()
                                .label(tr("dashboard.sql.notebook"))
                                .tooltip(tr("dashboard.sql.notebook_tooltip"))
                                .dropdown_caret(true)
                                .dropdown_menu(move |menu, window, cx| {
                                    let dashboard = dashboard.clone();
                                    crate::workspace::ui::workspace::destination_menu(
                                        menu,
                                        crate::workspace::ui::workspace::TabKind::Notebook,
                                        window,
                                        cx,
                                        move |workspace, to, window, cx| {
                                            let Some(dashboard) = dashboard.upgrade() else {
                                                return;
                                            };
                                            let cells = dashboard.read(cx).notebook_cells(ix);
                                            workspace.update(cx, |workspace, cx| {
                                                workspace.send_to_notebook(to, cells, window, cx)
                                            });
                                        },
                                    )
                                }),
                        )
                    }),
            )
            .child(
                div()
                    .id(("dashboard-sql-text", ix))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_2()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted)
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .child(StyledText::new(sql).with_highlights(styles)),
            )
            .into_any_element()
    }

    fn render_plot_face(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.plots[ix].kind == "card" && self.plots[ix].failure.is_none() {
            let size = self.card_sizes.get(&ix).copied().unwrap_or_else(|| {
                let columns = self
                    .placed
                    .iter()
                    .find(|&&(placed, _)| placed == ix)
                    .map_or(self.plots[ix].width, |(_, rect)| rect.w);
                self.card_value_size(ix, columns)
            });
            return render_card(&self.plots[ix], size, cx);
        }
        if self.plots[ix].kind == "text" {
            return render_text(&self.plots[ix], cx);
        }
        let (title, mut notice, failure, is_table, is_empty) = {
            let plot = &self.plots[ix];
            let is_empty = match plot.kind.as_str() {
                "map" => plot.geo.as_ref().is_none_or(|geo| geo.point_count() == 0),
                "shape" => plot.shapes.as_ref().is_none_or(|shapes| shapes.is_empty()),
                "timeline" => plot
                    .timeline
                    .as_ref()
                    .is_none_or(|timeline| timeline.events.is_empty()),
                "pie" => plot.pie.is_empty(),
                _ => plot.points.is_empty(),
            };
            (
                plot.title.clone(),
                plot.notice.clone(),
                plot.failure.clone(),
                plot.kind == "table",
                is_empty,
            )
        };
        // The axis subtitle the results chart shows: which series, over which
        // x column — for a pie, what the shares are of; for a map, which
        // columns place the points. Tables and failures have nothing to say.
        let drawn = !is_table && failure.is_none() && !is_empty;
        let mut legend = Vec::new();
        if drawn {
            let plot = &self.plots[ix];
            let series = plot.series_names.join(", ");
            match plot.kind.as_str() {
                "map" => {
                    if let Some(geo) = &plot.geo {
                        let (notes, key) = map_notes(geo, cx);
                        notice = match (notice.take(), notes) {
                            (Some(a), Some(b)) => Some(crate::i18n::join(&a, &b)),
                            (a, b) => a.or(b),
                        };
                        legend = key;
                    }
                }
                "pie" => {
                    legend = pie_parts(
                        &plot.pie,
                        series.clone().into(),
                        plot.format,
                        PieLook::default(),
                        "dashboard-pie-key",
                        cx,
                    )
                    .1;
                }
                // The key is the colour scale; the rows name the series.
                "heatmap" => {
                    legend = heat_key(&plot.points, plot.format, cx);
                }
                "shape" => {
                    if let Some(shapes) = &plot.shapes {
                        legend = crate::workspace::spec::shape::legend(shapes, cx);
                    }
                }
                _ => {
                    // Several series need a key; one is named in the title.
                    if plot.series_names.len() > 1 {
                        legend = plot
                            .series_names
                            .iter()
                            .enumerate()
                            .map(|(s, name)| {
                                (
                                    crate::workspace::ui::palette::color(plot.slot(s), cx),
                                    SharedString::from(name.clone()),
                                )
                            })
                            .collect();
                    }
                }
            }
        }
        // The muted line under the title is kept for what the data itself
        // warns of — rows cut off, points thinned. Which columns are plotted
        // the axes already show, and that a bar picks is the title's to say
        // (or the description's): a line restating either is noise on a tool.
        let subtitle = notice;

        let body = if let Some(message) = failure {
            div()
                .size_full()
                .p_3()
                .child(
                    Alert::error(("dashboard-plot-error", ix), message)
                        .title(tr("dashboard.plot_failed")),
                )
                .into_any_element()
        } else if is_table {
            self.render_table(ix, window, cx)
        } else if is_empty {
            empty_chart(cx)
        } else if matches!(self.plots[ix].kind.as_str(), "bar" | "stacked_bar")
            && self.is_pickable(&self.plots[ix].name)
        {
            let picked = self.picked_bands(&self.plots[ix]);
            let chart = GroupedBars::new(
                (
                    ElementId::from("dashboard-chart"),
                    self.plots[ix].name.clone(),
                ),
                &self.plots[ix],
            )
            .selected(picked);
            // The chart fills this box, so the box's bounds are the chart's:
            // the canvas records them for the click to hit-test against.
            let bounds = self
                .plot_bounds
                .entry(self.plots[ix].name.clone())
                .or_default()
                .clone();
            div()
                .size_full()
                .px_2()
                .pb_2()
                .child(
                    div()
                        .size_full()
                        .relative()
                        .cursor_pointer()
                        .child(chart)
                        .child(
                            canvas(move |b, _, _| bounds.set(Some(b)), |_, _, _, _| {})
                                .absolute()
                                .top_0()
                                .left_0()
                                .size_full(),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                this.bar_clicked(ix, event.position, cx)
                            }),
                        ),
                )
                .into_any_element()
        } else if self.plots[ix].kind == "pie" {
            self.render_pie(ix, cx)
        } else {
            div()
                .size_full()
                .px_2()
                .pb_2()
                .child(chart_element(ix, &self.plots[ix], cx))
                .into_any_element()
        };

        v_flex()
            .size_full()
            .child(
                v_flex()
                    .w_full()
                    .flex_none()
                    .px(px(CARD_INSET))
                    .pt_4()
                    .pb_2()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .min_w_0()
                            // Clear of the SQL and comment buttons.
                            .pr_16()
                            .child(
                                div()
                                    .min_w_0()
                                    .text_base()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_ellipsis()
                                    .child(title),
                            )
                            .children(info_mark(&self.plots[ix], cx)),
                    )
                    .when_some(subtitle, |this, subtitle| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .text_ellipsis()
                                .child(subtitle),
                        )
                    })
                    .when(!legend.is_empty(), |this| {
                        let plot = &self.plots[ix];
                        if plot.kind != "pie" {
                            return this.child(legend_row(legend, cx));
                        }
                        // A pie's key picks a slice out; the same entry again
                        // puts the whole back.
                        let name = plot.name.clone();
                        let keyed = legend
                            .into_iter()
                            .zip(&plot.pie)
                            .map(|((color, label), slice)| (color, label, slice.name().clone()))
                            .collect();
                        let view = cx.entity().downgrade();
                        this.child(picking_legend_row(
                            ("dashboard-pie-key", ix),
                            keyed,
                            self.pie_picked.get(&name),
                            move |key, _, cx| {
                                let name = name.clone();
                                view.update(cx, |this, cx| {
                                    if this.pie_picked.get(&name) == Some(&key) {
                                        this.pie_picked.remove(&name);
                                    } else {
                                        this.pie_picked.insert(name, key);
                                    }
                                    cx.notify();
                                })
                                .ok();
                            },
                            cx,
                        ))
                    }),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    /// A pie as a ring sized to its panel, with the total — or the slice its
    /// key picked out — in the middle. The panel's size is known only once it
    /// is laid out, so the ring takes the last frame's, and a frame that finds
    /// it changed asks for one more.
    fn render_pie(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let plot = &self.plots[ix];
        let bounds = self
            .plot_bounds
            .entry(plot.name.clone())
            .or_default()
            .clone();
        let picked = self.pie_picked.get(&plot.name).cloned();
        let outer = bounds
            .get()
            .map(|b| b.size.width.min(b.size.height).as_f32() * PIE_RADIUS);
        let series = plot.series_names.join(", ");
        let (chart, _, total) = pie_parts(
            &plot.pie,
            series.into(),
            plot.format,
            PieLook {
                outer_radius: outer,
                isolated: picked.clone(),
            },
            (ElementId::from("dashboard-chart"), plot.name.clone()),
            cx,
        );
        let slice = picked.and_then(|name| plot.pie.iter().find(|s| *s.name() == name));
        let (value, caption) = match slice {
            Some(slice) => (
                short_text(plot.format, slice.amount()),
                format!(
                    "{} · {:.1}%",
                    slice.name(),
                    slice.share(crate::workspace::ui::chart::PieSlice::total_weight(
                        &plot.pie
                    ))
                ),
            ),
            None => (
                short_text(plot.format, total),
                tr("chart.pie.center_total").to_string(),
            ),
        };
        let muted = cx.theme().muted_foreground;
        div()
            .size_full()
            .px_2()
            .pb_2()
            .child(
                div()
                    .size_full()
                    .relative()
                    .child(chart)
                    .when(outer.is_some(), |this| {
                        this.child(
                            v_flex()
                                .absolute()
                                .top_0()
                                .left_0()
                                .size_full()
                                .items_center()
                                .justify_center()
                                .child(
                                    div()
                                        .text_lg()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(value),
                                )
                                .child(div().text_xs().text_color(muted).child(caption)),
                        )
                    })
                    .child(
                        canvas(
                            move |b, window, _| {
                                if bounds.get() != Some(b) {
                                    bounds.set(Some(b));
                                    window.refresh();
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    ),
            )
            .into_any_element()
    }

    /// A `table` plot draws its query's grid; the query is guaranteed to have
    /// succeeded, because `prepare` would have made the failure otherwise.
    fn render_table(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let query = self.plots[ix].query.clone();
        let Some(result) = self.results.get(&query).cloned() else {
            return empty_chart(cx);
        };
        if self.tables[ix].is_none() {
            let delegate = SpecTableDelegate::new(result.clone());
            let table = cx.new(|cx| TableState::new(delegate, window, cx));
            let plot = self.plots[ix].name.clone();
            if self.is_pickable(&plot) {
                // A row selected — by click or by the arrow keys — is a pick;
                // the table's own highlight is what shows it. The row is a
                // position in the shown order, which a sort may have changed.
                let picked_from = result.clone();
                let subscription =
                    cx.subscribe(&table, move |this, table, event: &TableEvent, cx| {
                        if let TableEvent::SelectRow(row) = event {
                            let row = table.read(cx).delegate().source_row(*row);
                            this.pick_row(&plot, &picked_from, row, false, cx);
                        }
                    });
                self.table_subscriptions
                    .push((table.entity_id(), subscription));
            }
            // After a sort, the selected row moves to where its row went.
            let subscription = cx.observe(&table, |_, table, cx| {
                table.update(cx, |table, cx| {
                    let Some(before) = table.delegate_mut().resorted.take() else {
                        return;
                    };
                    let Some(selected) = table.selected_row() else {
                        return;
                    };
                    let row = before.get(selected).copied().unwrap_or(selected);
                    if let Some(shown) = table.delegate().order.iter().position(|&r| r == row) {
                        table.set_selected_row(shown, cx);
                    }
                });
            });
            self.table_subscriptions
                .push((table.entity_id(), subscription));
            self.tables[ix] = Some(table);
        }
        let table = self.tables[ix].clone().expect("built just above");
        let truncated = result.truncated;
        let row_count = result.rows.len();
        let rows = table
            .read(cx)
            .vertical_scroll_handle
            .0
            .borrow()
            .base_handle
            .clone();
        // Stripes only once the rows fill the panel: striping pads a short
        // table with empty rows down to the panel's foot, which reads as
        // rows of nothing rather than as the end of the data.
        let overflows = rows.max_offset().y > px(0.);
        let wheel = self.wheel.clone();
        v_flex()
            .size_full()
            .when(truncated, |this| {
                this.child(
                    Alert::warning(
                        ("dashboard-truncated", ix),
                        trf("results.truncated", &[&row_count.to_string()]),
                    )
                    .banner()
                    .small(),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(
                        DataTable::new(&table)
                            .small()
                            .bordered(false)
                            .stripe(overflows)
                            .scrollbar_visible(true, false),
                    )
                    .child(crate::workspace::ui::results::horizontal_scrollbar(
                        &table, cx,
                    ))
                    // Where the table sits, and a hitbox over it, for the
                    // wheel to tell whether it is on screen and under the
                    // pointer (see `wheel`).
                    .child(
                        canvas(
                            move |b, window, _| {
                                let hitbox = window.insert_hitbox(b, HitboxBehavior::Normal);
                                wheel.table_laid_out(ix, hitbox.id, b, rows.clone());
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    ),
            )
            .into_any_element()
    }

    /// The spec itself, in the same editor the query tabs use — editable,
    /// with completion, and never reset under the user's hands: a re-read
    /// pushes to it only when the text actually differs. A file that cannot
    /// be read shows its error here rather than replacing the tab.
    /// The source editor holding the spec as last read — built the first
    /// time it is asked for, and given the text again only when a re-read
    /// changed it. `None` while the file has not been read, or could not be.
    fn synced_source_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<EditorState>> {
        let Some(Ok(text)) = &self.source else {
            return None;
        };
        let text = text.clone();
        let editor = self
            .source_editor
            .get_or_insert_with(|| {
                cx.new(|cx| {
                    let mut state = EditorState::new(window, cx)
                        .language(crate::workspace::spec::highlight::LANGUAGE)
                        .line_number(true)
                        .tab_size(TabSize {
                            tab_size: 2,
                            hard_tabs: false,
                        });
                    state.lsp_mut().completion_provider = Some(Rc::new(SpecCompletionProvider));
                    // Installed before the editor first renders, so the
                    // component's tree-sitter factory — which has no `.dash`
                    // grammar — never takes the slot.
                    state.set_highlighter_factory(crate::workspace::spec::highlight::factory(), cx);
                    state
                })
            })
            .clone();
        if self.editor_version != self.source_version {
            // Pushing back what the editor already shows would only reset its
            // cursor — after a save, that is exactly the text on disk.
            if editor.read(cx).value().as_str() != text.as_str() {
                editor.update(cx, |state, cx| state.set_value(text, window, cx));
            }
            self.editor_version = self.source_version;
        }
        Some(editor)
    }

    /// Add `make(name)` — `.dash` blocks under `name`, a name built from
    /// `base` that no block of the spec has yet — to the end of the source,
    /// and show it there: the tab holds an unsaved edit, and the file takes
    /// it only when saved. Answers why it could not, when the spec would not
    /// read.
    pub fn append_blocks(
        &mut self,
        base: &str,
        make: impl FnOnce(&str) -> String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        // The buffer is the person's work when dirty; otherwise the file as
        // it is now is what the blocks go after.
        if !self.is_dirty(cx) {
            self.read_source();
        }
        if let Some(Err(message)) = &self.source {
            return Err(message.clone());
        }
        let editor = self
            .synced_source_editor(window, cx)
            .ok_or_else(|| tr("dashboard.spec_failed").to_string())?;
        let current = editor.read(cx).value().to_string();
        let blocks = make(&free_block_name(&current, base));
        let text = format!("{}\n\n{}\n", current.trim_end(), blocks.trim_end());
        let end = text.len();
        // One edit in the editor's history: ⌘Z takes the blocks back out.
        editor.update(cx, |state, cx| {
            state.replace_all(text, window, cx);
            state.set_selected_range(end..end, cx);
        });
        self.showing_source = true;
        cx.notify();
        Ok(())
    }

    fn render_source(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let body = match &self.source {
            Some(Ok(_)) => {
                let editor = self
                    .synced_source_editor(window, cx)
                    .expect("the source was read");
                crate::workspace::ui::editor_keys::tab_accepts_completion(
                    div().size_full(),
                    &editor,
                )
                .child(Editor::new(&editor).h(relative(1.)).bordered(false))
                .into_any_element()
            }
            Some(Err(message)) => div()
                .size_full()
                .p_3()
                .child(
                    Alert::error("dashboard-source-error", message.clone())
                        .title(tr("dashboard.spec_failed")),
                )
                .into_any_element(),
            // toggle_source reads before flipping, so this is one frame at most.
            None => self.render_loading(cx),
        };
        v_flex().size_full().child(body).into_any_element()
    }

    /// The spec would not read, parse or validate: the whole tab is the error,
    /// the way an app that has never loaded shows its failure.
    fn render_spec_failure(&self, error: String, cx: &App) -> AnyElement {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .p_6()
            .child(
                Icon::new(IconName::CircleX)
                    .large()
                    .text_color(cx.theme().danger),
            )
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(tr("dashboard.spec_failed")),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .max_w_96()
                    .text_center()
                    .child(error),
            )
            .into_any_element()
    }

    fn render_empty(&self, cx: &App) -> AnyElement {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .p_6()
            .child(
                Icon::new(AssetIcon::ChartNoAxesColumn)
                    .large()
                    // Decoration, not data: deliberately faded.
                    .text_color(cx.theme().muted_foreground.alpha(0.5)),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr("dashboard.empty")),
            )
            .into_any_element()
    }

    fn render_loading(&self, cx: &App) -> AnyElement {
        // Most runs land within a few frames: a spinner shown for those is
        // only a flash. It stays hidden for the first moments of a run and
        // fades in only for one that is actually slow.
        let delay = LOADING_DELAY.as_secs_f32() / LOADING_FADE.as_secs_f32();
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .child(Spinner::new().large().color(cx.theme().muted_foreground))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr("results.running")),
            )
            .with_animation(
                SharedString::from(format!("dashboard-loading-{}", self.id)),
                Animation::new(LOADING_FADE)
                    .with_easing(move |t| ((t - delay) / (1. - delay)).clamp(0., 1.)),
                |this, opacity| this.opacity(opacity),
            )
            .into_any_element()
    }

    /// The file changed on disk while the buffer holds unsaved edits: said
    /// out loud, above whichever view is up, until a save resolves it.
    fn render_conflict_warning(&self, cx: &App) -> Option<impl IntoElement> {
        if !self.conflict {
            return None;
        }
        Some(
            v_flex()
                .flex_none()
                .gap_1()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().warning.alpha(0.12))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(tr("dashboard.conflict")),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr("dashboard.conflict.hint")),
                ),
        )
    }

    /// A box for each typed filter the spec has, made the first time it
    /// names one and dropped with it. A box nobody has typed into follows its
    /// `default` when the file changes it.
    fn sync_typed_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(spec) = self.spec.clone() else {
            return;
        };
        self.typed_inputs.retain(|name, _| {
            spec.filters
                .iter()
                .any(|f| &f.name == name && f.typed.is_some())
        });
        for filter in &spec.filters {
            let Some(typed) = &filter.typed else {
                continue;
            };
            let shown = self
                .typed
                .get(&filter.name)
                .or(typed.default.as_ref())
                .cloned()
                .unwrap_or_default();
            if let Some((input, _)) = self.typed_inputs.get(&filter.name) {
                if !self.typed.contains_key(&filter.name)
                    && !self.typed_errors.contains_key(&filter.name)
                    && input.read(cx).value() != shown.as_str()
                {
                    input.update(cx, |input, cx| input.set_value(shown, window, cx));
                }
                continue;
            }
            let placeholder = tr(match typed.kind {
                super::expression::Kind::Time => "dashboard.typed.placeholder.time",
                super::expression::Kind::String => "dashboard.typed.placeholder.string",
                super::expression::Kind::Number => "dashboard.typed.placeholder.number",
            });
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(shown)
            });
            let name = filter.name.clone();
            let subscription = cx.subscribe_in(&input, window, move |this, state, event, _, cx| {
                match event {
                    InputEvent::PressEnter { .. } => {
                        let text = state.read(cx).value().to_string();
                        this.apply_typed(&name, text, cx);
                    }
                    // The cleanable ✕ empties the box: that filters nothing.
                    InputEvent::Change if state.read(cx).value().trim().is_empty() => {
                        this.apply_typed(&name, String::new(), cx);
                    }
                    InputEvent::Change => cx.notify(),
                    _ => {}
                }
            });
            self.typed_inputs
                .insert(filter.name.clone(), (input, subscription));
        }
    }

    /// Apply `text` to the typed filter `name`: the queries that read it run
    /// again. Text that does not parse is kept in the box with why, and the
    /// filter keeps what it had.
    fn apply_typed(&mut self, name: &str, text: String, cx: &mut Context<Self>) {
        let Some(filter) = self
            .spec
            .as_ref()
            .and_then(|spec| spec.filters.iter().find(|f| f.name == name))
        else {
            return;
        };
        let Some(typed) = &filter.typed else {
            return;
        };
        if !text.trim().is_empty() {
            if let Err(message) = super::expression::check(typed.kind, &text) {
                self.typed_errors.insert(name.to_string(), message);
                cx.notify();
                return;
            }
        }
        self.typed_errors.remove(name);
        if self.typed.get(name) == Some(&text) {
            cx.notify();
            return;
        }
        self.typed.insert(name.to_string(), text);
        self.refilter(cx);
        cx.notify();
    }

    /// The typed filters, as a row of boxes above the plots: each labelled
    /// with its name and what it compares, Enter applying what is typed.
    fn render_typed(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let spec = self.spec.clone()?;
        let boxes: Vec<AnyElement> = spec
            .filters
            .iter()
            .filter_map(|filter| {
                filter.typed.as_ref()?;
                let (input, _) = self.typed_inputs.get(&filter.name)?;
                let error = self.typed_errors.get(&filter.name).cloned();
                let pending = error.is_none()
                    && input.read(cx).value().trim()
                        != self
                            .typed
                            .get(&filter.name)
                            .or(filter.typed.as_ref()?.default.as_ref())
                            .map(|text| text.trim())
                            .unwrap_or_default();
                Some(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(filter.name.clone()),
                        )
                        .child(
                            Input::new(input)
                                .w(crate::workspace::ui::scale::design(180.))
                                .cleanable(true)
                                .xsmall(),
                        )
                        .when(pending, |this| {
                            this.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tr("dashboard.typed.press_enter")),
                            )
                        })
                        .when_some(error, |this, error| {
                            this.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().danger)
                                    .max_w(crate::workspace::ui::scale::design(360.))
                                    .child(error),
                            )
                        })
                        .into_any_element(),
                )
            })
            .collect();
        if boxes.is_empty() {
            return None;
        }
        Some(
            h_flex()
                .flex_none()
                .flex_wrap()
                .gap_3()
                .px_3()
                .py_1p5()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border)
                .children(boxes)
                .into_any_element(),
        )
    }

    /// The zone the dashboard's times are shown in, when its spec sets one.
    fn render_zone(&self, cx: &App) -> Option<impl IntoElement> {
        let timezone = self.spec.as_ref()?.timezone.as_deref()?;
        let zone = super::zone::Zone::parse(timezone)?;
        Some(
            div()
                .flex_none()
                .px_3()
                .py_1()
                .border_b_1()
                .border_color(cx.theme().border)
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(trf("dashboard.timezone", &[&zone.label()])),
        )
    }

    fn render_stale_warning(&self, cx: &App) -> Option<impl IntoElement> {
        let reason = self.stale_reason.clone()?;
        Some(
            v_flex()
                .flex_none()
                .gap_1()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().danger.alpha(0.12))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(tr("dashboard.not_updated")),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(reason),
                ),
        )
    }
}

impl Render for Dashboard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.window_active.set(window.is_window_active());
        self.sync_typed_inputs(window, cx);
        let review = self.review.take();
        let reviewing = review.as_ref().map(|review| self.render_review(review, cx));
        self.review = review;
        // Embedded, a state with no rows to measure still needs room: a
        // message, or one plot blown up to a chart's full height.
        if self.inline.is_some() {
            let wanted = if self.spec_error.is_some() || self.plots.is_empty() {
                Some(EMBEDDED_MIN_HEIGHT)
            } else if self.maximized_ix().is_some() {
                Some(PLOT_MAX)
            } else {
                None
            };
            if let Some(wanted) = wanted {
                if (self.content_height - wanted).abs() > 0.5 {
                    self.content_height = wanted;
                    cx.notify();
                }
            }
        }
        let body = if let Some(reviewing) = reviewing {
            reviewing
        } else if self.showing_source {
            // The source view stands on its own, spec error or not: the text
            // of a broken spec is exactly what one opens the source to fix.
            self.render_source(window, cx)
        } else if let Some(error) = self.spec_error.clone() {
            self.render_spec_failure(error, cx)
        } else if let Some(ix) = self.maximized_ix() {
            self.render_maximized(ix, window, cx)
        } else if self.plots.is_empty() {
            // The first run has not landed yet: loading, not empty. A spec
            // that ran and has no plots is the empty state.
            if self.running {
                self.render_loading(cx)
            } else {
                self.render_empty(cx)
            }
        } else {
            let grid = self.render_grid(window, cx);
            if self.inline.is_some() {
                // Inside a notebook the page scrolls, not the dashboard: it
                // stands at its full height with no scroller of its own to
                // catch the wheel.
                grid.into_any_element()
            } else {
                let wheel = self.wheel.clone();
                let viewport = self.wheel.viewport();
                let painted = self.painted.clone();
                // The canvas sits outside the scrolling div, so its bounds
                // are the viewport's, not the scrolled content's.
                let frame = self.wheel.clone();
                let scroll = self.wheel.stack().clone();
                div()
                    .size_full()
                    .relative()
                    // Painted first, so its listener hears a wheel event
                    // before the stack or any table in it: GPUI Kit's scroll
                    // areas take an event whole in the capture phase, the
                    // innermost first, and a table would keep every one from
                    // the dashboard.
                    .child(
                        canvas(
                            move |_, _, _| frame.begin_frame(),
                            move |_, _, window, _| {
                                window.on_mouse_event(
                                    move |event: &ScrollEvent, phase, window, cx| {
                                        if phase == DispatchPhase::Capture
                                            && wheel.route(event, window)
                                        {
                                            cx.stop_propagation();
                                            window.refresh();
                                        }
                                    },
                                );
                            },
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    )
                    .child(ScrollBounce::new(
                        ("dashboard-bounce", self.id as usize),
                        &scroll,
                        div()
                            .id(format!("dashboard-scroll-{}", self.id))
                            .size_full()
                            .flex()
                            .flex_col()
                            .track_scroll(&scroll)
                            .overflow_y_scroll()
                            // A sideways swipe would otherwise be read as a
                            // vertical one.
                            .lock_scroll_axis()
                            .child(
                                v_flex()
                                    .w_full()
                                    .flex_none()
                                    .child(grid)
                                    .children(self.render_adding(cx)),
                            ),
                    ))
                    .vertical_scrollbar(&scroll)
                    .child(
                        canvas(
                            move |b, _, _| viewport.set(Some(b)),
                            move |_, _, _, _| painted.set(Some(Instant::now())),
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    )
                    .into_any_element()
            }
        };

        v_flex()
            .size_full()
            .relative()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && this.maximized.take().is_some() {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .bg(crate::workspace::ui::palette::page(cx))
            .text_color(cx.theme().foreground)
            .children(self.render_proposal_banner(cx))
            .children(self.render_conflict_warning(cx))
            .children(self.render_stale_warning(cx))
            .when(!self.showing_source, |this| {
                this.children(self.render_removed(cx))
            })
            .when(!self.showing_source, |this| {
                this.children(self.render_zone(cx))
                    .children(self.render_typed(cx))
                    .children(self.render_picks(cx))
            })
            .child(body)
            .children(self.render_presence_names(cx))
            .into_any_element()
    }
}

/// `base`, or `base_2`, `base_3`…: the first that no block of `source` is
/// called. Read off the text rather than the spec, so a buffer that does not
/// parse yet still keeps its names; a word that is merely quoted somewhere
/// costs a suffix, never a clash.
fn free_block_name(source: &str, base: &str) -> String {
    let taken = |name: &str| source.contains(&format!("\"{name}\""));
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base}_{n}"))
        .find(|name| !taken(name))
        .expect("some suffix is free")
}

/// Each plot's block as written, from its keyword to the next block's: the
/// spans the model keeps mark only where each starts. What comes between —
/// a comment heading the next block — comes with it.
fn plot_blocks(spec: &Spec, source: &str) -> HashMap<String, String> {
    let mut starts: Vec<usize> = spec
        .sources
        .iter()
        // A source keeps only its name's place, a word into the block:
        // near enough to end the block before it.
        .map(|block| block.name_span.0)
        .chain(spec.views.iter().map(|block| block.span.0))
        .chain(spec.queries.iter().map(|block| block.span.0))
        .chain(spec.plots.iter().map(|block| block.span.0))
        .chain(spec.filters.iter().map(|block| block.span.0))
        .collect();
    starts.sort_unstable();
    spec.plots
        .iter()
        .map(|plot| {
            let start = plot.span.0;
            let end = starts
                .iter()
                .copied()
                .find(|&next| next > start)
                .unwrap_or(source.len());
            let block = source.get(start..end).unwrap_or_default().trim_end();
            (plot.name.clone(), block.to_string())
        })
        .collect()
}

/// Each plot's definition as text — its block as written and its query's
/// SQL — so two runs can tell which plots an edit changed. Where a block sits
/// in the file is no part of it: an edit above it moves it, not changes it.
fn plot_prints(spec: &Spec, blocks: &HashMap<String, String>) -> HashMap<String, String> {
    spec.plots
        .iter()
        .map(|plot| {
            let block = blocks
                .get(&plot.name)
                .map(String::as_str)
                .unwrap_or_default();
            let sql = spec
                .queries
                .iter()
                .find(|query| query.name == plot.query)
                .map(|query| query.text())
                .unwrap_or_default();
            // Whitespace aside: an editor that rewrites line endings or
            // re-indents the file has changed no plot.
            // With the views it reads: an edit to one changes what every
            // plot over it shows.
            let sql = super::source::expand(&sql, &[], &spec.views, Path::new(""));
            let text = format!("{block}\n{sql}");
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            (plot.name.clone(), text)
        })
        .collect()
}

/// How long a run goes before the loading spinner starts to show, and when
/// it is fully shown.
const LOADING_DELAY: std::time::Duration = std::time::Duration::from_millis(400);
const LOADING_FADE: std::time::Duration = std::time::Duration::from_millis(600);

/// How often the toolbar's "updated" line is redrawn: it counts in minutes.
const FRESH_TICK: std::time::Duration = std::time::Duration::from_secs(20);

/// Everything one run of a dashboard produces, computed off the UI thread.
struct Run {
    spec_error: Option<String>,
    spec: Option<Arc<Spec>>,
    /// Each plot's block as written (see `plot_blocks`), and its definition
    /// as text (see `plot_prints`).
    blocks: HashMap<String, String>,
    prints: HashMap<String, String>,
    plots: Vec<PreparedPlot>,
    results: HashMap<String, Arc<QueryResult>>,
    outcomes: Outcomes,
}

/// Read, parse, validate, run, prepare. Blocking — call it off the UI thread.
/// `chosen` — the picks and the typed text — narrows the queries that read
/// their filters; a query whose SQL comes out as `reuse` last ran it keeps
/// that outcome instead of running.
fn load(path: &Path, inline: Option<&str>, chosen: Chosen, reuse: &Outcomes) -> Run {
    // An embedded spec is the cell's own text, its errors numbered as the
    // cell numbers its lines.
    let display = match inline {
        Some(_) => crate::i18n::tr("notebook.dash.label").to_string(),
        None => path.display().to_string(),
    };
    let spec = (|| -> Result<(Spec, String), String> {
        let source = match inline {
            Some(source) => source.to_string(),
            None => std::fs::read_to_string(path).map_err(|e| format!("{display}: {e}"))?,
        };
        let file =
            model::parse(&source).map_err(|e| format!("{display}:{}: {}", e.line, e.message))?;
        let spec = model::validate(&file).map_err(|diagnostics| {
            diagnostics
                .iter()
                .map(|d| format!("{display}:{}: {}", d.line, d.message))
                .collect::<Vec<_>>()
                .join("\n")
        })?;
        Ok((spec, source))
    })();
    let (spec, blocks, prints) = match spec {
        Ok((spec, source)) => {
            let blocks = plot_blocks(&spec, &source);
            let prints = plot_prints(&spec, &blocks);
            (spec, blocks, prints)
        }
        Err(spec_error) => {
            return Run {
                spec_error: Some(spec_error),
                spec: None,
                blocks: HashMap::new(),
                prints: HashMap::new(),
                plots: Vec::new(),
                results: HashMap::new(),
                outcomes: HashMap::new(),
            };
        }
    };

    // Every query runs once, however many plots draw from it, and only after
    // it has been shown to read and nothing else: opening a file someone sent
    // must not be what runs its `DROP` or `COPY … TO`.
    // The check is on the SQL as written; what runs has the sources it names
    // in front of it, which only read.
    // Picks go in before the sources, which only read.
    let base = super::source::base_of(path);
    let search_path = super::source::search_path(&base);
    let zone = spec.timezone.as_deref().and_then(super::zone::Zone::parse);
    // One clock for the whole run: every query reads "today" as the same day.
    let clock = super::expression::Clock::now(zone);
    // The model metric queries ask, opened once for the run if one does.
    let mut models = super::metric::Models::of(path, &spec);
    let mut outcomes: Outcomes = HashMap::new();
    // A view's SQL goes in front of the queries that name it, so it is held
    // to the same check first; a file with a view that fails it runs nothing.
    let views_sound = match super::source::unsound_view(&spec.views) {
        Some((view, error)) => Err(format!("view {:?}: {error}", view.name)),
        None => Ok(()),
    };
    for query in &spec.queries {
        let sql = views_sound.clone().and_then(|()| {
            let predicates =
                super::filter::predicates_for(&spec, query, chosen.0, chosen.1, &clock);
            super::runnable(&spec, query, &predicates, &mut models, &base)
        });
        let entry = match sql {
            Err(error) => (String::new(), Err(error)),
            Ok(sql) => match reuse.get(&query.name) {
                Some((ran, outcome)) if *ran == sql => (sql, outcome.clone()),
                _ => {
                    let outcome =
                        match crate::compute::query::run_searching(search_path.as_deref(), &sql) {
                            Ok(QueryOutcome::Rows(result)) => Ok(Arc::new(match zone {
                                Some(zone) => {
                                    in_zone(result, zone, &picked_columns(&spec, &query.name))
                                }
                                None => result,
                            })),
                            Ok(QueryOutcome::Affected { .. }) => {
                                Err(trf("dashboard.query_not_rows", &[&query.name]))
                            }
                            Err(e) => Err(format!("{e:#}")),
                        };
                    (sql, outcome)
                }
            },
        };
        outcomes.insert(query.name.clone(), entry);
    }

    // validate() has already said every plot's query exists.
    let plots = spec
        .plots
        .iter()
        .map(|plot| {
            let mut prepared = prepare(plot, outcomes.get(&plot.query).map(|(_, outcome)| outcome));
            // A heatmap's series are its rows, an axis the query orders
            // (weekdays, hours): only a key's colours want name order.
            if plot.series.is_some() && !matches!(plot.kind.as_str(), "heatmap" | "timeline") {
                sort_series_by_name(&mut prepared);
            }
            prepared
        })
        .collect();

    let results = outcomes
        .iter()
        .filter_map(|(name, (_, outcome))| {
            outcome
                .as_ref()
                .ok()
                .map(|result| (name.clone(), result.clone()))
        })
        .collect();

    Run {
        spec_error: None,
        spec: Some(Arc::new(spec)),
        blocks,
        prints,
        plots,
        results,
        outcomes,
    }
}

/// `result` with its `TIMESTAMPTZ` columns moved to `zone`, except the columns
/// named in `keep`: a filter picks those, and its pick has to match the value
/// as stored. A `TIMESTAMP` names no zone and stays as it is.
fn in_zone(mut result: QueryResult, zone: super::zone::Zone, keep: &[String]) -> QueryResult {
    let columns: Vec<usize> = result
        .columns
        .iter()
        .enumerate()
        .filter(|(_, column)| {
            column.duck_type.starts_with("Timestamp(")
                && !column.duck_type.ends_with("None)")
                && !keep.iter().any(|k| k.eq_ignore_ascii_case(&column.name))
        })
        .map(|(ix, _)| ix)
        .collect();
    for row in &mut result.rows {
        for &ix in &columns {
            if let Some(moved) = row.get(ix).and_then(|cell| zone.shift(cell)) {
                row[ix] = moved;
            }
        }
    }
    result
}

/// The columns of `query` a filter picks on a plot that draws it.
fn picked_columns(spec: &Spec, query: &str) -> Vec<String> {
    spec.filters
        .iter()
        .filter(|filter| {
            spec.plots
                .iter()
                .any(|plot| plot.name == filter.plot && plot.query == query)
        })
        .map(|filter| filter.column.clone())
        .collect()
}

/// The picks and the typed text a run narrows its queries by.
type Chosen<'a> = (&'a HashMap<String, Pick>, &'a HashMap<String, String>);

/// The queries of `spec` a run will run again: all of them when nothing is
/// reused, otherwise those whose filters read differently under `chosen`
/// than under `ran` — the rest come back as they were.
fn rerun_set(spec: &Spec, reload: bool, chosen: Chosen, ran: Chosen) -> HashSet<String> {
    let zone = spec.timezone.as_deref().and_then(super::zone::Zone::parse);
    let clock = super::expression::Clock::now(zone);
    let reads = |query: &model::Query, (picks, typed): Chosen| {
        super::filter::predicates_for(spec, query, picks, typed, &clock)
    };
    spec.queries
        .iter()
        .filter(|query| reload || reads(query, chosen) != reads(query, ran))
        .map(|query| query.name.clone())
        .collect()
}

/// A picked cell as the band and the chip read it.
fn pick_text(value: &Option<String>) -> String {
    value.clone().unwrap_or_else(|| "NULL".into())
}

/// Plots in rows of the grid: each row takes plots in order until the next
/// would not fit in the twelve columns, then a new row starts. Indices into
/// the plot list, every plot in exactly one row.
fn grid_rows(widths: impl IntoIterator<Item = u8>) -> Vec<Vec<usize>> {
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut used = model::GRID_COLUMNS;
    for (ix, width) in widths.into_iter().enumerate() {
        if used + width > model::GRID_COLUMNS {
            rows.push(Vec::new());
            used = 0;
        }
        used += width;
        rows.last_mut().expect("pushed above").push(ix);
    }
    rows
}

#[cfg(test)]
mod tests {
    // Not `use super::*`: that brings `gpui_kit::*`, whose `test` macro
    // shadows the built-in `#[test]`.
    use super::{
        card_value_size, grid_rows, load, rerun_set, Pick, Run, SpecTableDelegate, CARD_VALUE_MAX,
        CARD_VALUE_MIN,
    };
    use crate::compute::query::{ColumnKind, ColumnMeta, QueryResult};
    use crate::workspace::spec::model;
    use crate::workspace::ui::results::sorted_rows;
    use gpui_kit::component::table::ColumnSort;
    use std::collections::{HashMap, HashSet};

    /// Several picks, a timeline and a time zone in a real window.
    mod board {
        use super::super::Dashboard;
        use super::proposals::{frame, open};
        use gpui_kit::{Entity, TestAppContext};

        const SPEC: &str = r#"
dashboard "Ops" { timezone = "+08:00" }
query "channels" { sql = "SELECT * FROM (VALUES ('web', 1), ('shop', 2), ('app', 3)) AS t(channel, n)" }
query "total" { sql = "SELECT sum(n) AS total FROM (VALUES ('web', 1), ('shop', 2), ('app', 3)) AS t(channel, n) WHERE $channel" }
query "steps" {
  sql = "SELECT * FROM (VALUES (TIMESTAMPTZ '2026-01-01 00:00:00+00', 'alice', 'login'), (TIMESTAMPTZ '2026-01-01 00:05:00+00', 'alice', 'read'), (TIMESTAMPTZ '2026-01-01 01:00:00+00', 'bob', 'write'), (NULL, 'bob', 'lost')) AS t(ts, who, what)"
}
plot "channels" { type = "bar" query = query.channels x = channel y = n }
plot "total" { type = "card" query = query.total }
plot "steps" { type = "timeline" query = query.steps x = ts series = who caption = what tooltip = [who] }
filter "channel" { plot = plot.channels multiple = true }
"#;

        fn settled(cx: &mut TestAppContext, view: &Entity<Dashboard>) {
            for _ in 0..2000 {
                cx.run_until_parked();
                if cx.read(|cx| !view.read(cx).is_running()) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("the dashboard never finished running");
        }

        fn total(cx: &TestAppContext, view: &Entity<Dashboard>) -> String {
            cx.read(|cx| view.read(cx).results["total"].rows[0][0].clone())
        }

        /// A click on the bar in `row`, as `bar_clicked` makes it.
        fn click(cx: &mut TestAppContext, view: &Entity<Dashboard>, row: usize) {
            cx.update(|cx| {
                view.update(cx, |this, cx| {
                    let result = this.results["channels"].clone();
                    this.pick_row("channels", &result, row, true, cx);
                })
            });
            settled(cx, view);
        }

        /// A typed filter in a real window: its box starts at the default,
        /// Enter applies what is typed, and text that does not parse stays in
        /// the box with why, the filter keeping what it had.
        #[gpui_kit::test]
        fn a_typed_filter_box_applies_on_enter(cx: &mut TestAppContext) {
            use gpui_kit::component::input::InputEvent;
            cx.executor().allow_parking();
            let _guard = crate::compute::db::connection_guard();
            crate::storage::history::with_test_history(|| {
                crate::compute::db::open_memory().unwrap();
                let dir =
                    std::env::temp_dir().join(format!("ducklocal_typed_{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).unwrap();
                let spec = dir.join("a.dash");
                std::fs::write(
                    &spec,
                    r#"
query "total" { sql = "SELECT sum(n) AS total FROM (VALUES ('web', 1), ('shop', 2), ('app', 3)) AS t(channel, n) WHERE $channel" }
plot "total" { type = "card" query = query.total }
filter "channel" {
  type    = "string"
  column  = channel
  default = "-shop"
}
"#,
                )
                .unwrap();

                let (window, view) = open(cx, &spec);
                settled(cx, &view);
                frame(cx, window);
                assert_eq!(total(cx, &view), "4", "the default leaves shop out");
                let input = cx.read(|cx| view.read(cx).typed_inputs["channel"].0.clone());
                assert_eq!(cx.read(|cx| input.read(cx).value().to_string()), "-shop");

                let enter = |cx: &mut TestAppContext, text: &str| {
                    window
                        .update(cx, |_, window, cx| {
                            input.update(cx, |input, cx| {
                                input.set_value(text.to_string(), window, cx);
                                cx.emit(InputEvent::PressEnter {
                                    secondary: false,
                                    shift: false,
                                });
                            });
                        })
                        .unwrap();
                    settled(cx, &view);
                };
                enter(cx, "web, app");
                assert_eq!(total(cx, &view), "4");
                enter(cx, "sh%");
                assert_eq!(total(cx, &view), "2");
                enter(cx, "web\\");
                assert_eq!(
                    total(cx, &view),
                    "2",
                    "a mistake keeps the filter as it was"
                );
                frame(cx, window);
                cx.read(|cx| {
                    let summary = view.read(cx).summary();
                    let filter = &summary["filters"][0];
                    assert_eq!(filter["type"], "string");
                    assert_eq!(filter["text"], "sh%");
                    assert!(filter["error"].as_str().unwrap().contains("ends in \\"));
                });
                let _ = std::fs::remove_dir_all(&dir);
            });
        }

        #[gpui_kit::test]
        fn a_timeline_draws_in_its_zone_and_a_bar_collects_picks(cx: &mut TestAppContext) {
            cx.executor().allow_parking();
            let _guard = crate::compute::db::connection_guard();
            crate::storage::history::with_test_history(|| {
                crate::compute::db::open_memory().unwrap();
                let dir =
                    std::env::temp_dir().join(format!("ducklocal_board_{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).unwrap();
                let spec = dir.join("a.dash");
                std::fs::write(&spec, SPEC).unwrap();

                let (window, view) = open(cx, &spec);
                settled(cx, &view);
                frame(cx, window);
                cx.read(|cx| {
                    let this = view.read(cx);
                    assert_eq!(this.spec_error, None);
                    let steps = this.plots.iter().find(|p| p.name == "steps").unwrap();
                    assert_eq!(steps.failure, None);
                    let timeline = steps.timeline.as_ref().unwrap();
                    assert_eq!(timeline.lanes, ["alice", "bob"]);
                    assert_eq!(timeline.events.len(), 3);
                    assert_eq!(timeline.skipped, 1);
                    assert_eq!(timeline.events[0].when, "2026-01-01 08:00:00");
                    assert_eq!(timeline.events[1].since_previous, Some(300.));
                    assert!(steps.notice.as_deref().is_some());
                });
                assert_eq!(total(cx, &view), "6");

                click(cx, &view, 0);
                assert_eq!(total(cx, &view), "1");
                click(cx, &view, 2);
                assert_eq!(total(cx, &view), "4");
                frame(cx, window);
                cx.read(|cx| {
                    let summary = view.read(cx).summary();
                    let filter = &summary["filters"][0];
                    assert_eq!(filter["multiple"], true);
                    assert_eq!(filter["value"], "web");
                    assert_eq!(filter["values"], serde_json::json!(["web", "app"]));
                });

                click(cx, &view, 0);
                assert_eq!(total(cx, &view), "3");
                click(cx, &view, 2);
                assert_eq!(
                    total(cx, &view),
                    "6",
                    "the last value out clears the filter"
                );
                cx.read(|cx| {
                    assert_eq!(view.read(cx).summary()["filters"][0]["picked"], false);
                });
                frame(cx, window);
                let _ = std::fs::remove_dir_all(&dir);
            });
        }
        const GRID_SPEC: &str = r#"query "q" { sql = "SELECT 1 AS n" }

plot "a" { type = "bar" query = query.q x = n y = n width = 6 }

plot "b" { type = "bar" query = query.q x = n y = n width = 6 }

# The notes go last.
plot "c" { type = "text" title = "Notes" }
"#;

        /// Hold panel `ix` — by its corner when `resize` — move the pointer
        /// by `by`, and let go.
        fn drag(
            cx: &mut TestAppContext,
            window: gpui_kit::AnyWindowHandle,
            view: &Entity<Dashboard>,
            ix: usize,
            resize: bool,
            by: gpui_kit::Point<gpui_kit::Pixels>,
        ) {
            use gpui_kit::{point, px, AppContext as _, Modifiers, MouseButton, MouseMoveEvent};
            let start = point(px(200.), px(200.));
            cx.update_window(window, |_, window, cx| {
                view.update(cx, |this, cx| {
                    let hold = if resize {
                        super::super::Hold::Corner
                    } else {
                        super::super::Hold::Grip
                    };
                    this.begin_drag(ix, hold, start, cx);
                    let event = MouseMoveEvent {
                        position: start + by,
                        pressed_button: Some(MouseButton::Left),
                        modifiers: Modifiers::default(),
                    };
                    this.drag_to(&event, window, cx);
                    this.end_drag(window, cx);
                })
            })
            .unwrap();
            frame(cx, window);
        }

        /// Where each plot stands, by name, as last drawn: (left, width, top
        /// in rows, height in rows).
        fn stands(cx: &TestAppContext, view: &Entity<Dashboard>) -> Vec<(String, u8, u8, u8, u8)> {
            cx.read(|cx| {
                let this = view.read(cx);
                let row = crate::workspace::spec::grid::GRID_ROW;
                this.placed
                    .iter()
                    .map(|&(ix, rect)| {
                        let rows = |px: f32| (px / row).round() as u8;
                        (
                            this.plots[ix].name.clone(),
                            rect.x,
                            rect.w,
                            rows(rect.y),
                            rows(rect.h),
                        )
                    })
                    .collect()
            })
        }

        /// By the pointer alone, at the edge of a tab that scrolls: the
        /// scrollbar is not over the handles, and let go a plot slides home.
        #[gpui_kit::test]
        fn the_pointer_resizes_and_carries_plots_in_a_tab_that_scrolls(cx: &mut TestAppContext) {
            use gpui_kit::test::TestWindowExt as _;
            use gpui_kit::{point, px, AppContext as _};
            cx.executor().allow_parking();
            let _guard = crate::compute::db::connection_guard();
            crate::storage::history::with_test_history(|| {
                crate::compute::db::open_memory().unwrap();
                let dir = std::env::temp_dir()
                    .join(format!("ducklocal_grid_pointer_{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).unwrap();
                let spec = dir.join("grid.dash");
                std::fs::write(
                    &spec,
                    r#"query "q" { sql = "SELECT range AS n FROM range(30)" }
plot "wide" { type = "line" query = query.q x = n y = n width = 12 }
plot "left" { type = "bar" query = query.q x = n y = n width = 4 }
plot "rows" { type = "table" query = query.q width = 8 }
plot "last" { type = "bar" query = query.q x = n y = n width = 6 }
"#,
                )
                .unwrap();
                let (window, view) = open(cx, &spec);
                settled(cx, &view);
                frame(cx, window);
                frame(cx, window);
                let column = cx
                    .read(|cx| view.read(cx).grid_bounds.get().unwrap().size.width.as_f32() / 12.);
                let pull = |cx: &mut TestAppContext, id: (&'static str, usize), x: f32, y: f32| {
                    cx.update_window(window, |_, window, cx| {
                        window.render_frame(cx);
                        let from = window.find(id).bounds().center();
                        window.drag(from, from + point(px(x * column), px(y * 30.)), cx);
                    })
                    .unwrap();
                    // Settled, the handles are where the plots are again.
                    cx.executor()
                        .advance_clock(std::time::Duration::from_millis(400));
                    frame(cx, window);
                };
                // (left, width, top, height) of a plot.
                let at = |cx: &TestAppContext, name: &str| {
                    let all = stands(cx, &view);
                    let s = all.iter().find(|s| s.0 == name).unwrap();
                    (s.1, s.2, s.3, s.4)
                };

                let (_, _, _, tall) = at(cx, "wide");
                pull(cx, ("dashboard-resize", 0), -4., -2.);
                assert_eq!(at(cx, "wide"), (0, 8, 0, tall - 2), "by the corner");
                pull(cx, ("dashboard-resize-right", 0), 4., 3.);
                assert_eq!(at(cx, "wide"), (0, 12, 0, tall - 2), "width alone");
                pull(cx, ("dashboard-resize-bottom", 0), -3., -1.);
                assert_eq!(at(cx, "wide"), (0, 12, 0, tall - 3), "height alone");

                // Carried left of where it was, the table goes first on the
                // row, and is drawn on its way there once let go.
                let (_, width, top, _) = at(cx, "rows");
                cx.update_window(window, |_, window, cx| {
                    let from = window.find(("dashboard-move", 2usize)).bounds().center();
                    window.drag(from, from + point(px(-4. * column), px(-10.)), cx);
                })
                .unwrap();
                assert_eq!(at(cx, "rows").0, 0);
                let drawn = |cx: &mut TestAppContext| {
                    cx.update_window(window, |_, window, cx| {
                        window.render_frame(cx);
                        window.find(("dashboard-move", 2usize)).bounds().origin
                    })
                    .unwrap()
                };
                let released = drawn(cx);
                cx.executor()
                    .advance_clock(std::time::Duration::from_millis(400));
                let home = drawn(cx);
                assert!(released != home, "slides rather than jumps");
                assert_eq!(drawn(cx), home);
                let rows = at(cx, "rows");
                assert_eq!((rows.0, rows.1, rows.2), (0, width, top));
                assert!(cx.read(|cx| view.read(cx).is_dirty(cx)));
                let _ = std::fs::remove_dir_all(&dir);
            });
        }

        #[gpui_kit::test]
        fn a_dragged_plot_moves_and_resizes_and_the_source_keeps_it(cx: &mut TestAppContext) {
            cx.executor().allow_parking();
            let _guard = crate::compute::db::connection_guard();
            crate::storage::history::with_test_history(|| {
                crate::compute::db::open_memory().unwrap();
                let dir =
                    std::env::temp_dir().join(format!("ducklocal_grid_{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).unwrap();
                let spec = dir.join("grid.dash");
                std::fs::write(&spec, GRID_SPEC).unwrap();

                let (window, view) = open(cx, &spec);
                settled(cx, &view);
                frame(cx, window);
                frame(cx, window);
                let before = stands(cx, &view);
                assert_eq!(before[0].0, "a");
                assert_eq!((before[1].1, before[1].3), (6, 0), "b beside a");
                assert_eq!((before[2].1, before[2].2), (0, 12), "c under both");

                // The notes, carried to the top, go before the charts.
                let up = gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(-2000.));
                drag(cx, window, &view, 2, false, up);
                let moved = stands(cx, &view);
                let names: Vec<&str> = moved.iter().map(|s| s.0.as_str()).collect();
                assert_eq!(names, ["c", "a", "b"]);
                assert_eq!(moved[0].3, 0, "c on top");
                assert!(moved[1].3 > 0 && moved[1].3 == moved[2].3, "{moved:?}");
                let text = cx.read(|cx| {
                    let this = view.read(cx);
                    assert!(this.is_dirty(cx), "the layout is an unsaved edit");
                    this.source_editor().unwrap().read(cx).value().to_string()
                });
                let c = text.find("plot \"c\"").unwrap();
                assert!(c < text.find("plot \"a\"").unwrap(), "{text}");
                assert!(text.starts_with("query \"q\""), "{text}");
                assert!(
                    text.contains("# The notes go last.\nplot \"c\""),
                    "the comment travels with its plot: {text}"
                );
                assert!(text.contains("width = 6 left = 6 height = 10 }"), "{text}");
                assert!(std::fs::read_to_string(&spec).unwrap() == GRID_SPEC);

                // Saved, the spec says the layout itself: nothing moves.
                cx.update(|cx| view.update(cx, |this, cx| this.save(cx)))
                    .unwrap();
                settled(cx, &view);
                frame(cx, window);
                cx.read(|cx| assert!(view.read(cx).layout_edit.is_none()));
                assert_eq!(stands(cx, &view), moved);

                // Widened by three columns from its corner, a pushes b, which
                // it now overlaps, down under it.
                let column = cx
                    .read(|cx| view.read(cx).grid_bounds.get().unwrap().size.width.as_f32() / 12.);
                let wider = gpui_kit::point(gpui_kit::px(column * 3.), gpui_kit::px(0.));
                let a_ix = cx.read(|cx| {
                    view.read(cx)
                        .plots
                        .iter()
                        .position(|p| p.name == "a")
                        .unwrap()
                });
                drag(cx, window, &view, a_ix, true, wider);
                let resized = stands(cx, &view);
                let a = resized.iter().find(|s| s.0 == "a").unwrap().clone();
                let b = resized.iter().find(|s| s.0 == "b").unwrap().clone();
                assert_eq!((a.1, a.2), (0, 9));
                assert_eq!((b.1, b.3), (6, a.3 + a.4), "{resized:?}");
                let _ = std::fs::remove_dir_all(&dir);
            });
        }
    }

    /// A proposal in a real dashboard: offered without touching the spec,
    /// reviewed, and decided on. Over a real file, so what the person is
    /// promised is what is on disk.
    mod proposals {
        use super::super::Dashboard;
        use crate::test_support::Opened as _;
        use crate::workspace::spec::proposal::{self, Change, Status};
        use gpui_kit::component::{Theme, ThemeMode};
        use gpui_kit::test::TestWindowExt;
        use gpui_kit::{
            px, size, AnyWindowHandle, AppContext, Bounds, Entity, Point, TestAppContext,
            WindowBounds, WindowOptions,
        };
        use std::path::{Path, PathBuf};

        const SPEC: &str = "query \"q\" {\n  sql = <<SQL\nSELECT 1 AS n\nSQL\n}\n\
                            plot \"p\" {\n  type = \"bar\"\n  query = query.q\n  x = \"n\"\n  y = \"n\"\n}\n";
        const NEW: &str = "query \"q\" {\n  sql = <<SQL\nSELECT 2 AS n\nSQL\n}\n\
                           plot \"p\" {\n  type = \"bar\"\n  query = query.q\n  x = \"n\"\n  y = \"n\"\n}\n";
        const BROKEN: &str = "query \"q\" {";

        fn scratch(name: &str) -> PathBuf {
            let dir = std::env::temp_dir()
                .join(format!("ducklocal_review_{name}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let spec = dir.join("a.dash");
            std::fs::write(&spec, SPEC).unwrap();
            spec
        }

        /// Stage `text` the way the command does.
        fn propose(spec: &Path, text: &str) {
            let from = spec.with_file_name("new.dash");
            std::fs::write(&from, text).unwrap();
            let args: Vec<std::ffi::OsString> = vec![spec.into(), "--from".into(), from.into()];
            proposal::run(&args).unwrap();
        }

        pub(super) fn open(
            cx: &mut TestAppContext,
            spec: &Path,
        ) -> (AnyWindowHandle, Entity<Dashboard>) {
            cx.update(|cx| {
                gpui_kit::init(cx);
                crate::workspace::ui::init(cx);
                Theme::change(ThemeMode::Light, None, cx);
            });
            let path = spec.to_path_buf();
            cx.update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: Point::default(),
                            size: size(px(1024.), px(640.)),
                        })),
                        ..Default::default()
                    },
                    cx,
                    |_, cx| cx.new(|cx| Dashboard::new(1, path, cx)),
                )
            })
            .opened(cx)
            .expect("open test window")
        }

        pub(super) fn frame(cx: &mut TestAppContext, window: AnyWindowHandle) {
            cx.update_window(window, |_, window, cx| window.render_frame(cx))
                .unwrap();
        }

        /// Until the checks have landed; they run on a real thread.
        fn review_checked(cx: &mut TestAppContext, view: &Entity<Dashboard>) {
            cx.update(|cx| view.update(cx, |this, cx| this.open_review(cx)));
            for _ in 0..1000 {
                cx.run_until_parked();
                let done = cx.read(|cx| {
                    view.read(cx)
                        .review
                        .as_ref()
                        .is_some_and(|review| review.verdict.is_some())
                });
                if done {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("the checks never landed");
        }

        #[gpui_kit::test]
        fn a_proposal_is_offered_reviewed_and_decided(cx: &mut TestAppContext) {
            cx.executor().allow_parking();
            let _guard = crate::compute::db::connection_guard();
            crate::storage::history::with_test_history(|| {
                crate::compute::db::open_memory().unwrap();

                // Rejected: offered, shown, and the spec never moved.
                let spec = scratch("reject");
                propose(&spec, NEW);
                let (window, view) = open(cx, &spec);
                let offered = cx.read(|cx| view.read(cx).proposal.clone());
                assert!(offered.is_some_and(|p| p.is_pending()));
                frame(cx, window);
                review_checked(cx, &view);
                frame(cx, window);
                cx.read(|cx| {
                    let this = view.read(cx);
                    let review = this.review.as_ref().unwrap();
                    assert!(review.verdict.as_ref().unwrap().passed());
                    let changed =
                        |change| review.diff.iter().filter(|l| l.change == change).count();
                    assert_eq!(changed(Change::Removed), 1);
                    assert_eq!(changed(Change::Added), 1);
                    assert_eq!(this.summary()["proposal"]["reviewing"], true);
                });
                let said = cx.update(|cx| view.update(cx, |this, cx| this.reject_proposal(cx)));
                assert!(said.is_some());
                assert_eq!(std::fs::read_to_string(&spec).unwrap(), SPEC);
                assert_eq!(
                    proposal::load(&spec).unwrap().unwrap().status,
                    Status::Rejected
                );
                cx.read(|cx| {
                    let this = view.read(cx);
                    assert!(this.review.is_none() && this.proposal.is_none());
                });
                frame(cx, window);

                // Applied: on disk, with what it was kept, and the view follows.
                let spec = scratch("apply");
                propose(&spec, NEW);
                let (window, view) = open(cx, &spec);
                review_checked(cx, &view);
                cx.update(|cx| view.update(cx, |this, cx| this.apply_proposal(false, cx)))
                    .expect("says where the old version went");
                assert_eq!(std::fs::read_to_string(&spec).unwrap(), NEW);
                let applied = proposal::load(&spec).unwrap().unwrap();
                assert_eq!(applied.status, Status::Applied);
                assert_eq!(
                    std::fs::read_to_string(applied.backup.unwrap()).unwrap(),
                    SPEC
                );
                cx.read(|cx| assert!(view.read(cx).proposal.is_none()));
                frame(cx, window);

                // A malformed spec: failed, visibly, and needs saying so.
                let spec = scratch("broken");
                propose(&spec, BROKEN);
                let (window, view) = open(cx, &spec);
                review_checked(cx, &view);
                frame(cx, window);
                let said =
                    cx.update(|cx| view.update(cx, |this, cx| this.apply_proposal(false, cx)));
                assert_eq!(said, None, "the reason stays on the review");
                assert_eq!(std::fs::read_to_string(&spec).unwrap(), SPEC);
                cx.read(|cx| {
                    let review = view.read(cx).review.as_ref().map(|r| r.notice.clone());
                    assert!(review.flatten().is_some());
                });
                cx.update(|cx| view.update(cx, |this, cx| this.apply_proposal(true, cx)))
                    .expect("applied once told to");
                assert_eq!(std::fs::read_to_string(&spec).unwrap(), BROKEN);
                assert!(
                    proposal::load(&spec)
                        .unwrap()
                        .unwrap()
                        .applied_despite_failed_checks
                );

                // Edited since: refused, and the edit stands.
                let spec = scratch("stale");
                propose(&spec, NEW);
                let (window, view) = open(cx, &spec);
                review_checked(cx, &view);
                let edited = format!("{SPEC}\n");
                std::fs::write(&spec, &edited).unwrap();
                let said =
                    cx.update(|cx| view.update(cx, |this, cx| this.apply_proposal(false, cx)));
                assert_eq!(said, None);
                assert_eq!(std::fs::read_to_string(&spec).unwrap(), edited);
                cx.read(|cx| assert!(view.read(cx).proposal_stale));
                frame(cx, window);

                // Replaced while on screen: the review closes, not misleads.
                let spec = scratch("replaced");
                propose(&spec, NEW);
                let (_window, view) = open(cx, &spec);
                review_checked(cx, &view);
                propose(&spec, &format!("{NEW}\n"));
                cx.update(|cx| view.update(cx, |this, _| this.load_proposal()));
                cx.read(|cx| {
                    let this = view.read(cx);
                    assert!(this.review.is_none());
                    assert!(this.proposal.is_some());
                });
                assert_eq!(std::fs::read_to_string(&spec).unwrap(), SPEC);

                // A proposal file that does not read is reported, not ignored.
                let spec = scratch("corrupt");
                std::fs::write(proposal::path_for(&spec), "{ not json").unwrap();
                let (window, view) = open(cx, &spec);
                cx.read(|cx| {
                    let error = view.read(cx).proposal_error.clone();
                    assert!(error.unwrap().contains("proposal.json"));
                });
                frame(cx, window);
            });
        }
    }
    use std::path::Path;
    use std::sync::Arc;

    #[test]
    fn a_table_sorts_numbers_as_numbers_and_nulls_last() {
        let column = |name: &str, kind| ColumnMeta {
            name: name.into(),
            duck_type: String::new(),
            kind,
        };
        let result = QueryResult {
            columns: vec![
                column("name", ColumnKind::Text),
                column("n", ColumnKind::Numeric),
            ],
            rows: [["b", "10"], ["a", "9"], ["c", "NULL"], ["d", "1,200"]]
                .iter()
                .map(|row| row.iter().map(|cell| cell.to_string()).collect())
                .collect(),
            elapsed_ms: 0,
            truncated: false,
            text_nulls: Default::default(),
        };
        assert_eq!(sorted_rows(&result, 1, ColumnSort::Ascending), [1, 0, 3, 2]);
        assert_eq!(
            sorted_rows(&result, 1, ColumnSort::Descending),
            [3, 0, 1, 2]
        );
        assert_eq!(sorted_rows(&result, 0, ColumnSort::Ascending), [1, 0, 2, 3]);
        // A third click goes back to the query's own order.
        assert_eq!(sorted_rows(&result, 1, ColumnSort::Default), [0, 1, 2, 3]);
    }

    #[test]
    fn a_tables_copies_follow_the_shown_order() {
        let column = |name: &str| ColumnMeta {
            name: name.into(),
            duck_type: String::new(),
            kind: ColumnKind::Text,
        };
        let result = QueryResult {
            columns: vec![column("channel"), column("region")],
            rows: [["Web", "East"], ["App", "North"]]
                .iter()
                .map(|row| row.iter().map(|cell| cell.to_string()).collect())
                .collect(),
            elapsed_ms: 0,
            truncated: false,
            text_nulls: Default::default(),
        };
        let mut table = SpecTableDelegate::new(Arc::new(result));
        assert_eq!(table.row_text(0), "Web	East");
        assert_eq!(
            table.column_text(1),
            "East
North"
        );
        table.order = sorted_rows(&table.result, 0, ColumnSort::Ascending);
        assert_eq!(table.cell(0, 0), "App");
        assert_eq!(table.row_text(0), "App	North");
        assert_eq!(
            table.column_text(0),
            "App
Web"
        );
    }

    const BOARD: &str = r#"
source "orders" { path = "orders.csv" }
query "by_channel" { sql = "SELECT channel, sum(amount) AS amount FROM orders GROUP BY 1 ORDER BY 1" }
query "total" { sql = "SELECT sum(amount) AS total FROM orders WHERE $channel" }
query "count" { sql = "SELECT count(*) AS n FROM orders" }
plot "channels" { type = "bar" query = query.by_channel x = channel y = amount }
plot "total" { type = "card" query = query.total }
plot "count" { type = "card" query = query.count }
filter "channel" { plot = plot.channels }
"#;

    fn total(run: &Run) -> String {
        run.results["total"].rows[0][0].clone()
    }

    #[test]
    fn only_the_queries_a_pick_narrows_are_marked_as_rerunning() {
        let file = model::parse(BOARD).unwrap();
        let spec = model::validate(&file).unwrap();
        let none = HashMap::new();
        let no_text = HashMap::new();
        let mut web = HashMap::new();
        web.insert(
            "channel".to_string(),
            Pick {
                column: "channel".into(),
                values: vec![Some("web".into())],
            },
        );
        let names = |set: HashSet<String>| {
            let mut names: Vec<String> = set.into_iter().collect();
            names.sort();
            names
        };
        // A reload reads everything again.
        assert_eq!(
            names(rerun_set(&spec, true, (&none, &no_text), (&none, &no_text))),
            ["by_channel", "count", "total"]
        );
        // A pick re-runs the query that reads it — not the picking plot's own.
        assert_eq!(
            names(rerun_set(&spec, false, (&web, &no_text), (&none, &no_text))),
            ["total"]
        );
        // The same pick again changes nothing.
        assert!(rerun_set(&spec, false, (&web, &no_text), (&web, &no_text)).is_empty());
    }

    /// A typed filter starts at its default, what is typed replaces it, and
    /// blank filters nothing; only the queries that read it run again.
    #[test]
    fn typed_text_narrows_every_query_that_reads_it() {
        let _guard = crate::compute::db::connection_guard();
        crate::compute::db::open_memory().unwrap();
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/view-tests")
            .join(format!("typed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("orders.csv"),
            "channel,amount\nweb,10\nshop,20\nweb,5\n,1\n",
        )
        .unwrap();
        let board = BOARD
            .replace("filter \"channel\" { plot = plot.channels }", "")
            .replace("$channel", "$size")
            + "filter \"size\" {\n  type = \"number\"\n  column = amount\n  default = \">= 10\"\n}\n";
        let path = dir.join("board.dash");
        std::fs::write(&path, &board).unwrap();
        let none = HashMap::new();
        let mut typed = HashMap::new();

        let fresh = load(&path, None, (&none, &typed), &HashMap::new());
        assert_eq!(fresh.spec_error, None);
        assert_eq!(total(&fresh), "30", "the default is in force");

        typed.insert("size".to_string(), "< 10, null".to_string());
        let spec = fresh.spec.clone().unwrap();
        let ran = HashMap::new();
        let rerun: Vec<String> = rerun_set(&spec, false, (&none, &typed), (&none, &ran))
            .into_iter()
            .collect();
        assert_eq!(rerun, ["total"]);
        let narrowed = load(&path, None, (&none, &typed), &fresh.outcomes);
        assert_eq!(total(&narrowed), "6", "amounts 5 and 1");
        assert!(
            Arc::ptr_eq(&fresh.results["count"], &narrowed.results["count"]),
            "a query that reads no filter is reused"
        );

        typed.insert("size".to_string(), "  ".to_string());
        assert_eq!(
            total(&load(&path, None, (&none, &typed), &narrowed.outcomes)),
            "36",
            "blank filters nothing, default or not"
        );
    }

    /// A metric query runs what the model writes for it, under a comment
    /// naming the request and the model — the SQL a plot hands a query tab
    /// or a notebook — and a typed filter narrows it through its conditions.
    #[test]
    fn a_metric_query_runs_the_models_sql_and_says_whose_it_is() {
        let _guard = crate::compute::db::connection_guard();
        crate::compute::db::open_memory().unwrap();
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/view-tests")
            .join(format!("metric-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("model.ossie.yaml"),
            "version: 0.2.0.dev0\nname: shop\ndatasets:\n- name: orders\n  source: orders\n  fields:\n  \
             - name: channel\n    expression: {dialects: [{dialect: ANSI_SQL, expression: channel}]}\n    \
             dimension: {is_time: false}\n  - name: amount\n    \
             expression: {dialects: [{dialect: ANSI_SQL, expression: amount}]}\n    \
             dimension: {is_time: false}\nmetrics:\n- name: revenue\n  \
             expression: {dialects: [{dialect: ANSI_SQL, expression: SUM(orders.amount)}]}\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("orders.csv"),
            "channel,amount\nweb,10\nshop,20\nweb,5\n",
        )
        .unwrap();
        let path = dir.join("board.dash");
        std::fs::write(
            &path,
            r#"
source "orders" { path = "orders.csv" }
query "total" { metrics = [revenue] where = "$channel" }
plot "total" { type = "card" query = query.total }
filter "channel" {
  type   = "string"
  column = orders.channel
}
"#,
        )
        .unwrap();
        let none = HashMap::new();
        let mut typed = HashMap::new();
        let fresh = load(&path, None, (&none, &typed), &HashMap::new());
        assert_eq!(fresh.spec_error, None);
        assert_eq!(total(&fresh), "35");
        let (sql, _) = &fresh.outcomes["total"];
        assert!(
            sql.starts_with("-- Metric revenue, from model shop"),
            "{sql}"
        );

        typed.insert("channel".to_string(), "web".to_string());
        let narrowed = load(&path, None, (&none, &typed), &fresh.outcomes);
        assert_eq!(total(&narrowed), "15");
        let (sql, _) = &narrowed.outcomes["total"];
        assert!(
            sql.contains("where (\"orders\".\"channel\" = 'web')"),
            "{sql}"
        );
    }

    #[test]
    fn a_pick_narrows_the_queries_that_read_it_and_reuses_the_rest() {
        let _guard = crate::compute::db::connection_guard();
        crate::compute::db::open_memory().unwrap();
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/view-tests")
            .join(format!("pick-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("orders.csv"),
            "channel,amount\nweb,10\nshop,20\nweb,5\n,1\n",
        )
        .unwrap();
        let path = dir.join("board.dash");
        std::fs::write(&path, BOARD).unwrap();
        let no_text = HashMap::new();

        let fresh = load(&path, None, (&HashMap::new(), &no_text), &HashMap::new());
        assert_eq!(fresh.spec_error, None);
        assert_eq!(total(&fresh), "36");

        let mut picks = HashMap::new();
        picks.insert(
            "channel".to_string(),
            Pick {
                column: "channel".into(),
                values: vec![Some("web".into())],
            },
        );
        let narrowed = load(&path, None, (&picks, &no_text), &fresh.outcomes);
        assert_eq!(total(&narrowed), "15");
        // The picking plot's own query is not narrowed, and neither it nor a
        // query that reads no filter ran again: the same result comes back.
        for unchanged in ["by_channel", "count"] {
            assert!(
                Arc::ptr_eq(&fresh.results[unchanged], &narrowed.results[unchanged]),
                "{unchanged} ran again"
            );
        }
        assert_eq!(narrowed.results["by_channel"].rows.len(), 3);

        // The grid's NULL picks the rows with no channel.
        picks.get_mut("channel").unwrap().values = vec![None];
        assert_eq!(
            total(&load(&path, None, (&picks, &no_text), &narrowed.outcomes)),
            "1"
        );

        // Several values read any of them, NULL included.
        picks.get_mut("channel").unwrap().values = vec![Some("web".into()), Some("shop".into())];
        assert_eq!(
            total(&load(&path, None, (&picks, &no_text), &narrowed.outcomes)),
            "35"
        );
        picks.get_mut("channel").unwrap().values = vec![Some("shop".into()), None];
        assert_eq!(
            total(&load(&path, None, (&picks, &no_text), &narrowed.outcomes)),
            "21"
        );
        picks.get_mut("channel").unwrap().values = vec![None];

        // A reload reuses nothing: every query runs.
        let reloaded = load(&path, None, (&picks, &no_text), &HashMap::new());
        assert!(!Arc::ptr_eq(
            &fresh.results["count"],
            &reloaded.results["count"]
        ));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_dashboards_zone_moves_zoned_times_only_and_spares_a_picked_column() {
        let _guard = crate::compute::db::connection_guard();
        crate::compute::db::open_memory().unwrap();
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/view-tests")
            .join(format!("zone-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("board.dash");
        std::fs::write(
            &path,
            r#"
dashboard "Ops" { timezone = "+08:00" }
query "times" {
  sql = "SELECT TIMESTAMPTZ '2026-01-31 20:15:00.5+00' AS at, TIMESTAMPTZ '2026-01-31 20:15:00+00' AS seen, TIMESTAMP '2026-01-31 20:15:00' AS plain, NULL::TIMESTAMPTZ AS gone, 1 AS n"
}
query "others" { sql = "SELECT TIMESTAMPTZ '2026-01-31 20:15:00+00' AS seen" }
plot "times" { type = "bar" query = query.times x = seen y = n }
plot "others" { type = "table" query = query.others }
filter "seen" { plot = plot.times }
"#,
        )
        .unwrap();
        let run = load(
            &path,
            None,
            (&HashMap::new(), &HashMap::new()),
            &HashMap::new(),
        );
        assert_eq!(run.spec_error, None);
        assert_eq!(
            run.results["times"].rows[0],
            [
                "2026-02-01 04:15:00.5",
                "2026-01-31 20:15:00",
                "2026-01-31 20:15:00",
                "NULL",
                "1"
            ],
            "a picked column stays as stored and a plain TIMESTAMP as written"
        );
        assert_eq!(
            run.results["others"].rows[0],
            ["2026-02-01 04:15:00"],
            "the same column in a query no filter picks on moves"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_card_value_shrinks_to_fit_rather_than_clip() {
        // Room to spare, or no layout yet: full size.
        assert_eq!(card_value_size("42", Some(300.)), CARD_VALUE_MAX);
        assert_eq!(card_value_size("11,439,704.50", None), CARD_VALUE_MAX);
        // Thirteen characters in 150px: smaller, and it fits.
        let size = card_value_size("11,439,704.50", Some(150.));
        assert!(size < CARD_VALUE_MAX && 13. * 0.6 * size <= 150.);
        // Never below the floor, however narrow.
        assert_eq!(card_value_size("11,439,704.50", Some(20.)), CARD_VALUE_MIN);
    }

    #[test]
    fn only_the_plots_an_edit_touches_print_differently() {
        let prints = |source: &str| {
            let file = crate::workspace::spec::model::parse(source).unwrap();
            let spec = crate::workspace::spec::model::validate(&file).unwrap();
            super::plot_prints(&spec, &super::plot_blocks(&spec, source))
        };
        let spec = |title: &str, sql: &str| {
            format!(
                "query \"q\" {{
  sql = \"{sql}\"
}}
                 plot \"a\" {{
  type = \"card\"
  query = query.q
  title = \"{title}\"
}}
                 plot \"b\" {{
  type = \"card\"
  query = query.q
  title = \"B\"
}}
"
            )
        };
        let before = prints(&spec("A", "SELECT 1 AS n"));
        // A longer title moves plot b down the file without changing it.
        let retitled = prints(&spec("A, renamed at length", "SELECT 1 AS n"));
        assert_ne!(before["a"], retitled["a"]);
        assert_eq!(before["b"], retitled["b"]);
        // Line endings and indentation are not a change.
        let crlf = spec("A", "SELECT 1 AS n").replace('\n', "\r\n    ");
        assert_eq!(prints(&crlf)["b"], before["b"]);
        // A query both read changes both.
        let requeried = prints(&spec("A", "SELECT 2 AS n"));
        assert_ne!(before["b"], requeried["b"]);
    }

    #[test]
    fn plots_fill_rows_and_wrap() {
        // Four cards, then two halves, then a full row, then a lone third
        // that no longer fits beside an eight.
        assert_eq!(
            grid_rows([3, 3, 3, 3, 6, 6, 12, 8, 6]),
            vec![vec![0, 1, 2, 3], vec![4, 5], vec![6], vec![7], vec![8]]
        );
        // Existing specs: every plot the full width, one per row.
        assert_eq!(grid_rows([12, 12]), vec![vec![0], vec![1]]);
        assert!(grid_rows([]).is_empty());
    }
}
