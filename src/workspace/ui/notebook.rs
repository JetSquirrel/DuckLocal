//! A notebook as a workspace tab: a column of cells, each SQL with its own
//! results under it, or Markdown rendered in place.
//!
//! A SQL cell is a query tab in miniature — the same editor, completion,
//! error marks and results panel (table, chart, overview, export) — and runs
//! the same way, on the window's shared connection. So a table one cell
//! creates is there for the next, as in a DuckDB shell.
//!
//! Cells run one at a time, in the order asked: running a cell while another
//! is under way queues it, and Run all queues every SQL cell top to bottom,
//! stopping at the first failure as a script does.
//!
//! The file format is `crate::workspace::notebook`'s. What is on disk is the cells'
//! text. A saved notebook also remembers its runs: each run writes the cell's
//! entry in the run record beside it (`crate::workspace::notebook::run`) and keeps its
//! result in this machine's cache (`crate::workspace::notebook::cache`), so reopening it
//! shows each cell's last result and says whether that run still holds —
//! without running anything.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{
    Editor, EditorState, InputEvent, RangeDecorationCollection, RopeExt, TabSize,
    TextDecorationCollection,
};
use gpui_kit::component::menu::{DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::text::TextView;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    h_flex, v_flex, ActiveTheme, Disableable, Icon, IconName, Sizable, WindowExt,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use gpui_kit::assets::IconName as AssetIcon;

use crate::i18n::{tr, trf};
use crate::workspace::notebook::run::{Holds, Needs, Reason};
use crate::workspace::notebook::{cache, run, Cell, CellKind, Document};
use crate::workspace::spec::prepare::PreparedPlot;
use crate::workspace::spec::view::{Dashboard, DashboardEvent};
use crate::workspace::state::AppState;
use crate::workspace::ui::completion;
use crate::workspace::ui::results::ResultsPanel;

/// How tall a cell's results stand. A notebook is read top to bottom, so a
/// result is a window onto its rows rather than the whole screen.
const RESULTS_HEIGHT: f32 = 300.;
/// The fewest and most lines a SQL cell's editor shows before it scrolls.
const EDITOR_MIN_LINES: usize = 1;
const EDITOR_MAX_LINES: usize = 30;
/// The editor's rows, as a multiple of its code font size, and its insets
/// above and below together (with a pixel each for the box's border): what
/// `gpui_kit`'s `Editor` draws at its default size.
const EDITOR_LINE_HEIGHT: f32 = 1.5;
const EDITOR_INSETS: f32 = 18.;
/// The column left of each cell holding its run button and run number.
const GUTTER_WIDTH: f32 = 40.;
/// The space between cells, where the `+` appears.
const GAP_HEIGHT: f32 = 10.;
/// Key context on the notebook, for its Jupyter keys.
pub const NOTEBOOK_KEY_CONTEXT: &str = "Notebook";

gpui_kit::actions!(
    notebook,
    [
        /// ⌥↵: run the cell, then start a new SQL cell under it.
        RunAndInsertBelow,
        /// Esc: leave the cell's editor for the notebook ("command mode"),
        /// where A, B, Enter and the arrows act on the selected cell.
        EnterCommandMode
    ]
);
/// Ids for dash cells' dashboards, apart from any tab's: a dashboard keys its
/// row sizes on its id.
static NEXT_DASHBOARD_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 40);

/// How long typing rests before the cells are checked against the edit.
const RECHECK_AFTER: std::time::Duration = std::time::Duration::from_millis(400);

/// A SQL cell's last run, from the run record: shown above its result until
/// it runs in this window, and again once that run no longer holds.
struct LastRunView {
    holds: Holds,
    since: Vec<Reason>,
    needs: Needs,
    /// `2026-12-10 14:03`.
    ran_at: String,
    failed: bool,
    /// How many rows, and whether that was all of them.
    rows: Option<(u64, bool)>,
    /// The cell's text this was worked out against: an edit since makes it
    /// changed.
    text: String,
}

impl LastRunView {
    /// The cell says something else now than when this was worked out.
    fn edited(&self, cell: &NotebookCell, cx: &App) -> bool {
        cell.editor.read(cx).value() != self.text
    }
}

/// What a run leaves to write once its result is on screen: the record's
/// entry and the result to cache.
struct RunToKeep {
    /// `None` for an untitled notebook, whose record stays in memory.
    notebook: Option<PathBuf>,
    /// That record, before this run.
    unsaved: Option<serde_json::Value>,
    doc: Document,
    run: run::CellRun,
    sql: String,
    rows: Option<crate::compute::query::QueryResult>,
}

impl RunToKeep {
    /// Write the record, then cache the result. Neither may fail the run, or
    /// pass unnoticed. An untitled notebook has nowhere to write either: its
    /// record comes back with this run in it.
    fn write(self) -> Option<serde_json::Value> {
        let Some(notebook) = &self.notebook else {
            return Some(run::merged(
                self.unsaved.as_ref(),
                &self.doc,
                vec![self.run],
            ));
        };
        if let Err(error) = run::save(notebook, &self.doc, vec![self.run]) {
            tracing::warn!("Run record not written: {error}");
        }
        if let Some(rows) = &self.rows {
            if let Err(error) = cache::store(notebook, &self.sql, rows) {
                tracing::debug!("Result not cached: {error}");
            }
        }
        None
    }
}

/// Where a cell is in the run queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunState {
    Idle,
    Queued,
    Running,
}

struct NotebookCell {
    id: u64,
    kind: CellKind,
    editor: Entity<EditorState>,
    /// A SQL cell's results; created on its first run.
    results: Option<Entity<ResultsPanel>>,
    squiggles: TextDecorationCollection,
    fill: RangeDecorationCollection,
    run: RunState,
    /// Which run of the notebook this cell's results came from, `[3]`.
    run_number: Option<u64>,
    /// The last run failed; its marker says so.
    failed: bool,
    /// A Markdown or plot cell shows its editor rather than its rendering.
    editing: bool,
    /// What a plot's `data` calls this SQL cell: `name=` on its marker.
    name: Option<String>,
    /// Its results are the cached ones of a run before this window's.
    cached: bool,
    /// Bumped by every result this SQL cell gets, so a plot drawing it
    /// knows to prepare its chart again.
    result_version: u64,
    /// A dash cell's dashboard, and what it asks of the notebook.
    dash: Option<(Entity<Dashboard>, Subscription)>,
    /// A plot cell's chart as last prepared, and what from.
    plot: Option<PlotView>,
    /// Editor events for this cell; dropped when the cell is removed.
    _subscription: Subscription,
}

/// A plot cell's chart, prepared once per change rather than per frame.
struct PlotView {
    /// The cell's text, and the data cell and result it was prepared from:
    /// a change to any of them prepares it again.
    from: (String, Option<u64>, u64),
    shown: PlotShown,
}

enum PlotShown {
    Plot(Box<PreparedPlot>),
    /// Nothing to draw yet, and why: the data cell has not run, or failed.
    Waiting(SharedString),
    /// The cell itself is wrong: what `.dash` would say, a line each.
    Invalid(Vec<String>),
}

pub enum NotebookEvent {
    /// The notebook was written to a new path: the tab's title and the
    /// remembered set follow it.
    SavedAs(PathBuf),
}

impl EventEmitter<NotebookEvent> for Notebook {}

pub struct Notebook {
    state: Entity<AppState>,
    /// `None` until an untitled notebook is first saved.
    path: Option<PathBuf>,
    /// Its line of runs in the history until it has a path to go by.
    untitled_thread: String,
    plain: bool,
    /// Whether the notebook holds edits not yet written to its file.
    dirty: bool,
    /// Whether any plot cell may need its prepared chart refreshed.
    plots_dirty: bool,
    cells: Vec<NotebookCell>,
    next_cell_id: u64,
    /// The cell the toolbar's commands and ⌘↵ outside an editor act on.
    selected: Option<u64>,
    run_counter: u64,
    queue: VecDeque<u64>,
    /// The cell whose SQL is on the connection now.
    running: Option<u64>,
    /// A Run all stops at the first failure; a run of one cell does not
    /// clear what was queued after it.
    stop_on_failure: bool,
    /// Run all is under way: its dash cells run when the queue empties.
    dashboards_after_run: bool,
    scroll: ScrollHandle,
    /// Focused when no cell's editor is: Jupyter's command mode.
    focus_handle: FocusHandle,
    /// The reason a file could not be read, shown in place of the cells.
    load_error: Option<String>,
    /// Each SQL cell's last run from the record, by cell id.
    last_runs: HashMap<u64, LastRunView>,
    /// The run record of an untitled notebook, until it is saved.
    unsaved_record: Option<serde_json::Value>,
    _last_runs_task: Option<Task<()>>,
    /// Checking the last runs again, after a run or a pause in typing.
    _recheck_task: Option<Task<()>>,
    _worker: Option<Task<()>>,
}

impl Notebook {
    /// Open `path`, or start an untitled notebook of one empty SQL cell.
    pub fn new(
        state: Entity<AppState>,
        path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            state,
            path: path.clone(),
            untitled_thread: crate::storage::history::new_thread_id(),
            plain: false,
            dirty: false,
            plots_dirty: true,
            cells: Vec::new(),
            next_cell_id: 1,
            selected: None,
            run_counter: 0,
            queue: VecDeque::new(),
            running: None,
            stop_on_failure: false,
            dashboards_after_run: false,
            scroll: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            load_error: None,
            last_runs: HashMap::new(),
            unsaved_record: None,
            _last_runs_task: None,
            _recheck_task: None,
            _worker: None,
        };
        let doc = match &path {
            Some(path) => match std::fs::read_to_string(path) {
                Ok(text) => crate::workspace::notebook::parse(&text),
                Err(error) => {
                    this.load_error = Some(trf(
                        "notebook.open_failed",
                        &[&path.to_string_lossy(), &error.to_string()],
                    ));
                    Document {
                        cells: Vec::new(),
                        plain: true,
                    }
                }
            },
            None => Document {
                cells: vec![Cell::sql("")],
                plain: false,
            },
        };
        this.plain = doc.plain;
        for cell in doc.cells {
            let mut view = this.new_cell(cell.kind, &cell.source, window, cx);
            view.name = cell.name;
            this.cells.push(view);
        }
        // Markdown and plots open rendered; only a new one opens for editing.
        for cell in &mut this.cells {
            cell.editing = false;
        }
        this.selected = this.cells.first().map(|cell| cell.id);
        this.load_last_runs(window, cx);
        this
    }

    /// Work out whether each cell's last run holds, and show each SQL cell
    /// its cached result. In the background: fingerprints read files.
    fn load_last_runs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let wanted: Vec<(u64, String)> = self
            .cells
            .iter()
            .filter(|cell| cell.kind == CellKind::Sql && cell.results.is_none())
            .map(|cell| (cell.id, cell.editor.read(cx).value().to_string()))
            .filter(|(_, sql)| !sql.trim().is_empty())
            .collect();
        let check = self.check(cx);
        self._last_runs_task = Some(cx.spawn_in(window, async move |this, cx| {
            let views = crate::storage::epoch::unblock(move || check.views()).await;
            let shown = this.update(cx, |this, cx| this.show_last_runs(views, cx));
            if shown.is_err() {
                return;
            }
            for (id, sql) in wanted {
                let notebook = path.clone();
                let text = sql.clone();
                let Some(result) =
                    crate::storage::epoch::unblock(move || cache::load(&notebook, &text)).await
                else {
                    continue;
                };
                let shown = this.update_in(cx, |this, window, cx| {
                    this.show_cached(id, sql, result, window, cx);
                });
                if shown.is_err() {
                    return;
                }
            }
        }));
    }

    /// Show a cell's cached result, unless it has run, or been edited, since
    /// the cache was asked.
    fn show_cached(
        &mut self,
        id: u64,
        sql: String,
        result: crate::compute::query::QueryResult,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.index_of(id) else {
            return;
        };
        let cell = &self.cells[ix];
        if cell.results.is_some()
            || cell.run != RunState::Idle
            || cell.editor.read(cx).value() != sql
        {
            return;
        }
        let placement = crate::workspace::ui::run::placement(&self.state, &sql, cx);
        let results = cx.new(|cx| ResultsPanel::new(window, cx));
        results.update(cx, |results, cx| {
            results.set_outcome(
                Ok(crate::compute::query::QueryOutcome::Rows(result)),
                sql,
                window,
                cx,
            );
            // The cache keeps rows, not where they were computed.
            results.set_provenance(None, placement, cx);
        });
        let cell = &mut self.cells[ix];
        cell.results = Some(results);
        cell.cached = true;
        cell.result_version += 1;
        self.plots_dirty = true;
        cx.notify();
    }

    /// What it takes to say whether the cells' last runs hold as they stand.
    fn check(&self, cx: &App) -> Check {
        Check {
            path: self.path.clone(),
            unsaved: self.unsaved_record.clone(),
            doc: self.document(cx),
            ids: self.cells.iter().map(|cell| cell.id).collect(),
            ran_here: self
                .cells
                .iter()
                .map(|cell| cell.run_number.is_some())
                .collect(),
        }
    }

    fn show_last_runs(&mut self, views: HashMap<u64, LastRunView>, cx: &mut Context<Self>) {
        self.last_runs = views;
        cx.notify();
    }

    /// Check the last runs again once `after` passes with nothing else
    /// asking: an edit reaches the cells below it, not only its own.
    fn recheck(&mut self, after: std::time::Duration, cx: &mut Context<Self>) {
        self._recheck_task = Some(cx.spawn(async move |this, cx| {
            if !after.is_zero() {
                cx.background_executor().timer(after).await;
            }
            let Ok(check) = this.update(cx, |this, cx| this.check(cx)) else {
                return;
            };
            let views = crate::storage::epoch::unblock(move || check.views()).await;
            this.update(cx, |this, cx| this.show_last_runs(views, cx))
                .ok();
        }));
    }

    /// The SQL cells to run for every result shown to hold again.
    fn stale_cells(&self) -> Vec<u64> {
        let runs: Vec<_> = self
            .cells
            .iter()
            .map(|cell| {
                let view = self.last_runs.get(&cell.id)?;
                Some((view.holds, &view.needs))
            })
            .collect();
        run::to_rerun(&runs, |ix| self.cells[ix].run_number.is_some())
            .into_iter()
            .map(|ix| self.cells[ix].id)
            .collect()
    }

    /// How many cells [`Self::run_stale`] would run.
    pub fn stale_count(&self) -> usize {
        self.stale_cells().len()
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some() || !self.queue.is_empty()
    }

    pub fn has_load_error(&self) -> bool {
        self.load_error.is_some()
    }

    pub(crate) fn document(&self, cx: &App) -> Document {
        Document {
            cells: self
                .cells
                .iter()
                .map(|cell| Cell {
                    kind: cell.kind,
                    source: cell.editor.read(cx).value().to_string(),
                    name: cell.name.clone(),
                })
                .collect(),
            plain: self.plain,
        }
    }

    /// The cells hold edits the file does not. An untitled notebook is dirty
    /// once anything is typed into it.
    pub fn is_dirty(&self, _cx: &App) -> bool {
        self.load_error.is_none() && self.dirty
    }

    /// The editor ⌘-shortcuts and focus land in: the selected cell's.
    pub fn focused_editor(&self) -> Option<Entity<EditorState>> {
        let id = self.selected?;
        self.cells
            .iter()
            .find(|cell| cell.id == id)
            .or(self.cells.first())
            .map(|cell| cell.editor.clone())
    }

    fn new_cell(
        &mut self,
        kind: CellKind,
        source: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> NotebookCell {
        let id = self.next_cell_id;
        self.next_cell_id += 1;
        let notebook = cx.entity().downgrade();
        let editor = cx.new(|cx| {
            let state = EditorState::new(window, cx).tab_size(TabSize {
                tab_size: 2,
                hard_tabs: false,
            });
            match kind {
                CellKind::Sql => state.language("sql").line_number(true),
                CellKind::Markdown => state.line_number(false),
                CellKind::Plot => state
                    .language(crate::workspace::spec::highlight::LANGUAGE)
                    .line_number(false),
                CellKind::Dash => state
                    .language(crate::workspace::spec::highlight::LANGUAGE)
                    .line_number(true),
            }
        });
        let (squiggles, fill) = editor.update(cx, |state, cx| {
            // A dash cell reads as a .dash file does: its colours, with the
            // heredocs' SQL, and its completion. The highlighter goes in
            // before the editor first draws, or the stock one takes the slot.
            if kind == CellKind::Dash {
                state.lsp_mut().completion_provider = Some(std::rc::Rc::new(
                    crate::workspace::spec::view::SpecCompletionProvider,
                ));
                state.set_highlighter_factory(crate::workspace::spec::highlight::factory(), cx);
            }
            // A plot cell is a plot block's body: the same colours, and
            // completion that knows the notebook's SQL cells and columns.
            if kind == CellKind::Plot {
                state.lsp_mut().completion_provider = Some(std::rc::Rc::new(PlotCompletion {
                    notebook: notebook.clone(),
                    cell: id,
                }));
                state.set_highlighter_factory(crate::workspace::spec::highlight::factory(), cx);
            }
            if kind == CellKind::Sql {
                state.lsp_mut().completion_provider =
                    Some(completion::SqlCompletionProvider::new(self.state.clone()));
                state.set_highlighter_factory(crate::workspace::ui::sql_highlight::factory(), cx);
            }
            state.set_value(source.to_string(), window, cx);
            (
                state.create_decorations_collection(Vec::new(), cx),
                state.create_range_decorations_collection(Vec::new(), cx),
            )
        });
        let subscription =
            cx.subscribe_in(&editor, window, move |this, editor, event, window, cx| {
                match event {
                    InputEvent::Focus => {
                        this.selected = Some(id);
                        cx.notify();
                    }
                    InputEvent::Change => {
                        this.dirty = true;
                        if kind == CellKind::Plot {
                            this.plots_dirty = true;
                        }
                        if kind == CellKind::Sql && !this.last_runs.is_empty() {
                            this.recheck(RECHECK_AFTER, cx);
                        }
                        cx.notify();
                    }
                    // ⌘↵ runs the cell; ⇧↵ runs it and moves on, as in Jupyter.
                    // Both reach the editor as an Enter that has already put a
                    // newline in, so that comes out first.
                    InputEvent::PressEnter { secondary, shift } if *secondary || *shift => {
                        crate::workspace::ui::run::remove_enter_newline(editor, window, cx);
                        this.run_cell(id, window, cx);
                        if *shift {
                            this.select_next(id, window, cx);
                        }
                    }
                    InputEvent::Blur => {
                        // Clicking away from a Markdown, plot or dash cell
                        // shows what it says, unless there is nothing to show
                        // yet; a dash cell runs what it now says.
                        let leaving = this.cells.iter().any(|cell| {
                            cell.id == id
                                && cell.kind != CellKind::Sql
                                && cell.editing
                                && !editor.read(cx).value().trim().is_empty()
                        });
                        if leaving {
                            this.show_rendered(id, window, cx);
                        }
                    }
                    _ => {}
                }
            });
        let dash = (kind == CellKind::Dash && !source.trim().is_empty())
            .then(|| self.embed_dashboard(source.to_string(), window, cx));
        NotebookCell {
            dash,
            id,
            kind,
            editor,
            results: None,
            squiggles,
            fill,
            run: RunState::Idle,
            run_number: None,
            failed: false,
            editing: kind != CellKind::Sql,
            name: None,
            cached: false,
            result_version: 0,
            plot: None,
            _subscription: subscription,
        }
    }

    fn index_of(&self, id: u64) -> Option<usize> {
        self.cells.iter().position(|cell| cell.id == id)
    }

    /// A dash cell's dashboard, running `source`. Its relative paths start
    /// beside the notebook — or, untitled, in the folder the app runs in —
    /// and "Open in a query tab" on one of its plots puts that SQL in a new
    /// SQL cell under it instead.
    fn embed_dashboard(
        &mut self,
        source: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<Dashboard>, Subscription) {
        let base = self.path.clone().unwrap_or_else(|| {
            std::env::current_dir()
                .unwrap_or_default()
                .join(tr("notebook.save.suggested_name"))
        });
        let id = NEXT_DASHBOARD_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dash = cx.new(|cx| Dashboard::embedded(id, base, source, cx));
        let events = cx.subscribe_in(&dash, window, |this, dash, event, window, cx| {
            let DashboardEvent::OpenSql { sql, .. } = event;
            let after = this
                .cells
                .iter()
                .find(|cell| cell.dash.as_ref().is_some_and(|(d, _)| d == dash))
                .map(|cell| cell.id);
            this.insert_cell(CellKind::Sql, after, window, cx);
            if let Some(editor) = this.focused_editor() {
                editor.update(cx, |editor, cx| editor.set_value(sql.clone(), window, cx));
            }
        });
        (dash, events)
    }

    /// Leave a Markdown, plot or dash cell's editor for what it says. A dash
    /// cell's dashboard takes the text — made now, if the cell was empty
    /// when it was added — and runs it, keeping what it already ran.
    fn show_rendered(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.index_of(id) else {
            return;
        };
        let source = self.cells[ix].editor.read(cx).value().to_string();
        if source.trim().is_empty() {
            return;
        }
        self.cells[ix].editing = false;
        if self.cells[ix].kind == CellKind::Dash {
            match &self.cells[ix].dash {
                Some((dash, _)) => {
                    dash.update(cx, |dash, cx| dash.set_inline_source(source, cx));
                }
                None => {
                    let embedded = self.embed_dashboard(source, window, cx);
                    self.cells[ix].dash = Some(embedded);
                }
            }
        }
        cx.notify();
    }

    /// Re-run every dash cell's dashboard: after Run all, whose SQL cells
    /// may have changed the tables the dashboards read.
    fn reload_dashboards(&mut self, cx: &mut Context<Self>) {
        for cell in &self.cells {
            if let Some((dash, _)) = &cell.dash {
                dash.update(cx, |dash, cx| dash.reload(cx));
            }
        }
    }

    /// Put a new cell after `after` (or at the end), selected and focused.
    pub fn insert_cell(
        &mut self,
        kind: CellKind,
        after: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = after
            .and_then(|id| self.index_of(id))
            .map_or(self.cells.len(), |ix| ix + 1);
        self.insert_cell_at(kind, at, true, window, cx);
    }

    /// Put a new cell at index `at`, selected. `focus` puts the cursor in
    /// it; without, the notebook keeps focus, as Jupyter's A and B do.
    fn insert_cell_at(
        &mut self,
        kind: CellKind,
        at: usize,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = at.min(self.cells.len());
        // A plot starts as a bar of the result above it, and a dash cell as
        // a dashboard of that SQL with that bar — something to see at once
        // and edit from — and, with a result to draw, shows it.
        let columns = matches!(kind, CellKind::Plot | CellKind::Dash)
            .then(|| self.rows_above(at, cx))
            .flatten()
            .map(|rows| {
                rows.columns
                    .iter()
                    .map(|c| {
                        (
                            c.name.clone(),
                            c.kind == crate::compute::query::ColumnKind::Numeric,
                        )
                    })
                    .collect::<Vec<_>>()
            });
        let source = match kind {
            CellKind::Plot => {
                crate::workspace::notebook::plot::starter(columns.as_deref().unwrap_or(&[]))
            }
            CellKind::Dash => crate::workspace::notebook::plot::dash_starter(
                columns.as_ref().and(self.sql_above(at, cx)).as_deref(),
                columns.as_deref().unwrap_or(&[]),
            ),
            _ => String::new(),
        };
        let cell = self.new_cell(kind, &source, window, cx);
        let id = cell.id;
        self.cells.insert(at, cell);
        self.dirty = true;
        self.plots_dirty = true;
        if matches!(kind, CellKind::Plot | CellKind::Dash) && columns.is_some() {
            self.cells[at].editing = false;
            self.selected = Some(id);
        } else if focus {
            self.focus_cell(id, window, cx);
        } else {
            self.selected = Some(id);
            self.scroll.scroll_to_item(at);
        }
        cx.notify();
    }

    /// Put `cells` at the end, from somewhere else — a dashboard's plot —
    /// and run the first SQL cell among them, so its plot draws. A name one
    /// of them carries that a cell here already has takes a suffix, and the
    /// plots among them that drew it follow. A notebook that is still its
    /// one empty starting cell is replaced rather than added to.
    pub fn append_cells(&mut self, cells: Vec<Cell>, window: &mut Window, cx: &mut Context<Self>) {
        if cells.is_empty() || self.load_error.is_some() {
            return;
        }
        let blank = self.cells.len() == 1
            && self.cells[0].kind == CellKind::Sql
            && self.cells[0].editor.read(cx).value().trim().is_empty();
        if blank {
            self.cells.clear();
            self.queue.clear();
        }
        let mut taken: Vec<String> = self.cells.iter().filter_map(|c| c.name.clone()).collect();
        let mut renamed: Vec<(String, String)> = Vec::new();
        let mut first = None;
        let mut first_sql = None;
        for cell in cells {
            let name = cell.name.map(|name| {
                let free = crate::workspace::notebook::free_name(&name, &taken);
                if free != name {
                    renamed.push((name, free.clone()));
                }
                taken.push(free.clone());
                free
            });
            let source = match cell.kind {
                CellKind::Plot => {
                    crate::workspace::notebook::plot::redirect(&cell.source, &renamed)
                }
                _ => cell.source,
            };
            let mut view = self.new_cell(cell.kind, &source, window, cx);
            view.name = name;
            view.editing = false;
            first.get_or_insert(view.id);
            if cell.kind == CellKind::Sql {
                first_sql.get_or_insert(view.id);
            }
            self.cells.push(view);
        }
        self.dirty = true;
        self.plots_dirty = true;
        if let Some(id) = first {
            self.selected = Some(id);
            if let Some(ix) = self.index_of(id) {
                self.scroll.scroll_to_item(ix);
            }
        }
        if let Some(id) = first_sql {
            self.run_cell(id, window, cx);
        }
        cx.notify();
    }

    /// Esc: the notebook takes focus from the cell's editor. Leaving a
    /// Markdown, plot or dash cell's editor shows it rendered (its blur
    /// handler does that).
    fn enter_command_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_none() {
            self.selected = self.cells.first().map(|cell| cell.id);
        }
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// ⌥↵: run the selected cell, then a new SQL cell under it, to type in.
    fn run_and_insert_below(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected.or(self.cells.first().map(|cell| cell.id)) else {
            return;
        };
        self.run_cell(id, window, cx);
        self.insert_cell(CellKind::Sql, Some(id), window, cx);
    }

    /// Jupyter's command-mode keys, while the notebook rather than a cell's
    /// editor has focus: A and B add a SQL cell above or below the selected
    /// one, Enter edits it, ↑/↓ (or K/J) select the cell above or below.
    fn command_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus_handle.is_focused(window) {
            return;
        }
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
            return;
        }
        let selected = self
            .selected
            .and_then(|id| self.index_of(id))
            .or((!self.cells.is_empty()).then_some(0));
        let handled = match (keystroke.key.as_str(), modifiers.shift) {
            ("a", false) => {
                let at = selected.unwrap_or(0);
                self.insert_cell_at(CellKind::Sql, at, false, window, cx);
                true
            }
            ("b", false) => {
                let at = selected.map_or(self.cells.len(), |ix| ix + 1);
                self.insert_cell_at(CellKind::Sql, at, false, window, cx);
                true
            }
            ("enter", false) => {
                if let Some(ix) = selected {
                    let id = self.cells[ix].id;
                    self.focus_cell(id, window, cx);
                }
                true
            }
            ("up" | "k", false) => {
                self.select_index(selected.map_or(0, |ix| ix.saturating_sub(1)), cx);
                true
            }
            ("down" | "j", false) => {
                self.select_index(selected.map_or(0, |ix| ix + 1), cx);
                true
            }
            _ => false,
        };
        if handled {
            cx.stop_propagation();
        }
    }

    /// Select the cell at `ix` (clamped), leaving focus with the notebook.
    fn select_index(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(ix) = self.cells.len().checked_sub(1).map(|last| ix.min(last)) else {
            return;
        };
        self.selected = Some(self.cells[ix].id);
        self.scroll.scroll_to_item(ix);
        cx.notify();
    }

    /// The statement whose rows the nearest SQL cell above `at` shows: its
    /// last one, as a script's result is.
    fn sql_above(&self, at: usize, cx: &App) -> Option<String> {
        let cell = self.cells[..at.min(self.cells.len())]
            .iter()
            .rev()
            .find(|cell| cell.kind == CellKind::Sql)?;
        let text = cell.editor.read(cx).value().to_string();
        let piece = crate::compute::script::split(&text)
            .into_iter()
            .rfind(|piece| piece.kind == crate::compute::script::PieceKind::Sql)?;
        Some(text[piece.range].to_string())
    }

    /// The result of the nearest SQL cell above `at`, when it has one.
    fn rows_above(
        &self,
        at: usize,
        cx: &App,
    ) -> Option<std::rc::Rc<crate::compute::query::QueryResult>> {
        self.cells[..at.min(self.cells.len())]
            .iter()
            .rev()
            .find(|cell| cell.kind == CellKind::Sql)?
            .results
            .as_ref()?
            .read(cx)
            .primary_rows()
    }

    /// Prepare each plot cell whose text, data cell or data changed since it
    /// was last prepared. Called once per frame; a plot that has not changed
    /// costs a parse of its few lines.
    fn refresh_plots(&mut self, cx: &App) {
        use crate::workspace::notebook::{data_cell, plot};
        let index: Vec<Cell> = self
            .cells
            .iter()
            .map(|cell| Cell {
                kind: cell.kind,
                source: String::new(),
                name: cell.name.clone(),
            })
            .collect();
        for ix in 0..self.cells.len() {
            if self.cells[ix].kind != CellKind::Plot {
                continue;
            }
            let source = self.cells[ix].editor.read(cx).value().to_string();
            let read = plot::read(&source, self.cells[ix].id);
            let data = data_cell(&index, ix, read.data.as_deref());
            let from = (
                source,
                data.as_ref().ok().map(|&d| self.cells[d].id),
                data.as_ref().map_or(0, |&d| self.cells[d].result_version),
            );
            if self.cells[ix]
                .plot
                .as_ref()
                .is_some_and(|view| view.from == from)
            {
                continue;
            }
            let shown = match (read.plot, data) {
                (Err(errors), _) => PlotShown::Invalid(errors),
                (Ok(plot), _) if plot.kind == "text" => {
                    PlotShown::Plot(Box::new(crate::workspace::spec::prepare::prepare::<
                        crate::compute::query::QueryResult,
                    >(&plot, None)))
                }
                (Ok(_), Err(message)) => PlotShown::Invalid(vec![message]),
                (Ok(plot), Ok(d)) => {
                    let source = &self.cells[d];
                    match source
                        .results
                        .as_ref()
                        .and_then(|r| r.read(cx).primary_rows())
                    {
                        Some(rows) => {
                            let mut prepared = crate::workspace::spec::prepare::prepare(
                                &plot,
                                Some(&Ok::<_, String>(rows)),
                            );
                            // Unnamed, the plot would be titled by its made-up
                            // name: better no title than `cell_7`.
                            if plot.title.is_none() {
                                prepared.title.clear();
                            }
                            PlotShown::Plot(Box::new(prepared))
                        }
                        None if source.failed => {
                            PlotShown::Waiting(tr("notebook.plot.data_failed").into())
                        }
                        None => PlotShown::Waiting(tr("notebook.plot.waiting").into()),
                    }
                }
            };
            self.cells[ix].plot = Some(PlotView { from, shown });
        }
    }

    fn delete_cell(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        // A notebook always has a cell to type in.
        if self.cells.len() <= 1 || self.running == Some(id) {
            return;
        }
        let Some(ix) = self.index_of(id) else {
            return;
        };
        self.queue.retain(|queued| *queued != id);
        self.cells.remove(ix);
        self.dirty = true;
        self.plots_dirty = true;
        self.recheck(RECHECK_AFTER, cx);
        // The cell that took its place is selected; a SQL one takes the
        // cursor, a Markdown one stays rendered.
        let next = &self.cells[ix.min(self.cells.len() - 1)];
        self.selected = Some(next.id);
        if next.kind == CellKind::Sql {
            next.editor.read(cx).focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    fn move_cell(&mut self, id: u64, up: bool, cx: &mut Context<Self>) {
        let Some(ix) = self.index_of(id) else {
            return;
        };
        let to = if up {
            ix.checked_sub(1)
        } else {
            (ix + 1 < self.cells.len()).then_some(ix + 1)
        };
        if let Some(to) = to {
            self.cells.swap(ix, to);
            self.dirty = true;
            self.plots_dirty = true;
            self.recheck(RECHECK_AFTER, cx);
            cx.notify();
        }
    }

    fn focus_cell(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = Some(id);
        if let Some(ix) = self.index_of(id) {
            let cell = &mut self.cells[ix];
            if cell.kind != CellKind::Sql {
                cell.editing = true;
            }
            cell.editor.read(cx).focus_handle(cx).focus(window, cx);
            self.scroll.scroll_to_item(ix);
        }
        cx.notify();
    }

    /// ⇧↵: the cell after `id`, or a new SQL cell when it was the last.
    fn select_next(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.index_of(id) else {
            return;
        };
        match self.cells.get(ix + 1).map(|cell| cell.id) {
            Some(next) => {
                self.selected = Some(next);
                let cell = &self.cells[ix + 1];
                // Moving onto Markdown selects it, rendered; moving onto SQL
                // puts the cursor in it.
                if cell.kind == CellKind::Sql {
                    cell.editor.read(cx).focus_handle(cx).focus(window, cx);
                }
                self.scroll.scroll_to_item(ix + 1);
                cx.notify();
            }
            None => self.insert_cell(CellKind::Sql, Some(id), window, cx),
        }
    }

    /// ⌘↵ with no editor focused, and the toolbar's Run: the selected cell.
    pub fn run_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.selected.or(self.cells.first().map(|cell| cell.id)) {
            self.run_cell(id, window, cx);
        }
    }

    /// Run one cell, after whatever is already queued. A Markdown or plot
    /// cell's "run" is showing it rendered.
    pub fn run_cell(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.index_of(id) else {
            return;
        };
        if self.cells[ix].kind != CellKind::Sql {
            // Running a dash cell that is already showing runs its queries
            // again, the way a dashboard tab's reload does.
            if !self.cells[ix].editing {
                if let Some((dash, _)) = &self.cells[ix].dash {
                    dash.update(cx, |dash, cx| dash.reload(cx));
                }
            }
            self.show_rendered(id, window, cx);
            return;
        }
        if !self.is_running() {
            self.stop_on_failure = false;
        }
        self.enqueue(id, cx);
        self.start_worker(window, cx);
    }

    /// Run every SQL cell, top to bottom, stopping at the first that fails.
    pub fn run_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running() {
            return;
        }
        let ids: Vec<u64> = self
            .cells
            .iter()
            .filter(|cell| cell.kind == CellKind::Sql)
            .map(|cell| cell.id)
            .collect();
        self.run_in_order(ids, window, cx);
    }

    /// Run the cells whose results no longer hold, and what they need, top
    /// to bottom, stopping at the first that fails.
    pub fn run_stale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ids = self.stale_cells();
        if self.is_running() || ids.is_empty() {
            return;
        }
        self.run_in_order(ids, window, cx);
    }

    fn run_in_order(&mut self, ids: Vec<u64>, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_on_failure = true;
        for id in ids {
            self.enqueue(id, cx);
        }
        // The dashboards run once the SQL cells are done: they may read the
        // tables those cells make.
        self.dashboards_after_run = true;
        if self.queue.is_empty() {
            self.dashboards_after_run = false;
            self.reload_dashboards(cx);
        }
        self.start_worker(window, cx);
    }

    fn enqueue(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.running == Some(id) || self.queue.contains(&id) {
            return;
        }
        let Some(ix) = self.index_of(id) else {
            return;
        };
        // A blank cell has nothing to run; queueing it would show an empty
        // result as if something had.
        if self.cells[ix].editor.read(cx).value().trim().is_empty() {
            return;
        }
        self.cells[ix].run = RunState::Queued;
        self.queue.push_back(id);
        cx.notify();
    }

    /// Stop the statement on the connection and drop what was queued.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        for id in std::mem::take(&mut self.queue) {
            if let Some(ix) = self.index_of(id) {
                self.cells[ix].run = RunState::Idle;
            }
        }
        if self.running.is_some() {
            crate::compute::db::interrupt();
        }
        cx.notify();
    }

    fn start_worker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running.is_some() || self.queue.is_empty() {
            return;
        }
        let state = self.state.clone();
        self._worker = Some(cx.spawn_in(window, async move |this, cx| loop {
            // The next cell's SQL is read when its turn comes, not when it
            // was queued: an edit made while it waited is what runs.
            let Ok(Some((id, sql, folder, notebook, database, thread))) =
                this.update(cx, |this, cx| {
                    let next = this.take_next(cx)?;
                    // Read per cell: a Save As between cells moves the folder.
                    let folder = this.path.as_deref().and_then(|path| {
                        crate::workspace::spec::source::search_path(path.parent().unwrap_or(path))
                    });
                    let database = match &this.state.read(cx).target {
                        Some(crate::compute::db::DatabaseTarget::File(path)) => {
                            Some(PathBuf::from(path))
                        }
                        _ => None,
                    };
                    Some((
                        next.0,
                        next.1,
                        folder,
                        this.path.clone(),
                        database,
                        this.thread(),
                    ))
                })
            else {
                return;
            };
            let run_sql = sql.clone();
            let (executed, kept) = crate::storage::epoch::unblock(move || {
                let executed = crate::workspace::ui::run::execute_searching(
                    folder.as_deref(),
                    &run_sql,
                    thread,
                );
                let entry = run::window_run(
                    &run_sql,
                    &executed.script,
                    notebook.as_deref().map_or(Path::new(""), run::base_of),
                    database.as_deref(),
                );
                let rows = match executed.primary() {
                    Some((_, Ok(crate::compute::query::QueryOutcome::Rows(result))))
                        if notebook.is_some() =>
                    {
                        Some(result.clone())
                    }
                    _ => None,
                };
                let kept = (notebook, entry, rows);
                (executed, kept)
            })
            .await;
            let state = state.clone();
            let delivered = this.update_in(cx, |this, window, cx| {
                this.deliver(id, sql, executed, kept, &state, window, cx)
            });
            match delivered {
                Ok(Some(keep)) => {
                    // One at a time, in the worker: two writes of the record
                    // must not interleave.
                    let unsaved = crate::storage::epoch::unblock(move || keep.write()).await;
                    let refreshed = this.update(cx, |this, cx| {
                        if unsaved.is_some() {
                            this.unsaved_record = unsaved;
                            this.settle_record();
                        }
                        this.recheck(std::time::Duration::ZERO, cx)
                    });
                    if refreshed.is_err() {
                        return;
                    }
                }
                Ok(None) => {}
                Err(_) => return,
            }
        }));
    }

    /// The history keeps a notebook's runs together, across relaunches once
    /// it is saved.
    fn thread(&self) -> crate::storage::history::Thread {
        let (id, title) = match &self.path {
            Some(path) => (
                format!("notebook:{}", path.display()),
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            ),
            None => (
                self.untitled_thread.clone(),
                tr("notebook.untitled").to_string(),
            ),
        };
        crate::storage::history::Thread { id, title }
    }

    /// Mark the queue's next cell running and hand back its SQL; `None` when
    /// the queue is empty, which ends the worker.
    fn take_next(&mut self, cx: &mut Context<Self>) -> Option<(u64, String)> {
        self.running = None;
        while let Some(id) = self.queue.pop_front() {
            let Some(ix) = self.index_of(id) else {
                continue;
            };
            let sql = self.cells[ix].editor.read(cx).value().to_string();
            if sql.trim().is_empty() {
                self.cells[ix].run = RunState::Idle;
                continue;
            }
            self.run_counter += 1;
            let cell = &mut self.cells[ix];
            cell.run = RunState::Running;
            cell.run_number = Some(self.run_counter);
            // The last run's mark names a range in SQL about to be judged
            // again; stale red is worse than none.
            cell.squiggles.clear(cx);
            cell.fill.clear(cx);
            if let Some(results) = &cell.results {
                results.update(cx, |results, cx| results.set_running(cx));
            }
            self.running = Some(id);
            cx.notify();
            return Some((id, sql));
        }
        if std::mem::take(&mut self.dashboards_after_run) {
            self.reload_dashboards(cx);
        }
        cx.notify();
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn deliver(
        &mut self,
        id: u64,
        sql: String,
        executed: crate::workspace::ui::run::Executed,
        kept: (
            Option<PathBuf>,
            run::CellRun,
            Option<crate::compute::query::QueryResult>,
        ),
        state: &Entity<AppState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<RunToKeep> {
        let failed = matches!(executed.primary(), Some((_, Err(_))));
        let index = self.index_of(id);
        if let (Some(ix), Some((step, Err(error)))) = (index, executed.primary()) {
            let cell = &self.cells[ix];
            let range = executed.script.steps[step].piece.range.clone();
            crate::workspace::ui::run::mark_sql_error(
                &sql,
                0,
                &cell.squiggles,
                &cell.fill,
                range,
                error,
                cx,
            );
        }
        crate::workspace::ui::unsigned_extensions::ask_if_refused(state, &executed, window, cx);
        let execution = executed.script.execution.clone();
        let steps = executed.publish(state, &sql, cx);
        // The cell may have been deleted while it ran: the history and the
        // catalog still took the run, but there is nowhere to show it.
        let ix = index?;
        let results = match &self.cells[ix].results {
            Some(results) => results.clone(),
            None => {
                let results = cx.new(|cx| ResultsPanel::new(window, cx));
                self.cells[ix].results = Some(results.clone());
                results
            }
        };
        let shown_sql = sql.clone();
        let placement = crate::workspace::ui::run::placement(state, &sql, cx);
        results.update(cx, |results, cx| {
            results.set_script(steps, shown_sql, window, cx);
            results.set_provenance(Some(execution), placement, cx);
        });
        let cell = &mut self.cells[ix];
        cell.run = RunState::Idle;
        cell.failed = failed;
        cell.cached = false;
        cell.result_version += 1;
        self.plots_dirty = true;
        if failed && self.stop_on_failure {
            for queued in std::mem::take(&mut self.queue) {
                if let Some(ix) = self.index_of(queued) {
                    self.cells[ix].run = RunState::Idle;
                }
            }
        }
        cx.notify();
        // What it said was of the run before; the new one is checked once it
        // is on record.
        self.last_runs.remove(&id);
        let (notebook, mut run, rows) = kept;
        run.index = ix + 1;
        run.entry["index"] = serde_json::json!(ix + 1);
        Some(RunToKeep {
            unsaved: self.unsaved_record.clone(),
            notebook,
            doc: self.document(cx),
            run,
            sql,
            rows,
        })
    }

    /// Write the cells to the file. An untitled notebook asks where first;
    /// `then` runs once the text is on disk, and not at all when the save is
    /// cancelled or fails (which says why).
    pub fn save(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Window, &mut App) + 'static,
    ) {
        if self.load_error.is_some() {
            return;
        }
        match self.path.clone() {
            Some(path) => {
                // Deferred: the caller is usually mid-update itself (the
                // workspace saving before a close), and `then` reaches back
                // into it.
                if self.write_to(path, window, cx) {
                    cx.defer_in(window, move |_, window, cx| then(window, cx));
                }
            }
            None => {
                let rx = cx.prompt_for_new_path(
                    &start_directory(),
                    Some(tr("notebook.save.suggested_name")),
                );
                cx.spawn_in(window, async move |this, cx| {
                    let Ok(Ok(Some(path))) = rx.await else {
                        return;
                    };
                    let path = with_extension(path);
                    this.update_in(cx, move |this, window, cx| {
                        if this.write_to(path.clone(), window, cx) {
                            cx.emit(NotebookEvent::SavedAs(path));
                            then(window, cx);
                        }
                    })
                    .ok();
                })
                .detach();
            }
        }
    }

    fn write_to(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let text = crate::workspace::notebook::serialize(&self.document(cx));
        match std::fs::write(&path, &text) {
            Ok(()) => {
                self.dirty = false;
                self.path = Some(path);
                self.settle_record();
                cx.notify();
                true
            }
            Err(error) => {
                window.push_notification(
                    Notification::error(trf(
                        "notebook.save_failed",
                        &[&path.to_string_lossy(), &error.to_string()],
                    )),
                    cx,
                );
                false
            }
        }
    }

    /// Put the record kept while the notebook was untitled beside its file,
    /// once it has one.
    fn settle_record(&mut self) {
        let Some(path) = &self.path else {
            return;
        };
        if let Some(record) = self.unsaved_record.take() {
            if let Err(error) = run::write(path, &record) {
                tracing::warn!("Run record not written: {error}");
            }
        }
    }

    /// What `ducklocal open --state` reports of the notebook: each cell's
    /// kind and text, and a SQL cell's result as a query tab's is reported.
    pub fn summary(&self, cx: &App) -> serde_json::Value {
        use serde_json::json;
        let cells: Vec<_> = self
            .cells
            .iter()
            .map(|cell| {
                let mut entry = json!({
                    "kind": match cell.kind {
                        CellKind::Sql => "sql",
                        CellKind::Markdown => "markdown",
                        CellKind::Plot => "plot",
                        CellKind::Dash => "dash",
                    },
                    "source": cell.editor.read(cx).value().to_string(),
                    "selected": self.selected == Some(cell.id),
                });
                if let Some(results) = &cell.results {
                    entry["result"] = results.read(cx).summary();
                }
                if let Some((dash, _)) = &cell.dash {
                    entry["dashboard"] = dash.read(cx).summary();
                }
                entry
            })
            .collect();
        json!({"running": self.is_running(), "cells": cells})
    }

    /// How tall an editor stands for what it holds: the editor's own rows —
    /// its code font at its line height — and its insets, so a one-line cell
    /// is one line tall and a long one stops at `EDITOR_MAX_LINES`.
    fn editor_height(editor: &Entity<EditorState>, cx: &App) -> Pixels {
        let state = editor.read(cx);
        let rows = state.display_map().display_row_count();
        let lines = if rows == 0 {
            state.text().lines_len()
        } else {
            rows
        }
        .clamp(EDITOR_MIN_LINES, EDITOR_MAX_LINES);
        cx.theme().mono_font_size * EDITOR_LINE_HEIGHT * lines as f32 + px(EDITOR_INSETS)
    }

    /// A cell: a gutter with its run button and run number, the editor or
    /// the rendered Markdown, its results, and — on hover or while selected —
    /// move and delete at its top right. The selected cell is marked by a bar
    /// down its left edge rather than a box around it, so a column of cells
    /// reads as one document.
    /// The notebook as `format`, as it stands: each cell's text and what it
    /// shows now. Nothing runs.
    pub fn export(&self, format: crate::workspace::notebook::export::Format, cx: &App) -> String {
        use crate::workspace::notebook::export::{export, ExportCell, Output};
        let rows_of = |id: u64| {
            self.cells
                .iter()
                .find(|cell| cell.id == id)
                .and_then(|cell| cell.results.as_ref())
                .and_then(|results| results.read(cx).primary_rows())
        };
        let cells: Vec<ExportCell> = self
            .cells
            .iter()
            .map(|cell| {
                let output = match cell.kind {
                    CellKind::Markdown => Output::Nothing,
                    CellKind::Sql => match cell.results.as_ref().map(|r| r.read(cx)) {
                        None => Output::Nothing,
                        Some(results) => {
                            let script = results.script_outputs();
                            if !script.is_empty() {
                                Output::Many(script)
                            } else if let Some(message) = results.failure() {
                                Output::Failed(message)
                            } else if let Some((count, _)) = results.affected() {
                                Output::Affected(count)
                            } else {
                                results.primary_rows().map_or(Output::Nothing, Output::Rows)
                            }
                        }
                    },
                    CellKind::Plot => match cell.plot.as_ref() {
                        None => Output::Nothing,
                        Some(view) => match &view.shown {
                            PlotShown::Plot(plot) => {
                                Output::Plot(plot, view.from.1.and_then(rows_of))
                            }
                            PlotShown::Waiting(why) => Output::Note(why.to_string()),
                            PlotShown::Invalid(errors) => Output::Note(errors.join("\n")),
                        },
                    },
                    CellKind::Dash => cell
                        .dash
                        .as_ref()
                        .and_then(|(dashboard, _)| dashboard.read(cx).export_html())
                        .map_or(Output::Nothing, |page| Output::Dashboard(page_body(&page))),
                };
                ExportCell {
                    kind: cell.kind,
                    source: cell.editor.read(cx).value().to_string(),
                    run: cell.run_number,
                    output,
                }
            })
            .collect();
        let title = self
            .path
            .as_deref()
            .and_then(Path::file_stem)
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| tr("notebook.untitled").to_string());
        export(format, &title, &cells)
    }

    fn render_cell(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let cell = &self.cells[ix];
        let id = cell.id;
        let selected = self.selected == Some(id);
        let count = self.cells.len();
        let theme = cx.theme();
        let group: SharedString = format!("notebook-cell-{id}").into();
        // Controls that stay out of the way until the pointer is on the
        // cell, unless the cell is selected or they show something going on.
        let hover_only = |element: Div, keep: bool| {
            if keep {
                element
            } else {
                element
                    .opacity(0.)
                    .group_hover(group.clone(), |style| style.opacity(1.))
            }
        };

        let marker: Option<SharedString> = match (cell.kind, cell.run, cell.run_number) {
            (CellKind::Markdown, _, _) => None,
            (_, RunState::Running, _) => Some("[*]".into()),
            (_, RunState::Queued, _) => Some("[…]".into()),
            (_, RunState::Idle, Some(n)) => Some(format!("[{n}]").into()),
            (_, RunState::Idle, None) => None,
        };
        let busy = cell.run != RunState::Idle;
        let keep = selected || busy;
        let failed = cell.failed;
        let marker_text = |marker: SharedString| {
            div()
                .text_xs()
                .font_family(theme.mono_font_family.clone())
                .text_color(if failed {
                    theme.danger
                } else {
                    theme.muted_foreground
                })
                .child(marker)
        };
        // The run button and the run number share one slot, level with the
        // first line of code: the number shows there until the pointer is on
        // the cell, then the button takes its place. A selected or running
        // cell keeps the button, with the number under it.
        let gutter = v_flex()
            .w(crate::workspace::ui::scale::design(GUTTER_WIDTH))
            .flex_none()
            .items_center()
            .gap_0p5()
            .pt(px(3.))
            .when(cell.kind == CellKind::Sql, |this| {
                let slot = div()
                    .relative()
                    .child(
                        hover_only(div(), keep).child(
                            Button::new(("cell-run", id as usize))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Play)
                                .loading(cell.run == RunState::Running)
                                .tooltip(tr("notebook.cell.run.tooltip"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.run_cell(id, window, cx)
                                })),
                        ),
                    )
                    .when(!keep, |slot| {
                        slot.children(marker.clone().map(|marker| {
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .group_hover(group.clone(), |style| style.opacity(0.))
                                .child(marker_text(marker))
                        }))
                    });
                this.child(slot)
                    .when(keep, |this| this.children(marker.clone().map(marker_text)))
            });

        // Code sits in a quiet box, the way a code block does in prose.
        let notebook_id = cx.entity_id();
        let code_box = |editor: &Entity<EditorState>| {
            let height = Self::editor_height(editor, cx);
            let measured_editor = editor.clone();
            div()
                .w_full()
                .h(height)
                .rounded(theme.radius)
                .border_1()
                .border_color(if selected {
                    theme.border
                } else {
                    theme.border.opacity(0.6)
                })
                .overflow_hidden()
                .child(Editor::new(editor).h(relative(1.)).bordered(false))
                .map(|this| crate::workspace::ui::editor_keys::tab_accepts_completion(this, editor))
                .on_children_prepainted(move |_, window, cx| {
                    // Layout computes wrapping at the actual width, including on resize.
                    if Self::editor_height(&measured_editor, cx) != height {
                        window.on_next_frame(move |_, cx| cx.notify(notebook_id));
                    }
                })
        };
        // Until the cell runs here, what its last run was and whether it
        // still holds; after that, only when it no longer does.
        let last_run = self
            .last_runs
            .get(&id)
            .filter(|_| cell.kind == CellKind::Sql && cell.run == RunState::Idle)
            .filter(|view| {
                cell.run_number.is_none() || view.holds == Holds::Changed || view.edited(cell, cx)
            })
            .map(|view| render_last_run(view, cell, cx));
        let body = match cell.kind {
            CellKind::Sql => v_flex()
                .w_full()
                .gap_1p5()
                .child(code_box(&cell.editor))
                .children(last_run)
                .children(cell.results.clone().map(|results| {
                    // A statement that returned no rows is one line of news,
                    // not a panel of empty space.
                    let affected = (cell.run == RunState::Idle)
                        .then(|| results.read(cx).affected())
                        .flatten();
                    match affected {
                        Some((count, elapsed_ms)) => h_flex()
                            .gap_1p5()
                            .px_1()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(
                                Icon::new(IconName::CircleCheck)
                                    .small()
                                    .text_color(theme.success),
                            )
                            .child(trf(
                                "results.affected",
                                &[
                                    &count.to_string(),
                                    &crate::workspace::state::format_duration(elapsed_ms as i64),
                                ],
                            ))
                            .into_any_element(),
                        None => div()
                            .w_full()
                            .h(crate::workspace::ui::scale::design(RESULTS_HEIGHT))
                            .rounded(theme.radius)
                            .border_1()
                            .border_color(theme.border.opacity(0.6))
                            .overflow_hidden()
                            .child(results)
                            .into_any_element(),
                    }
                }))
                .into_any_element(),
            CellKind::Markdown | CellKind::Plot | CellKind::Dash if cell.editing => {
                code_box(&cell.editor).into_any_element()
            }
            // The dashboard at its own full height: the notebook scrolls,
            // and the dashboard's grid, cards and filters work as in a tab.
            CellKind::Dash => match &cell.dash {
                Some((dash, _)) => div()
                    .id(("cell-dash", id as usize))
                    .w_full()
                    .h(px(dash.read(cx).content_height()))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() == 2 {
                            this.focus_cell(id, window, cx);
                        }
                    }))
                    .child(dash.clone())
                    .into_any_element(),
                None => div()
                    .px_1()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(tr("notebook.cell.dash.empty"))
                    .into_any_element(),
            },
            CellKind::Plot => {
                let content = match cell.plot.as_ref().map(|view| &view.shown) {
                    Some(PlotShown::Plot(plot)) => div()
                        .w_full()
                        .h(crate::workspace::ui::scale::design(
                            crate::workspace::spec::view::standalone_plot_height(&plot.kind),
                        ))
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.border.opacity(0.6))
                        .overflow_hidden()
                        .child(crate::workspace::spec::view::standalone_plot(
                            id as usize,
                            plot,
                            cx,
                        ))
                        .into_any_element(),
                    Some(PlotShown::Waiting(message)) => h_flex()
                        .w_full()
                        .h(crate::workspace::ui::scale::design(64.))
                        .gap_2()
                        .justify_center()
                        .rounded(theme.radius)
                        .border_1()
                        .border_dashed()
                        .border_color(theme.border)
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(Icon::new(AssetIcon::ChartNoAxesColumn).small())
                        .child(message.clone())
                        .into_any_element(),
                    Some(PlotShown::Invalid(errors)) => v_flex()
                        .w_full()
                        .gap_0p5()
                        .px_3()
                        .py_2()
                        .rounded(theme.radius)
                        .bg(theme.danger.opacity(0.08))
                        .text_sm()
                        .text_color(theme.danger)
                        .children(errors.iter().map(|error| div().child(error.clone())))
                        .into_any_element(),
                    None => div().into_any_element(),
                };
                div()
                    .id(("cell-plot", id as usize))
                    .w_full()
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() == 2 {
                            this.focus_cell(id, window, cx);
                        }
                    }))
                    .child(content)
                    .into_any_element()
            }
            CellKind::Markdown => {
                let text = cell.editor.read(cx).value();
                let empty = text.trim().is_empty();
                div()
                    .id(("cell-markdown", id as usize))
                    .w_full()
                    .px_1()
                    .min_h(crate::workspace::ui::scale::design(28.))
                    .cursor_text()
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() == 2 {
                            this.focus_cell(id, window, cx);
                        }
                    }))
                    .map(|this| {
                        if empty {
                            this.text_sm()
                                .text_color(theme.muted_foreground)
                                .child(tr("notebook.cell.markdown.empty"))
                        } else {
                            this.child(
                                TextView::markdown(("cell-md", id as usize), text).selectable(true),
                            )
                        }
                    })
                    .into_any_element()
            }
        };

        let actions = hover_only(
            h_flex()
                .absolute()
                .top_1()
                .right_1()
                .gap_0p5()
                .p_0p5()
                .rounded(theme.radius)
                .bg(theme.background)
                .border_1()
                .border_color(theme.border.opacity(0.6)),
            selected,
        )
        // Markdown and plots show what they say; this is the way back to
        // the text, besides a double-click.
        .when(cell.kind != CellKind::Sql && !cell.editing, |this| {
            this.child(
                Button::new(("cell-edit", id as usize))
                    .ghost()
                    .xsmall()
                    .icon(AssetIcon::Code)
                    .tooltip(tr("notebook.cell.edit"))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.focus_cell(id, window, cx)),
                    ),
            )
        })
        .child(
            Button::new(("cell-up", id as usize))
                .ghost()
                .xsmall()
                .icon(IconName::ArrowUp)
                .tooltip(tr("notebook.cell.move_up"))
                .disabled(ix == 0)
                .on_click(cx.listener(move |this, _, _, cx| this.move_cell(id, true, cx))),
        )
        .child(
            Button::new(("cell-down", id as usize))
                .ghost()
                .xsmall()
                .icon(IconName::ArrowDown)
                .tooltip(tr("notebook.cell.move_down"))
                .disabled(ix + 1 >= count)
                .on_click(cx.listener(move |this, _, _, cx| this.move_cell(id, false, cx))),
        )
        .child(
            Button::new(("cell-delete", id as usize))
                .ghost()
                .xsmall()
                .icon(AssetIcon::Trash)
                .tooltip(tr("notebook.cell.delete"))
                .disabled(count <= 1 || cell.run == RunState::Running)
                .on_click(cx.listener(move |this, _, window, cx| this.delete_cell(id, window, cx))),
        );

        h_flex()
            .id(("notebook-cell", id as usize))
            .group(group.clone())
            .relative()
            .w_full()
            .items_start()
            .gap_1()
            .py_1()
            .pr_2()
            .rounded(theme.radius)
            .when(!selected, |this| {
                this.hover(|style| style.bg(theme.muted.opacity(0.35)))
            })
            // A straight bar down the selected cell's left edge; a left
            // border on a rounded box would curve at its ends.
            .when(selected, |this| {
                this.child(
                    div()
                        .absolute()
                        .left_0()
                        .top_1()
                        .bottom_1()
                        .w(px(2.))
                        .rounded_full()
                        .bg(theme.primary),
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    if this.selected != Some(id) {
                        this.selected = Some(id);
                        cx.notify();
                    }
                    // A rendered Markdown or plot cell has no editor to take
                    // focus: the notebook does, so A, B and Enter act on it.
                    let rendered = this.index_of(id).is_some_and(|ix| {
                        let cell = &this.cells[ix];
                        matches!(cell.kind, CellKind::Markdown | CellKind::Plot) && !cell.editing
                    });
                    if rendered {
                        this.focus_handle.focus(window, cx);
                    }
                }),
            )
            .child(gutter)
            .child(div().flex_1().min_w_0().child(body))
            .child(actions)
            .into_any_element()
    }

    /// The space between two cells, where a new one goes: a hairline and a
    /// `+` that appear only under the pointer, so the column stays quiet.
    /// `always` keeps the `+` showing — at the end of the notebook, where it
    /// is the obvious way to keep going.
    fn render_gap(&self, after: Option<u64>, always: bool, cx: &mut Context<Self>) -> AnyElement {
        let key = after.unwrap_or(0) as usize;
        let group: SharedString = format!("notebook-gap-{key}").into();
        let theme = cx.theme();
        let reveal = |element: Div| {
            if always {
                element
            } else {
                element
                    .opacity(0.)
                    .group_hover(group.clone(), |style| style.opacity(1.))
            }
        };
        let notebook = cx.entity().downgrade();
        div()
            .id(("notebook-gap", key))
            .group(group.clone())
            .relative()
            .w_full()
            .h(crate::workspace::ui::scale::design(GAP_HEIGHT))
            .flex()
            .items_center()
            .justify_center()
            .when(!always, |this| {
                this.child(reveal(
                    div()
                        .absolute()
                        .left(crate::workspace::ui::scale::design(GUTTER_WIDTH))
                        .right_0()
                        .top(crate::workspace::ui::scale::design(GAP_HEIGHT / 2.))
                        .h(px(1.))
                        .bg(theme.border),
                ))
            })
            .child(
                reveal(div().rounded_full().bg(theme.background)).child(
                    Button::new(("notebook-add", key))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Plus)
                        .tooltip(tr("notebook.add.tooltip"))
                        .dropdown_menu(move |menu, _, _| {
                            add_cell_menu(menu, notebook.clone(), after)
                        }),
                ),
            )
            .into_any_element()
    }
}

/// The two kinds of cell a `+` can add. `after` is the cell the new one
/// follows; `None` is the selected cell, which is what the toolbar's `+` means.
pub fn add_cell_menu(
    menu: PopupMenu,
    notebook: WeakEntity<Notebook>,
    after: Option<u64>,
) -> PopupMenu {
    let item = |label: &'static str, icon: AssetIcon, kind: CellKind| {
        let notebook = notebook.clone();
        PopupMenuItem::new(tr(label))
            .icon(icon)
            .on_click(move |_, window, cx| {
                notebook
                    .update(cx, |notebook, cx| {
                        let after = after.or(notebook.selected);
                        notebook.insert_cell(kind, after, window, cx);
                    })
                    .ok();
            })
    };
    menu.item(item(
        "notebook.add.sql_cell",
        AssetIcon::SquareTerminal,
        CellKind::Sql,
    ))
    .item(item(
        "notebook.add.markdown_cell",
        AssetIcon::Type,
        CellKind::Markdown,
    ))
    .item(item(
        "notebook.add.plot_cell",
        AssetIcon::ChartNoAxesColumn,
        CellKind::Plot,
    ))
    .item(item(
        "notebook.add.dash_cell",
        AssetIcon::LayoutDashboard,
        CellKind::Dash,
    ))
}

impl Render for Notebook {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.plots_dirty {
            self.refresh_plots(cx);
            self.plots_dirty = false;
        }
        if let Some(error) = &self.load_error {
            return div()
                .size_full()
                .p_4()
                .text_sm()
                .text_color(cx.theme().danger)
                .child(error.clone())
                .into_any_element();
        }
        let last = self.cells.len().saturating_sub(1);
        let mut column: Vec<AnyElement> = Vec::with_capacity(self.cells.len() * 2);
        for ix in 0..self.cells.len() {
            column.push(self.render_cell(ix, cx));
            let id = self.cells[ix].id;
            column.push(self.render_gap(Some(id), ix == last, cx));
        }
        div()
            .id("notebook-cells")
            .key_context(NOTEBOOK_KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &EnterCommandMode, window, cx| {
                this.enter_command_mode(window, cx)
            }))
            .on_action(cx.listener(|this, _: &RunAndInsertBelow, window, cx| {
                this.run_and_insert_below(window, cx)
            }))
            .on_key_down(cx.listener(Self::command_key))
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .bg(cx.theme().background)
            .child(
                v_flex()
                    .w_full()
                    .max_w(crate::workspace::ui::scale::design(1100.))
                    .mx_auto()
                    .px_4()
                    .py_3()
                    .children(column),
            )
            .into_any_element()
    }
}

/// The cells as they stand, to be checked against their last runs off the
/// window's thread.
struct Check {
    path: Option<PathBuf>,
    unsaved: Option<serde_json::Value>,
    doc: Document,
    ids: Vec<u64>,
    ran_here: Vec<bool>,
}

impl Check {
    /// Each cell's last run on record, by cell id.
    fn views(self) -> HashMap<u64, LastRunView> {
        let record = match &self.path {
            Some(path) => run::load(path),
            None => self.unsaved,
        };
        let Some(record) = record else {
            return HashMap::new();
        };
        let base = self.path.as_deref().map_or(Path::new(""), run::base_of);
        let views = last_run_views(&self.doc, &record, base, &self.ran_here);
        self.ids
            .into_iter()
            .zip(views)
            .filter_map(|(id, view)| Some((id, view?)))
            .collect()
    }
}

/// Each cell's last run in `record`, as `doc` stands, for the cells to show.
fn last_run_views(
    doc: &Document,
    record: &serde_json::Value,
    base: &Path,
    ran_here: &[bool],
) -> Vec<Option<LastRunView>> {
    run::last_runs(doc, record, base, |ix| ran_here[ix])
        .into_iter()
        .zip(&doc.cells)
        .map(|(last, cell)| {
            let last = last?;
            let entry = last.entry;
            let rows = entry["result"]["row_count"].as_u64().map(|count| {
                (
                    count,
                    entry["result"]["truncated"] == serde_json::json!(true),
                )
            });
            Some(LastRunView {
                holds: last.holds,
                since: last.since,
                needs: last.needs,
                ran_at: entry["ran_at"]
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .take(16)
                    .collect::<String>()
                    .replace('T', " "),
                failed: entry["status"] != serde_json::json!("ok"),
                rows,
                text: cell.source.clone(),
            })
        })
        .collect()
}

/// A cell's last run in a few words: what left it behind, or when it was.
/// The tooltip has the rest: when, what it returned, and every reason.
fn render_last_run(view: &LastRunView, cell: &NotebookCell, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let edited = view.edited(cell, cx);
    let (holds, since): (Holds, Vec<String>) = if edited {
        (
            Holds::Changed,
            vec![tr("notebook.since.edited").to_string()],
        )
    } else {
        (view.holds, view.since.iter().map(Reason::shown).collect())
    };
    let outcome = if view.failed {
        tr("notebook.last_run.failed").to_string()
    } else {
        match view.rows {
            Some((count, false)) => trf("notebook.last_run.rows", &[&count.to_string()]),
            Some((count, true)) => trf("notebook.last_run.rows_truncated", &[&count.to_string()]),
            None => tr("notebook.last_run.no_rows").to_string(),
        }
    };
    let (word, color) = match holds {
        Holds::Unchanged => (tr("notebook.last_run.unchanged"), theme.muted_foreground),
        Holds::Changed => (tr("notebook.last_run.changed"), theme.warning),
        Holds::Unchecked => (tr("notebook.last_run.unchecked"), theme.muted_foreground),
    };
    let ran = trf("notebook.last_run", &[&view.ran_at]);
    let line = if holds == Holds::Changed {
        let brief = match view.since.first() {
            Some(reason) if !edited => reason.brief(),
            _ => tr("notebook.stale.edited").to_string(),
        };
        trf("notebook.stale", &[&brief])
    } else if view.failed {
        format!("{ran} · {outcome}")
    } else {
        format!("{ran} · {word}")
    };
    let mut full = vec![format!("{ran} · {outcome} · {word}")];
    full.extend(since);
    let full = SharedString::from(full.join("\n"));
    v_flex()
        .px_1()
        .gap_0p5()
        .text_xs()
        .child(
            h_flex().child(
                div()
                    .id(("last-run", cell.id))
                    .aria_label(full.clone())
                    .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                    .text_color(color)
                    .child(line),
            ),
        )
        .when(cell.cached, |this| {
            this.child(
                div()
                    .text_color(theme.muted_foreground)
                    .child(tr("notebook.last_run.cached")),
            )
        })
        .into_any_element()
}

/// Where Save asks to put an untitled notebook first: the documents folder.
fn start_directory() -> PathBuf {
    directories::UserDirs::new()
        .map(|dirs| {
            dirs.document_dir()
                .unwrap_or_else(|| dirs.home_dir())
                .to_path_buf()
        })
        .unwrap_or_else(|| PathBuf::from("."))
}

/// A name typed without `.sql` gets it, so the file opens as a notebook
/// again.
fn with_extension(path: PathBuf) -> PathBuf {
    let has = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(crate::workspace::notebook::EXTENSION));
    if has {
        path
    } else {
        let mut name = path.into_os_string();
        name.push(".");
        name.push(crate::workspace::notebook::EXTENSION);
        PathBuf::from(name)
    }
}

/// Completion in a plot cell: `.dash` plot attributes, the notebook's named
/// SQL cells after `data =`, and the drawn cell's columns after `x =` and
/// the other column attributes.
/// What is between a page's `<body>` tags: a dashboard's page, set into
/// the notebook's.
fn page_body(page: &str) -> String {
    let start = page.find("<body>").map_or(0, |at| at + "<body>".len());
    let end = page.rfind("</body>").unwrap_or(page.len());
    page[start..end.max(start)].to_string()
}

struct PlotCompletion {
    notebook: WeakEntity<Notebook>,
    cell: u64,
}

impl PlotCompletion {
    /// The named SQL cells, and the columns of the result this plot draws.
    fn context(&self, text: &str, cx: &App) -> (Vec<String>, Vec<String>) {
        let Some(notebook) = self.notebook.upgrade() else {
            return Default::default();
        };
        let notebook = notebook.read(cx);
        let index: Vec<Cell> = notebook
            .cells
            .iter()
            .map(|cell| Cell {
                kind: cell.kind,
                source: String::new(),
                name: cell.name.clone(),
            })
            .collect();
        let names = index
            .iter()
            .filter(|cell| cell.kind == CellKind::Sql)
            .filter_map(|cell| cell.name.clone())
            .collect();
        let columns = notebook
            .index_of(self.cell)
            .and_then(|ix| {
                let read = crate::workspace::notebook::plot::read(text, self.cell);
                crate::workspace::notebook::data_cell(&index, ix, read.data.as_deref()).ok()
            })
            .and_then(|data| notebook.cells[data].results.as_ref())
            .and_then(|results| results.read(cx).primary_rows())
            .map(|rows| rows.columns.iter().map(|c| c.name.clone()).collect())
            .unwrap_or_default();
        (names, columns)
    }
}

impl gpui_kit::component::input::CompletionProvider for PlotCompletion {
    fn completions(
        &self,
        text: &gpui_kit::component::input::Rope,
        offset: usize,
        _trigger: lsp_types::CompletionContext,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<lsp_types::CompletionResponse>> {
        let (cells, columns) = self.context(&text.to_string(), cx);
        Task::ready(Ok(crate::workspace::spec::view::completion_response(
            text,
            offset,
            |source, line, col| {
                crate::workspace::spec::complete::complete_plot_cell(
                    source, line, col, &cells, &columns,
                )
            },
        )))
    }

    fn is_completion_trigger(&self, offset: usize, new_text: &str, cx: &mut App) -> bool {
        crate::workspace::spec::view::is_spec_completion_trigger(offset, new_text, cx)
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::Opened as _;
    use crate::workspace::notebook::run::Holds;
    use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};
    use std::path::{Path, PathBuf};

    fn open(cx: &mut TestAppContext, path: &Path) -> (AnyWindowHandle, Entity<super::Notebook>) {
        let path = path.to_path_buf();
        let (window, notebook) = cx
            .update(|cx| {
                gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, move |window, cx| {
                    let state = cx.new(crate::workspace::state::AppState::new);
                    cx.new(|cx| super::Notebook::new(state, Some(path), window, cx))
                })
            })
            .opened(cx)
            .expect("open test window");
        (window, notebook)
    }

    /// Run the app until `done`, or fail after a while: the work happens on
    /// real threads the test executor does not wait for.
    fn wait_for(cx: &mut TestAppContext, what: &str, done: impl Fn(&gpui_kit::App) -> bool) {
        for _ in 0..500 {
            cx.run_until_parked();
            if cx.update(|cx| done(cx)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("timed out waiting for {what}");
    }

    /// A saved notebook's run is remembered: the record beside it and the
    /// result in the cache. Opened again, it shows that result without
    /// running anything, and says whether the run still holds.
    #[gpui_kit::test]
    fn a_saved_notebook_shows_its_last_run_without_running(cx: &mut TestAppContext) {
        use gpui_kit::component::{Theme, ThemeMode};

        cx.executor().allow_parking();
        let _guard = crate::compute::db::connection_guard();
        crate::compute::db::open_memory().unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        let dir: PathBuf =
            std::env::temp_dir().join(format!("ducklocal_nb_runs_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("o.csv"), "n\n1\n2\n").unwrap();
        let path = dir.join("n.sql");
        let sql = "SELECT * FROM 'o.csv'";
        std::fs::write(&path, format!("-- %%\n{sql}\n")).unwrap();

        let (window, first) = open(cx, &path);
        // Nothing on record yet, so nothing to show.
        cx.run_until_parked();
        assert!(cx.update(|cx| first.read(cx).cells[0].results.is_none()));
        cx.update_window(window, |_, window, cx| {
            first.update(cx, |notebook, cx| notebook.run_all(window, cx))
        })
        .unwrap();
        let record = crate::workspace::notebook::run::record_path(&path);
        wait_for(cx, "the run record", |cx| {
            !first.read(cx).is_running() && record.exists()
        });
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
        assert_eq!(written["cells"][0]["by"], "window", "{written}");
        assert_eq!(written["cells"][0]["result"]["row_count"], 2, "{written}");
        assert_eq!(written["cells"][0]["sources"][0]["ref"], "o.csv");
        // The notebook itself is left as it was.
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("-- %%\n{sql}\n")
        );
        wait_for(cx, "the cached result", |_| {
            crate::workspace::notebook::cache::load(&path, &format!("{sql}\n")).is_some()
                || crate::workspace::notebook::cache::load(&path, sql).is_some()
        });

        let (_, again) = open(cx, &path);
        wait_for(cx, "the cached result on screen", |cx| {
            again.read(cx).cells[0].results.is_some()
        });
        cx.update(|cx| {
            let notebook = again.read(cx);
            let cell = &notebook.cells[0];
            assert!(cell.cached);
            assert!(cell.run_number.is_none(), "nothing ran");
            let rows = cell
                .results
                .as_ref()
                .unwrap()
                .read(cx)
                .primary_rows()
                .unwrap();
            assert_eq!(
                rows.rows,
                vec![vec!["1".to_string()], vec!["2".to_string()]]
            );
            assert_eq!(notebook.last_runs[&cell.id].holds, Holds::Unchanged);
        });

        // The file moves on: opened once more, the cell says so.
        std::fs::write(dir.join("o.csv"), "n\n1\n2\n3\n").unwrap();
        let (_, changed) = open(cx, &path);
        wait_for(cx, "the last run", |cx| {
            !changed.read(cx).last_runs.is_empty()
        });
        cx.update(|cx| {
            let notebook = changed.read(cx);
            let view = &notebook.last_runs[&notebook.cells[0].id];
            assert_eq!(view.holds, Holds::Changed);
            assert_eq!(view.since[0].english(), "o.csv has changed since");
        });
    }

    /// A cell edited and run again leaves the one reading its table out of
    /// date, which says so though it ran in this window; running what is out
    /// of date sets it right. With a file and without one.
    #[gpui_kit::test]
    fn a_result_left_behind_says_so_and_runs_again(cx: &mut TestAppContext) {
        use gpui_kit::component::{Theme, ThemeMode};

        cx.executor().allow_parking();
        let _guard = crate::compute::db::connection_guard();
        crate::compute::db::open_memory().unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        let dir: PathBuf =
            std::env::temp_dir().join(format!("ducklocal_nb_stale_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let text = "-- %%\nCREATE OR REPLACE TABLE stale_t AS SELECT 1 AS n\n\n\
            -- %%\nSELECT n FROM stale_t\n";

        for untitled in [false, true] {
            let path = dir.join(format!("n_{untitled}.sql"));
            std::fs::write(&path, text).unwrap();
            let (window, notebook) = open(cx, &path);
            if untitled {
                cx.update(|cx| notebook.update(cx, |notebook, _| notebook.path = None));
            }
            let shown = |cx: &gpui_kit::App| {
                let cell = &notebook.read(cx).cells[1];
                let rows = cell.results.as_ref()?.read(cx).primary_rows()?;
                Some(rows.rows[0][0].clone())
            };
            let settled = |notebook: &super::Notebook, ran: u64| {
                !notebook.is_running()
                    && notebook.run_counter == ran
                    && notebook.last_runs.len() == 2
            };
            cx.update_window(window, |_, window, cx| {
                notebook.update(cx, |notebook, cx| notebook.run_all(window, cx))
            })
            .unwrap();
            wait_for(cx, "the first run", |cx| settled(notebook.read(cx), 2));
            cx.update(|cx| {
                assert_eq!(shown(cx).as_deref(), Some("1"));
                assert_eq!(notebook.read(cx).stale_count(), 0);
            });

            // The edit alone reaches the cell below, before anything runs.
            let editor = cx.update(|cx| notebook.read(cx).cells[0].editor.clone());
            cx.update_window(window, |_, window, cx| {
                editor.update(cx, |editor, cx| {
                    let at = editor.value().find("1 AS n").unwrap();
                    editor.set_selected_range(at..at + 1, cx);
                    editor.replace("7", window, cx);
                })
            })
            .unwrap();
            cx.executor().advance_clock(super::RECHECK_AFTER * 2);
            wait_for(cx, "the edit to be noticed", |cx| {
                notebook.read(cx).stale_count() == 2
            });

            cx.update_window(window, |_, window, cx| {
                let first = notebook.read(cx).cells[0].id;
                notebook.update(cx, |notebook, cx| notebook.run_cell(first, window, cx))
            })
            .unwrap();
            wait_for(cx, "the first cell's run", |cx| {
                settled(notebook.read(cx), 3)
            });
            cx.update(|cx| {
                assert_eq!(shown(cx).as_deref(), Some("1"), "still the old result");
                let notebook = notebook.read(cx);
                assert_eq!(
                    notebook.last_runs[&notebook.cells[0].id].holds,
                    Holds::Unchanged
                );
                let view = &notebook.last_runs[&notebook.cells[1].id];
                assert_eq!(view.holds, Holds::Changed);
                assert!(view.since[0].english().contains("has run again since"));
                assert_eq!(notebook.stale_count(), 1);
            });

            cx.update_window(window, |_, window, cx| {
                notebook.update(cx, |notebook, cx| notebook.run_stale(window, cx))
            })
            .unwrap();
            wait_for(cx, "the second cell's run", |cx| {
                settled(notebook.read(cx), 4)
            });
            cx.update(|cx| {
                assert_eq!(shown(cx).as_deref(), Some("7"));
                assert_eq!(notebook.read(cx).stale_count(), 0);
            });
            let record = crate::workspace::notebook::run::record_path(&path);
            assert_eq!(record.exists(), !untitled);
            if untitled {
                // Saved, it takes its record along.
                cx.update_window(window, |_, window, cx| {
                    notebook.update(cx, |notebook, cx| {
                        assert!(notebook.write_to(path.clone(), window, cx))
                    })
                })
                .unwrap();
                assert!(record.exists());
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Exported after a run, the notebook carries its cells and what they
    /// show: Markdown as Markdown, each SQL cell with its rows.
    #[gpui_kit::test]
    fn an_export_carries_each_cell_and_its_result(cx: &mut TestAppContext) {
        use crate::workspace::notebook::export::Format;

        cx.executor().allow_parking();
        let _guard = crate::compute::db::connection_guard();
        crate::compute::db::open_memory().unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
        });
        let dir: PathBuf =
            std::env::temp_dir().join(format!("ducklocal_nb_export_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sales.sql");
        std::fs::write(
            &path,
            "-- %% [markdown]\n-- # Sales\n\n-- %%\nSELECT 41 + 1 AS answer\n",
        )
        .unwrap();

        let (window, notebook) = open(cx, &path);
        cx.update_window(window, |_, window, cx| {
            notebook.update(cx, |notebook, cx| notebook.run_all(window, cx))
        })
        .unwrap();
        wait_for(cx, "the run", |cx| {
            let notebook = notebook.read(cx);
            !notebook.is_running() && notebook.cells[1].run_number.is_some()
        });

        let text = cx.update(|cx| notebook.read(cx).export(Format::Ipynb, cx));
        let nb: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(nb["metadata"]["title"], "sales");
        assert_eq!(nb["cells"][0]["cell_type"], "markdown");
        assert_eq!(nb["cells"][0]["source"][0], "# Sales");
        let sql = &nb["cells"][1];
        assert_eq!(sql["source"][0], "SELECT 41 + 1 AS answer");
        let shown = sql["outputs"][0]["data"]["text/html"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|line| line.as_str())
            .collect::<String>();
        assert!(shown.contains(">42</td>"), "{shown}");

        let report = cx.update(|cx| notebook.read(cx).export(Format::Report, cx));
        assert!(report.contains("<h1>Sales</h1>"));
        assert!(!report.contains("SELECT 41"), "a report leaves the SQL out");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
