//! The view half of a `.dash` spec: a `.dash` file open as a workspace tab.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use super::presence::{self, Presence};
use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::base::{ResizeHandleContext, ResizeHandleState};
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::chart::AreaChart;
use gpui_kit::component::input::{CompletionProvider, Editor, EditorState, Rope, RopeExt, TabSize};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::resizable::{resizable_panel, resize_handle_appearance, v_resizable};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::table::{
    Column, ColumnSort, DataTable, TableDelegate, TableEvent, TableState,
};
use gpui_kit::component::{h_flex, v_flex, ActiveTheme, Icon, IconName, Sizable, StyledExt};
use gpui_kit::prelude::FluentBuilder;

use super::wheel::WheelLatch;
use gpui_kit::*;

use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    TextEdit,
};

use super::format::{full_text, short_text, NumberFormat};
use crate::i18n::{tr, trf};
use crate::query::{ColumnKind, QueryOutcome, QueryResult};
use crate::spec::comment_card::CommentCard;
use crate::spec::comments::{self, Author, Comments};
use crate::spec::complete::{self, CompletionKind};
use crate::spec::filter::Pick;
use crate::spec::model::{self, Spec};
use crate::spec::plot::{x_label_count, GroupedBars, SeriesPlot};
use crate::spec::prepare::{keep_series_order, prepare, Mood, PlotPoint, PreparedPlot};
use crate::spec::watch::{Debounce, FileStamp, POLL_INTERVAL};
use crate::ui::chart::{legend_row, map_notes, picking_legend_row, pie_parts, PieLook};
use crate::ui::completion::starts_with_ignore_case;
use crate::ui::geo::GeoPlot;
use crate::ui::results::{fit_column_width, sorted_rows};
use crate::ui::{banner, bounds_probe, centered_notice, loading_state, muted_xs, panel_frame};

const PLOT_DEFAULT: f32 = 300.;
const PIE_RADIUS: f32 = 0.44;
const PLOT_MIN: f32 = 160.;
const PLOT_MAX: f32 = 800.;
const CARD_DEFAULT: f32 = 104.;
const CARD_NOTED: f32 = 124.;
const CARD_MIN: f32 = 80.;
const CARD_MAX: f32 = 400.;
const TEXT_DEFAULT: f32 = 76.;
const TEXT_PADDING: f32 = 30.;
const TEXT_TITLE: f32 = 34.;
const TEXT_LINE: f32 = 24.;
const TEXT_CHAR: f32 = 8.5;
const TEXT_ROOM_GUESS: f32 = 900.;
const TEXT_MIN: f32 = 40.;
const PAGE_GAP: f32 = 8.;
const PANEL_RADIUS: f32 = 8.;
const SORT_ICON_WIDTH: f32 = 20.;
const TABLE_CHROME: f32 = 84.;
const TABLE_ROW: f32 = 30.;
const TABLE_MIN: f32 = 120.;
const CARD_INSET: f32 = 20.;
const CARD_PADDING: f32 = 2. * (CARD_INSET + 1.) + PAGE_GAP;
const CARD_VALUE_MAX: f32 = 32.;
const CARD_VALUE_MIN: f32 = 14.;
const PRESENCE_TAG_RISE: f32 = 8.;
const PRESENCE_TICK: std::time::Duration = std::time::Duration::from_millis(250);
const ADDING_HEIGHT: f32 = 56.;
const MAX_PREFIX_SCAN: usize = 64;

/// A `.dash` file open as a workspace tab.
pub struct Dashboard {
    id: u64,
    path: PathBuf,
    spec_error: Option<String>,
    stale_reason: Option<String>,
    plots: Vec<PreparedPlot>,
    results: HashMap<String, Arc<QueryResult>>,
    tables: Vec<Option<Entity<TableState<SpecTableDelegate>>>>,
    runs: RunQueue,
    showing_source: bool,
    source: Option<Result<String, String>>,
    source_editor: Option<Entity<EditorState>>,
    source_version: u64,
    editor_version: u64,
    known_stamp: FileStamp,
    conflict: bool,
    watcher: Option<Task<()>>,
    wheel: WheelLatch,
    spec: Option<Arc<Spec>>,
    picks: HashMap<String, Pick>,
    outcomes: Outcomes,
    plot_bounds: HashMap<String, Rc<Cell<Option<Bounds<Pixels>>>>>,
    pie_picked: HashMap<String, SharedString>,
    table_subscriptions: Vec<(EntityId, Subscription)>,
    sql_shown: HashSet<String>,
    sql_styles: super::highlight::SqlStyleCache,
    maximized: Option<String>,
    focus: FocusHandle,
    card_sizes: HashMap<usize, f32>,
    comments: Comments,
    comments_error: Option<String>,
    comment_open: Option<String>,
    comment_cards: HashMap<String, Entity<CommentCard>>,
    presence: Presence,
    presence_ticking: bool,
    _presence_tick: Option<Task<()>>,
    card_bounds: HashMap<String, Rc<Cell<Option<Bounds<Pixels>>>>>,
    painted: Rc<Cell<Option<Instant>>>,
    window_active: Rc<Cell<bool>>,
    plot_prints: HashMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunAction {
    Reload { external: bool },
    Refilter,
}

/// Serializes dashboard runs so concurrent reloads/refilters queue rather than drop.
#[derive(Debug, Default)]
struct RunQueue {
    running: bool,
    external_reload: bool,
    reload_pending: bool,
    external_reload_pending: bool,
    refilter_pending: bool,
}

impl RunQueue {
    fn is_running(&self) -> bool {
        self.running
    }

    fn request_reload(&mut self, external: bool) -> Option<RunAction> {
        if self.running {
            self.reload_pending = true;
            self.external_reload_pending |= external;
            return None;
        }
        self.running = true;
        self.external_reload = external;
        Some(RunAction::Reload { external })
    }

    fn clear_pending_external(&mut self) {
        self.external_reload_pending = false;
    }

    fn request_refilter(&mut self) -> Option<RunAction> {
        if self.running {
            self.refilter_pending = true;
            return None;
        }
        self.running = true;
        self.external_reload = false;
        Some(RunAction::Refilter)
    }

    /// Mark the in-flight run complete, returning `(was_external, next_action)`.
    fn finish(&mut self) -> (bool, Option<RunAction>) {
        let was_external = std::mem::take(&mut self.external_reload);
        self.running = false;
        if std::mem::take(&mut self.reload_pending) {
            let external = std::mem::take(&mut self.external_reload_pending);
            self.refilter_pending = false;
            self.running = true;
            self.external_reload = external;
            (was_external, Some(RunAction::Reload { external }))
        } else if std::mem::take(&mut self.refilter_pending) {
            self.running = true;
            self.external_reload = false;
            (was_external, Some(RunAction::Refilter))
        } else {
            (was_external, None)
        }
    }
}

pub enum DashboardEvent {
    OpenSql { sql: String, title: String },
}

impl EventEmitter<DashboardEvent> for Dashboard {}

type Outcomes = HashMap<String, (String, Result<Arc<QueryResult>, String>)>;

impl Dashboard {
    pub fn new(id: u64, path: PathBuf, cx: &mut Context<Self>) -> Self {
        let known_stamp = FileStamp::capture(&path);
        let mut this = Self {
            id,
            path,
            spec_error: None,
            stale_reason: None,
            plots: Vec::new(),
            results: HashMap::new(),
            tables: Vec::new(),
            runs: RunQueue::default(),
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
            plot_bounds: HashMap::new(),
            pie_picked: HashMap::new(),
            table_subscriptions: Vec::new(),
            sql_shown: HashSet::new(),
            sql_styles: super::highlight::SqlStyleCache::default(),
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
            plot_prints: HashMap::new(),
        };
        this.load_comments();
        this.watch(cx);
        this.reload(cx);
        this
    }

    pub fn is_running(&self) -> bool {
        self.runs.is_running()
    }

    /// Snapshot of plots and active filter picks for `ducklocal open --state`.
    pub fn summary(&self) -> serde_json::Value {
        use serde_json::json;
        let filters = self.spec.as_ref().map_or_else(Vec::new, |spec| {
            spec.filters
                .iter()
                .map(|filter| {
                    let pick = self.picks.get(&filter.name);
                    json!({
                        "name": filter.name,
                        "plot": filter.plot,
                        "column": filter.column,
                        "picked": pick.is_some(),
                        "value": pick.and_then(|pick| pick.value.clone()),
                    })
                })
                .collect()
        });
        json!({
            "running": self.runs.is_running(),
            "error": self.spec_error,
            "stale": self.stale_reason,
            "plots": self.plots.iter().map(|plot| json!({
                "name": plot.name,
                "type": plot.kind,
                "title": plot.title,
                "query": plot.query,
                "failure": plot.failure,
                "rows": self.results.get(&plot.query).map(|r| r.rows.len()),
                "open_comments": self.comments.open_on(&plot.name),
            })).collect::<Vec<_>>(),
            "filters": filters,
            "comments_file": comments::path_for(&self.path),
        })
    }

    pub fn is_showing_source(&self) -> bool {
        self.showing_source
    }

    pub fn source_editor(&self) -> Option<Entity<EditorState>> {
        self.source_editor.clone()
    }

    pub fn is_dirty(&self, cx: &App) -> bool {
        matches!(
            (&self.source_editor, &self.source),
            (Some(editor), Some(Ok(text))) if editor.read(cx).value().as_str() != text.as_str()
        )
    }

    pub fn toggle_source(&mut self, cx: &mut Context<Self>) {
        self.showing_source = !self.showing_source;
        if self.showing_source && !self.is_dirty(cx) {
            self.read_source();
        }
        cx.notify();
    }

    pub fn save(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let (Some(editor), Some(Ok(_))) = (&self.source_editor, &self.source) else {
            return Ok(());
        };
        let text = editor.read(cx).value().to_string();
        super::write_atomic(&self.path, text.as_bytes()).map_err(|error| {
            trf(
                "dashboard.save_failed",
                &[&self.path.to_string_lossy(), &error.to_string()],
            )
        })?;
        self.source_version += 1;
        self.source = Some(Ok(text));
        self.editor_version = self.source_version;
        self.known_stamp = FileStamp::capture(&self.path);
        self.conflict = false;
        self.runs.clear_pending_external();
        self.reload(cx);
        Ok(())
    }

    fn watch(&mut self, cx: &mut Context<Self>) {
        let watched = self.path.clone();
        let comments_path = comments::path_for(&self.path);
        self.watcher = Some(cx.spawn(async move |this, cx| {
            let mut stamp = FileStamp::capture(&watched);
            let mut debounce = Debounce::new();
            let mut comments_stamp = FileStamp::capture(&comments_path);
            let mut comments_debounce = Debounce::new();
            loop {
                smol::Timer::after(POLL_INTERVAL).await;
                let next_c = FileStamp::capture(&comments_path);
                let c_changed = next_c != comments_stamp;
                comments_stamp = next_c;
                if comments_debounce.observe(Instant::now(), c_changed)
                    && this
                        .update(cx, |this, cx| {
                            this.load_comments();
                            cx.notify();
                        })
                        .is_err()
                {
                    break;
                }
                let next = FileStamp::capture(&watched);
                let changed = next != stamp;
                stamp = next.clone();
                if debounce.observe(Instant::now(), changed)
                    && this
                        .update(cx, |this, cx| this.external_changed(next, cx))
                        .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn external_changed(&mut self, stamp: FileStamp, cx: &mut Context<Self>) {
        if stamp == self.known_stamp {
            return;
        }
        self.known_stamp = stamp;
        if self.is_dirty(cx) {
            self.conflict = true;
            cx.notify();
            return;
        }
        self.conflict = false;
        self.read_source();
        self.request_reload(true, cx);
    }

    pub fn apply_presence(&mut self, update: &presence::Update, cx: &mut Context<Self>) {
        self.presence.apply(update, Instant::now());
        self.keep_presence_fresh(cx);
        cx.notify();
    }

    pub fn has_presence(&self) -> bool {
        self.presence.is_working()
    }

    fn waiting_threads(&self) -> usize {
        self.comments
            .threads
            .iter()
            .filter(|t| {
                !t.resolved
                    && t.comments
                        .last()
                        .is_some_and(|c| c.author == comments::Author::Agent)
            })
            .count()
    }

    fn keep_presence_fresh(&mut self, cx: &mut Context<Self>) {
        if self.presence_ticking || self.presence.is_empty() {
            return;
        }
        self.presence_ticking = true;
        self._presence_tick = Some(cx.spawn(async move |this, cx| loop {
            smol::Timer::after(PRESENCE_TICK).await;
            let more = this.update(cx, |this, cx| {
                let mut moved = this.presence.tick(Instant::now(), this.waiting_threads());
                if this.presence.has_changes() {
                    let seen = this.plots_in_view();
                    moved |= this.presence.viewed(&seen, PRESENCE_TICK);
                    cx.notify();
                }
                if moved {
                    cx.notify();
                }
                this.presence_ticking = !this.presence.is_empty();
                this.presence_ticking
            });
            if !matches!(more, Ok(true)) {
                break;
            }
        }));
    }

    fn plots_in_view(&self) -> Vec<String> {
        let fresh = self
            .painted
            .get()
            .is_some_and(|at| at.elapsed() < PRESENCE_TICK * 2);
        let Some(view) = (fresh && self.window_active.get() && !self.showing_source)
            .then(|| self.wheel.viewport().get())
            .flatten()
        else {
            return Vec::new();
        };
        self.card_bounds
            .iter()
            .filter(|(name, cell)| {
                self.presence.change(name).is_some()
                    && cell.get().is_some_and(|card| {
                        let shown = card.bottom().min(view.bottom()) - card.top().max(view.top());
                        shown >= card.size.height.min(view.size.height) * 0.95
                    })
            })
            .map(|(name, _)| name.clone())
            .collect()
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

    fn load_comments(&mut self) {
        self.set_comments(comments::load(&self.path));
    }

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

    pub fn plot_title(&self, plot: &str) -> SharedString {
        self.plots
            .iter()
            .find(|p| p.name == plot)
            .map_or_else(|| plot.to_string(), |p| p.title.clone())
            .into()
    }

    pub fn close_comments(&mut self, cx: &mut Context<Self>) {
        self.comment_open = None;
        cx.notify();
    }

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
        let posted = self.set_comments(result.map(|(_, loaded)| loaded));
        cx.notify();
        posted
    }

    pub fn set_resolved(&mut self, id: &str, resolved: bool, cx: &mut Context<Self>) {
        let result = comments::update(&self.path, |c| c.set_resolved(id, resolved));
        self.set_comments(result.map(|(_, loaded)| loaded));
        cx.notify();
    }

    fn read_source(&mut self) {
        self.source_version += 1;
        self.source = Some(std::fs::read_to_string(&self.path).map_err(|error| {
            trf(
                "dashboard.source.unreadable",
                &[&self.path.to_string_lossy(), &error.to_string()],
            )
        }));
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.request_reload(false, cx);
    }

    fn request_reload(&mut self, external: bool, cx: &mut Context<Self>) {
        if let Some(action) = self.runs.request_reload(external) {
            self.dispatch_run(action, cx);
        }
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        if let Some(action) = self.runs.request_refilter() {
            self.dispatch_run(action, cx);
        }
    }

    fn dispatch_run(&mut self, action: RunAction, cx: &mut Context<Self>) {
        match action {
            RunAction::Reload { .. } => {
                if self.showing_source && !self.is_dirty(cx) {
                    self.read_source();
                }
                self.start_run(HashMap::new(), cx);
            }
            RunAction::Refilter => self.start_run(self.outcomes.clone(), cx),
        }
    }

    fn start_run(&mut self, reuse: Outcomes, cx: &mut Context<Self>) {
        cx.notify();
        let path = self.path.clone();
        let picks = self.picks.clone();
        cx.spawn(async move |this, cx| {
            let run = smol::unblock(move || load(&path, &picks, &reuse)).await;
            this.update(cx, |this, cx| {
                let (was_external, next_action) = this.runs.finish();
                match run.spec_error {
                    Some(error) if !this.plots.is_empty() => this.stale_reason = Some(error),
                    spec_error => {
                        this.spec_error = spec_error;
                        this.stale_reason = None;
                        let tables: Vec<_> = run
                            .plots
                            .iter()
                            .map(|plot| {
                                let old = this
                                    .plots
                                    .iter()
                                    .position(|p| p.name == plot.name && p.kind == "table")?;
                                let same = matches!(
                                    (this.results.get(&plot.query), run.results.get(&plot.query)),
                                    (Some(a), Some(b)) if Arc::ptr_eq(a, b)
                                );
                                same.then(|| this.tables.get(old).cloned().flatten())
                                    .flatten()
                            })
                            .collect();
                        this.table_subscriptions.retain(|(id, _)| {
                            tables.iter().flatten().any(|t| t.entity_id() == *id)
                        });
                        this.tables = tables;
                        let titles = this.plot_titles();
                        let mut plots = run.plots;
                        for plot in &mut plots {
                            if let Some(before) = this.plots.iter().find(|p| p.name == plot.name) {
                                keep_series_order(plot, &before.series_names);
                            }
                        }
                        this.plots = plots;
                        this.results = run.results;
                        this.outcomes = run.outcomes;
                        this.spec = run.spec;
                        let prints = run.prints;
                        if was_external {
                            let before = &this.plot_prints;
                            let (mut changed, mut added) = (Vec::new(), Vec::new());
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
                        let live_plots: HashSet<&str> =
                            this.plots.iter().map(|p| p.name.as_str()).collect();
                        this.comment_cards
                            .retain(|n, _| live_plots.contains(n.as_str()));
                        this.plot_bounds
                            .retain(|n, _| live_plots.contains(n.as_str()));
                        this.card_bounds
                            .retain(|n, _| live_plots.contains(n.as_str()));
                        this.pie_picked
                            .retain(|n, _| live_plots.contains(n.as_str()));
                        this.sql_shown.retain(|n| live_plots.contains(n.as_str()));
                        for slot in [&mut this.comment_open, &mut this.maximized] {
                            if slot.as_deref().is_some_and(|n| !live_plots.contains(n)) {
                                *slot = None;
                            }
                        }
                        let live_queries: HashSet<&str> = this
                            .spec
                            .as_ref()
                            .map(|s| s.queries.iter().map(|q| q.name.as_str()).collect())
                            .unwrap_or_default();
                        this.sql_styles.retain(|query| live_queries.contains(query));
                        this.picks.retain(|name, _| {
                            this.spec
                                .as_ref()
                                .is_some_and(|s| s.filters.iter().any(|f| &f.name == name))
                        });
                    }
                }
                if let Some(action) = next_action {
                    this.dispatch_run(action, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn is_pickable(&self, plot: &str) -> bool {
        self.spec
            .as_ref()
            .is_some_and(|spec| spec.filters.iter().any(|f| f.plot == plot))
    }

    fn picked_band(&self, plot: &PreparedPlot) -> Option<SharedString> {
        self.spec
            .as_ref()?
            .filters
            .iter()
            .filter(|f| f.plot == plot.name && f.column.eq_ignore_ascii_case(&plot.label_name))
            .find_map(|f| self.picks.get(&f.name))
            .map(|pick| SharedString::from(pick.value.clone().unwrap_or_else(|| "NULL".into())))
    }

    fn bar_clicked(&mut self, ix: usize, position: Point<Pixels>, cx: &mut Context<Self>) {
        let plot = &self.plots[ix];
        let Some(bounds) = self.plot_bounds.get(&plot.name).and_then(|c| c.get()) else {
            return;
        };
        let local = point(position.x - bounds.origin.x, position.y - bounds.origin.y);
        let Some(band) = GroupedBars::new("dashboard-hit", plot).band_at(local, bounds) else {
            return;
        };
        let Some(result) = self.results.get(&plot.query).cloned() else {
            return;
        };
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
            let Some(col) = result
                .columns
                .iter()
                .position(|c| c.name.eq_ignore_ascii_case(&filter.column))
            else {
                continue;
            };
            let Some(cell) = result.rows.get(row).and_then(|r| r.get(col)) else {
                continue;
            };
            let pick = Pick {
                column: filter.column.clone(),
                value: (cell != "NULL").then(|| cell.clone()),
            };
            if self.picks.get(&filter.name) == Some(&pick) {
                if toggle {
                    self.picks.remove(&filter.name);
                    changed = true;
                }
            } else {
                self.picks.insert(filter.name.clone(), pick);
                changed = true;
            }
        }
        if changed {
            self.refilter(cx);
            cx.notify();
        }
    }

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

    fn render_picks(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.picks.is_empty() {
            return None;
        }
        let spec = self.spec.clone()?;
        let chips: Vec<_> = spec
            .filters
            .iter()
            .filter_map(|filter| Some((filter, self.picks.get(&filter.name)?)))
            .enumerate()
            .map(|(ix, (filter, pick))| {
                let name = filter.name.clone();
                let value = pick.value.as_deref().unwrap_or("NULL");
                Button::new(("dashboard-pick", ix))
                    .outline()
                    .xsmall()
                    .label(format!("{} = {value}", filter.column))
                    .icon(IconName::Close)
                    .tooltip(tr("dashboard.filter.clear"))
                    .on_click(cx.listener(move |this, _, _, cx| this.clear_picks(Some(&name), cx)))
            })
            .collect();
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
                .child(muted_xs(tr("dashboard.filter.label"), cx))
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

    fn render_plot(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let group = SharedString::from(format!("dashboard-plot-{ix}"));
        let name = self.plots[ix].name.clone();
        let shown = self.sql_shown.contains(&name);
        let face = if shown {
            self.render_sql(ix, cx)
        } else {
            self.render_plot_face(ix, window, cx)
        };
        let toggle = Button::new(("dashboard-sql", ix))
            .xsmall()
            .ghost()
            .icon(if shown {
                AssetIcon::ChartNoAxesColumn
            } else {
                AssetIcon::SquareTerminal
            })
            .tooltip(tr(if shown {
                "dashboard.sql.hide_tooltip"
            } else {
                "dashboard.sql.show_tooltip"
            }))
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
            .tooltip(tr(if is_max {
                "dashboard.restore_plot.tooltip"
            } else {
                "dashboard.maximize.tooltip"
            }))
            .on_click(cx.listener({
                let name = name.clone();
                move |this, _, window, cx| this.toggle_maximized(&name, window, cx)
            }));
        let has_sql = self.plots[ix].kind != "text";
        let comments = self.render_comment_button(ix, window, cx);
        let keep_comments =
            self.comments.open_on(&name) > 0 || self.comment_open.as_deref() == Some(name.as_str());
        let radius = cx.theme().radius;
        let bg = cx.theme().background;
        let wrap = |keep: bool, backed: bool| {
            div()
                .when(!keep, |d| {
                    d.opacity(0.).group_hover(group.clone(), |s| s.opacity(1.))
                })
                .when(backed, |d| d.rounded(radius).bg(bg))
        };
        div()
            .size_full()
            .relative()
            .group(group.clone())
            .child(face)
            .child(
                h_flex()
                    .absolute()
                    .top_1p5()
                    .right_2()
                    .gap_0p5()
                    .child(wrap(keep_comments, false).child(comments))
                    .when(has_sql, |this| this.child(wrap(shown, true).child(toggle)))
                    .child(wrap(is_max, true).child(maximize)),
            )
            .into_any_element()
    }

    fn toggle_maximized(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.maximized.as_deref() == Some(name) {
            self.maximized = None;
        } else {
            self.maximized = Some(name.to_string());
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    fn maximized_ix(&self) -> Option<usize> {
        let name = self.maximized.as_deref()?;
        self.plots.iter().position(|plot| plot.name == name)
    }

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
                .map(|v| v.size.width.as_f32() - CARD_PADDING - PAGE_GAP);
            let size = card_value_size(self.plots[ix].card.as_deref().unwrap_or_default(), room);
            self.card_sizes.insert(ix, size);
        }
        let boxed = self.plots[ix].kind != "text";
        div()
            .size_full()
            .p(px(PAGE_GAP))
            .child(
                panel_frame(boxed, PANEL_RADIUS, cx)
                    .child(self.render_plot(ix, window, cx))
                    .children(self.render_plot_presence(ix, cx)),
            )
            .into_any_element()
    }

    fn card_value_size(&self, ix: usize) -> f32 {
        let plot = &self.plots[ix];
        let room = self.wheel.viewport().get().map(|v| {
            v.size.width.as_f32() * plot.width as f32 / model::GRID_COLUMNS as f32 - CARD_PADDING
        });
        card_value_size(plot.card.as_deref().unwrap_or_default(), room)
    }

    fn text_row_height(&self, row: &[usize]) -> f32 {
        let scale = f32::from(crate::ui::scale::design(1.));
        let viewport = self.wheel.viewport().get().map(|v| v.size.width.as_f32());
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

    fn table_row_height(&self, row: &[usize]) -> Option<f32> {
        let longest = row
            .iter()
            .map(|&ix| {
                let plot = &self.plots[ix];
                (plot.kind == "table" && plot.failure.is_none())
                    .then(|| self.results.get(&plot.query))
                    .flatten()
                    .map(|r| r.rows.len() + usize::from(r.truncated))
            })
            .collect::<Option<Vec<_>>>()?
            .into_iter()
            .max()? as f32;
        Some((TABLE_CHROME + longest * TABLE_ROW).min(PLOT_DEFAULT))
    }

    fn comment_card(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<CommentCard> {
        if let Some(card) = self.comment_cards.get(name) {
            return card.clone();
        }
        let dashboard = cx.entity().downgrade();
        let card = cx.new(|cx| CommentCard::new(dashboard, name.to_string(), window, cx));
        self.comment_cards.insert(name.to_string(), card.clone());
        card
    }

    fn render_comment_button(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = self.plots[ix].name.clone();
        let open = self.comments.open_on(&name);
        let is_open = self.comment_open.as_deref() == Some(name.as_str());
        let card = if is_open {
            Some(self.comment_card(&name, window, cx))
        } else {
            self.comment_cards.get(&name).cloned()
        };
        let button = Button::new(("dashboard-comments", ix))
            .xsmall()
            .map(|b| if open > 0 { b.outline() } else { b.ghost() })
            .icon(Icon::new(AssetIcon::MessageSquare))
            .when(open > 0, |b| b.label(open.to_string()))
            .tooltip(tr("dashboard.comments.show_tooltip"));
        Popover::new(("dashboard-comment-card", ix))
            .anchor(Anchor::TopRight)
            .open(is_open)
            .on_open_change(cx.listener(move |this, open: &bool, window, cx| {
                this.comment_open = open.then(|| name.clone());
                if *open {
                    let card = this.comment_card(&name, window, cx);
                    CommentCard::focus(&card, window, cx);
                }
                cx.notify();
            }))
            .trigger(button)
            .content(move |_, _, _| match &card {
                Some(card) => card.clone().into_any_element(),
                None => div().into_any_element(),
            })
            .into_any_element()
    }

    fn render_sql(&mut self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let plot = &self.plots[ix];
        let title = plot.title.clone();
        let query_name = plot.query.clone();
        let sql = self
            .outcomes
            .get(&query_name)
            .map(|(sql, _)| sql.as_str())
            .or_else(|| {
                self.spec
                    .as_ref()?
                    .queries
                    .iter()
                    .find(|q| q.name == query_name)
                    .map(|q| q.sql.as_str())
            })
            .unwrap_or_default()
            .trim()
            .to_string();
        let styles = self
            .sql_styles
            .styles(&query_name, &sql, &cx.theme().highlight_theme);
        let (copied, opened, tab_title) = (sql.clone(), sql.clone(), title.clone());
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
                    ),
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
            let size = self
                .card_sizes
                .get(&ix)
                .copied()
                .unwrap_or_else(|| self.card_value_size(ix));
            return render_card(&self.plots[ix], size, cx);
        }
        if self.plots[ix].kind == "text" {
            return render_text(&self.plots[ix], cx);
        }
        let (title, mut notice, failure, is_table, is_empty) = {
            let plot = &self.plots[ix];
            let is_empty = match plot.kind.as_str() {
                "map" => plot.geo.as_ref().is_none_or(|geo| geo.point_count() == 0),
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
        let drawn = !is_table && failure.is_none() && !is_empty;
        if failure.is_none() && self.is_pickable(&self.plots[ix].name) {
            let hint = tr("dashboard.filter.hint").to_string();
            notice = Some(
                notice
                    .take()
                    .map_or(hint.clone(), |n| crate::i18n::join(&n, &hint)),
            );
        }
        let mut legend = Vec::new();
        let mut pie_body = None;
        let axes = drawn.then(|| {
            let kind = self.plots[ix].kind.clone();
            let series = self.plots[ix].series_names.join(", ");
            let label_name = self.plots[ix].label_name.clone();
            match kind.as_str() {
                "map" => {
                    if let Some(geo) = &self.plots[ix].geo {
                        let (notes, key) = map_notes(geo, cx);
                        notice = match (notice.take(), notes) {
                            (Some(a), Some(b)) => Some(crate::i18n::join(&a, &b)),
                            (a, b) => a.or(b),
                        };
                        legend = key;
                    }
                    label_name
                }
                "pie" => {
                    let (body, key) = self.render_pie(ix, cx);
                    pie_body = Some(body);
                    legend = key;
                    trf("chart.pie.title", &[&series, &label_name])
                }
                _ => {
                    if self.plots[ix].series_names.len() > 1 {
                        legend = self.plots[ix]
                            .series_names
                            .iter()
                            .enumerate()
                            .map(|(s, name)| {
                                (crate::ui::palette::color(s, cx), name.clone().into())
                            })
                            .collect();
                    }
                    trf("chart.title.by", &[&series, &label_name])
                }
            }
        });
        let keyed_xy = !legend.is_empty() && !matches!(self.plots[ix].kind.as_str(), "pie" | "map");
        let subtitle = match (axes.filter(|_| !keyed_xy), notice) {
            (Some(a), Some(n)) => Some(crate::i18n::join(&a, &n)),
            (a, n) => a.or(n),
        };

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
        } else if self.plots[ix].kind == "bar" && self.is_pickable(&self.plots[ix].name) {
            let picked = self.picked_band(&self.plots[ix]);
            let name = self.plots[ix].name.clone();
            let chart = GroupedBars::new(
                (ElementId::from("dashboard-chart"), name.clone()),
                &self.plots[ix],
            )
            .selected(picked);
            let bounds = self.plot_bounds.entry(name).or_default().clone();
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
                        .child(bounds_probe(bounds))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                this.bar_clicked(ix, event.position, cx)
                            }),
                        ),
                )
                .into_any_element()
        } else if let Some(pie_body) = pie_body {
            pie_body
        } else if self.plots[ix].kind == "pie" {
            self.render_pie(ix, cx).0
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
                        div()
                            .text_base()
                            .font_weight(FontWeight::MEDIUM)
                            .text_ellipsis()
                            .pr_16()
                            .child(title),
                    )
                    .when_some(subtitle, |this, subtitle| {
                        this.child(muted_xs(subtitle, cx).text_ellipsis())
                    })
                    .when(!legend.is_empty(), |this| {
                        let plot = &self.plots[ix];
                        if plot.kind != "pie" {
                            return this.child(legend_row(legend, cx));
                        }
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

    fn render_pie(
        &mut self,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> (AnyElement, Vec<(Hsla, SharedString)>) {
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
        let (chart, legend, total) = pie_parts(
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
            Some(slice) => {
                let pct = if total != 0. && total.is_finite() {
                    slice.amount() / total * 100.
                } else {
                    0.
                };
                (
                    short_text(plot.format, slice.amount()),
                    format!("{} · {pct:.1}%", slice.name()),
                )
            }
            None => (
                short_text(plot.format, total),
                tr("chart.pie.center_total").to_string(),
            ),
        };
        let body = div()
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
                                .inset_0()
                                .items_center()
                                .justify_center()
                                .child(
                                    div()
                                        .text_lg()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(value),
                                )
                                .child(muted_xs(caption, cx)),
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
                        .inset_0(),
                    ),
            )
            .into_any_element();
        (body, legend)
    }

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
                let picked_from = result.clone();
                let sub = cx.subscribe(&table, move |this, table, event: &TableEvent, cx| {
                    if let TableEvent::SelectRow(row) = event {
                        let row = table.read(cx).delegate().source_row(*row);
                        this.pick_row(&plot, &picked_from, row, false, cx);
                    }
                });
                self.table_subscriptions.push((table.entity_id(), sub));
            }
            let sub = cx.observe(&table, |_, table, cx| {
                table.update(cx, |table, cx| {
                    let (Some(before), Some(selected)) =
                        (table.delegate_mut().resorted.take(), table.selected_row())
                    else {
                        return;
                    };
                    let row = before.get(selected).copied().unwrap_or(selected);
                    if let Some(shown) = table.delegate().order.iter().position(|&r| r == row) {
                        table.set_selected_row(shown, cx);
                    }
                });
            });
            self.table_subscriptions.push((table.entity_id(), sub));
            self.tables[ix] = Some(table);
        }
        let table = self.tables[ix].clone().expect("built just above");
        let rows = table
            .read(cx)
            .vertical_scroll_handle
            .0
            .borrow()
            .base_handle
            .clone();
        let overflows = rows.max_offset().y > px(0.);
        let wheel = self.wheel.clone();
        let bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::default();
        v_flex()
            .size_full()
            .when(result.truncated, |this| {
                this.child(
                    Alert::warning(
                        ("dashboard-truncated", ix),
                        trf("results.truncated", &[&result.rows.len().to_string()]),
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
                    .on_scroll({
                        let bounds = bounds.clone();
                        move |event, window, cx| {
                            if wheel.table_scrolled(ix, &rows, bounds.get(), event, window) {
                                cx.stop_propagation();
                            }
                        }
                    })
                    .child(
                        DataTable::new(&table)
                            .small()
                            .stripe(overflows)
                            .scrollbar_visible(true, false),
                    )
                    .child(crate::ui::results::horizontal_scrollbar(&table, cx))
                    .child(bounds_probe(bounds)),
            )
            .into_any_element()
    }

    fn render_source(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let body = match &self.source {
            Some(Ok(_)) => {
                if self.source_editor.is_none() {
                    self.source_editor = Some(cx.new(|cx| {
                        let mut state = EditorState::new(window, cx)
                            .language(crate::spec::highlight::LANGUAGE)
                            .line_number(true)
                            .tab_size(TabSize {
                                tab_size: 2,
                                hard_tabs: false,
                            });
                        state.lsp_mut().completion_provider = Some(Rc::new(SpecCompletionProvider));
                        state.set_highlighter_factory(crate::spec::highlight::factory(), cx);
                        state
                    }));
                }
                let editor = self.source_editor.clone().expect("built just above");
                if self.editor_version != self.source_version {
                    let Some(Ok(text)) = &self.source else {
                        unreachable!("matched above");
                    };
                    if editor.read(cx).value().as_str() != text.as_str() {
                        let text = text.clone();
                        editor.update(cx, |state, cx| state.set_value(text, window, cx));
                    }
                    self.editor_version = self.source_version;
                }
                div()
                    .size_full()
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
            None => loading_state(tr("results.running"), cx),
        };
        v_flex().size_full().child(body).into_any_element()
    }

    fn render_plot_presence(&self, ix: usize, cx: &App) -> Option<AnyElement> {
        let name = &self.plots[ix].name;
        let color = crate::ui::palette::presence(cx);
        let ring = div()
            .absolute()
            .inset_0()
            .rounded(px(PANEL_RADIUS))
            .border_2()
            .border_color(color);
        if self.presence.change(name).is_some() {
            return Some(ring.bg(color.opacity(0.05)).into_any_element());
        }
        self.presence.editing(name)?;
        Some(
            ring.with_animation(
                SharedString::from(format!("presence-ring-{}-{name}", self.id)),
                pulse(true),
                |ring, delta| ring.opacity(delta),
            )
            .into_any_element(),
        )
    }

    fn render_presence_tag(&self, ix: usize, cx: &App) -> Option<AnyElement> {
        let name = &self.plots[ix].name;
        let (text, ongoing) = match self.presence.change(name) {
            Some(mark) => {
                let key = match mark.change {
                    presence::Change::Changed => "presence.changed",
                    presence::Change::Added => "presence.added",
                };
                (trf(key, &[&mark.agent]), false)
            }
            None => (
                trf("presence.editing", &[self.presence.editing(name)?]),
                true,
            ),
        };
        Some(
            presence_tag(crate::ui::palette::presence(cx))
                .absolute()
                .top(px(-PRESENCE_TAG_RISE))
                .left(px(PAGE_GAP / 2. + 10.))
                .child(presence_dot(
                    format!("presence-dot-{}-{name}-{ongoing}", self.id).into(),
                    gpui_kit::white(),
                    false,
                    ongoing,
                ))
                .child(text)
                .into_any_element(),
        )
    }

    fn record_card_bounds(&mut self, ix: usize) -> Option<AnyElement> {
        let name = &self.plots[ix].name;
        self.presence.change(name)?;
        Some(bounds_probe(
            self.card_bounds.entry(name.clone()).or_default().clone(),
        ))
    }

    fn render_adding(&self, cx: &App) -> Option<AnyElement> {
        let names: Vec<String> = self.plots.iter().map(|p| p.name.clone()).collect();
        let adding = self.presence.adding(&names);
        if adding.is_empty() {
            return None;
        }
        let color = crate::ui::palette::presence(cx);
        Some(
            v_flex()
                .gap(px(PAGE_GAP))
                .px(px(PAGE_GAP))
                .pb(px(PAGE_GAP))
                .children(adding.into_iter().map(|(plot, agent)| {
                    h_flex()
                        .h(px(ADDING_HEIGHT))
                        .justify_center()
                        .items_center()
                        .gap_1p5()
                        .rounded(px(PANEL_RADIUS))
                        .border_2()
                        .border_color(color.opacity(0.6))
                        .bg(color.opacity(0.04))
                        .text_sm()
                        .text_color(color)
                        .child(presence_dot(
                            format!("presence-adding-{}-{plot}", self.id).into(),
                            color,
                            true,
                            true,
                        ))
                        .child(trf("presence.adding", &[&agent, &plot]))
                }))
                .into_any_element(),
        )
    }

    fn render_removed(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let removed = self.presence.removed();
        if removed.is_empty() {
            return None;
        }
        let mut lines: Vec<String> = Vec::new();
        for agent in removed.iter().map(|r| r.agent.as_str()) {
            if lines.iter().any(|line| line.starts_with(agent)) {
                continue;
            }
            let titles: Vec<String> = removed
                .iter()
                .filter(|r| r.agent == agent)
                .map(|r| format!("\u{201c}{}\u{201d}", r.title))
                .collect();
            lines.push(trf(
                "presence.removed",
                &[agent, &titles.join(tr("presence.list_separator"))],
            ));
        }
        Some(
            h_flex()
                .flex_none()
                .gap_2()
                .px_3()
                .py_1p5()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(crate::ui::palette::presence(cx).opacity(0.06))
                .text_sm()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .children(lines.into_iter().map(|line| div().child(line))),
                )
                .child(
                    Button::new(("dashboard-removed-dismiss", self.id as usize))
                        .xsmall()
                        .ghost()
                        .label(tr("presence.dismiss"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.presence.dismiss_removed();
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_presence_names(&self, cx: &App) -> Option<AnyElement> {
        let sessions = self.presence.sessions();
        if sessions.is_empty() {
            return None;
        }
        let failing =
            self.spec_error.is_some() || self.plots.iter().any(|plot| plot.failure.is_some());
        let waiting = self.waiting_threads();
        let titles = self.plot_titles();
        let last = sessions.len() - 1;
        let pills = sessions.iter().enumerate().map(|(ix, session)| {
            let working = session.is_working();
            let (color, state) = if failing {
                (cx.theme().danger, tr("presence.has_errors"))
            } else if working {
                (crate::ui::palette::presence(cx), tr("presence.working"))
            } else {
                (cx.theme().success, tr("presence.done"))
            };
            let lines: Vec<(String, String)> = session
                .log
                .iter()
                .map(|e| (e.at.format("%H:%M").to_string(), log_line(&e.did, &titles)))
                .collect();
            let header = trf("presence.session", &[&session.agent]);
            let shows_waiting = ix == last && waiting > 0;
            let trigger = Button::new(SharedString::from(format!(
                "presence-name-{}-{}",
                self.id, session.agent
            )))
            .xsmall()
            .outline()
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(crate::ui::agent_avatar::agent_avatar(
                        &session.agent,
                        px(16.),
                        cx,
                    ))
                    .child(session.agent.clone())
                    .child(presence_dot(
                        format!("presence-name-dot-{}-{}-{working}", self.id, session.agent).into(),
                        color,
                        true,
                        working && !failing,
                    )),
            );
            let popover = Popover::new(SharedString::from(format!(
                "presence-log-{}-{}",
                self.id, session.agent
            )))
            .anchor(Anchor::TopRight)
            .trigger(trigger)
            .content(move |_, _, cx| {
                v_flex()
                    .w(px(280.))
                    .gap_1()
                    .text_sm()
                    .child(
                        h_flex()
                            .justify_between()
                            .font_weight(FontWeight::MEDIUM)
                            .child(header.clone())
                            .child(div().text_color(color).child(state)),
                    )
                    .children(lines.iter().map(|(at, text)| {
                        h_flex()
                            .gap_2()
                            .items_start()
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(40.))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(at.clone()),
                            )
                            .child(div().min_w_0().child(text.clone()))
                    }))
                    .when(shows_waiting, |this| {
                        this.child(
                            div()
                                .pt_1()
                                .text_color(cx.theme().muted_foreground)
                                .child(trf("presence.waiting", &[&waiting.to_string()])),
                        )
                    })
            });
            div().relative().child(popover).when(shows_waiting, |this| {
                this.child(
                    div()
                        .absolute()
                        .top(px(-5.))
                        .right(px(-5.))
                        .min_w(px(15.))
                        .h(px(15.))
                        .px(px(3.))
                        .rounded_full()
                        .bg(crate::ui::palette::presence(cx))
                        .text_color(gpui_kit::white())
                        .text_size(px(10.))
                        .font_weight(FontWeight::BOLD)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(waiting.to_string()),
                )
            })
        });
        Some(
            h_flex()
                .absolute()
                .top_2()
                .right_3()
                .gap_2()
                .children(pills)
                .into_any_element(),
        )
    }

    fn render_conflict_warning(&self, cx: &App) -> Option<Div> {
        self.conflict.then(|| {
            banner(
                cx.theme().warning.alpha(0.12),
                tr("dashboard.conflict"),
                tr("dashboard.conflict.hint"),
                cx,
            )
        })
    }

    fn render_stale_warning(&self, cx: &App) -> Option<Div> {
        self.stale_reason.clone().map(|reason| {
            banner(
                cx.theme().danger.alpha(0.12),
                tr("dashboard.not_updated"),
                reason,
                cx,
            )
        })
    }
}

impl Render for Dashboard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.window_active.set(window.is_window_active());
        let body = if self.showing_source {
            self.render_source(window, cx)
        } else if let Some(error) = self.spec_error.clone() {
            centered_notice(
                IconName::CircleX,
                cx.theme().danger,
                tr("dashboard.spec_failed"),
                Some((error.into(), cx.theme().danger)),
                false,
                cx,
            )
        } else if let Some(ix) = self.maximized_ix() {
            self.render_maximized(ix, window, cx)
        } else if self.plots.is_empty() {
            if self.runs.is_running() {
                loading_state(tr("results.running"), cx)
            } else {
                centered_notice(
                    AssetIcon::ChartNoAxesColumn,
                    cx.theme().muted_foreground.alpha(0.5),
                    tr("dashboard.empty"),
                    None,
                    true,
                    cx,
                )
            }
        } else {
            let rows = grid_rows(self.plots.iter().map(|plot| plot.width));
            self.card_sizes.clear();
            for row in &rows {
                let cards: Vec<usize> = row
                    .iter()
                    .copied()
                    .filter(|&ix| self.plots[ix].kind == "card")
                    .collect();
                let size = cards
                    .iter()
                    .map(|&ix| self.card_value_size(ix))
                    .fold(CARD_VALUE_MAX, f32::min);
                self.card_sizes
                    .extend(cards.into_iter().map(|ix| (ix, size)));
            }
            let mut stack = 0.;
            let panels: Vec<_> = rows
                .iter()
                .map(|row| {
                    let all = |kind: &str| row.iter().all(|&ix| self.plots[ix].kind == kind);
                    let cards = row
                        .iter()
                        .all(|&ix| matches!(self.plots[ix].kind.as_str(), "card" | "text"));
                    let (default, min, max) = if all("text") {
                        (self.text_row_height(row), TEXT_MIN, CARD_MAX)
                    } else if cards {
                        let noted = row.iter().any(|&ix| {
                            self.plots[ix].note.is_some() || self.plots[ix].delta.is_some()
                        });
                        (
                            if noted { CARD_NOTED } else { CARD_DEFAULT },
                            CARD_MIN,
                            CARD_MAX,
                        )
                    } else if let Some(height) = self.table_row_height(row) {
                        (height, TABLE_MIN.min(height), PLOT_MAX)
                    } else {
                        (PLOT_DEFAULT, PLOT_MIN, PLOT_MAX)
                    };
                    stack += default + PAGE_GAP;
                    let text_row = all("text");
                    let cells: Vec<_> = row
                        .iter()
                        .map(|&ix| {
                            let share = self.plots[ix].width as f32 / model::GRID_COLUMNS as f32;
                            let boxed = self.plots[ix].kind != "text";
                            div()
                                .h_full()
                                .w(relative(share))
                                .min_w_0()
                                .relative()
                                .px(px(PAGE_GAP / 2.))
                                .child(
                                    panel_frame(boxed, PANEL_RADIUS, cx)
                                        .child(self.render_plot(ix, window, cx))
                                        .children(self.render_plot_presence(ix, cx))
                                        .children(self.record_card_bounds(ix)),
                                )
                                .children(self.render_presence_tag(ix, cx))
                        })
                        .collect();
                    resizable_panel()
                        .size(px(default + PAGE_GAP))
                        .size_range(px(min + PAGE_GAP)..px(max + PAGE_GAP))
                        .child(
                            h_flex()
                                .size_full()
                                .px(px(PAGE_GAP / 2.))
                                .py(px(PAGE_GAP / 2.))
                                .when(text_row, |this| this.pb_0())
                                .children(cells),
                        )
                })
                .collect();
            let wheel = self.wheel.clone();
            let viewport = self.wheel.viewport();
            let painted = self.painted.clone();
            div()
                .size_full()
                .relative()
                .child(
                    div()
                        .id(format!("dashboard-scroll-{}", self.id))
                        .size_full()
                        .on_scroll(move |event, window, _| wheel.stack_scrolled(event, window))
                        .overflow_y_scrollbar()
                        .child(
                            v_flex()
                                .w_full()
                                .child(
                                    div().w_full().h(px(stack)).child(
                                        v_resizable(format!("dashboard-{}", self.id))
                                            .with_handle_appearance({
                                                let shown = resize_handle_appearance();
                                                Rc::new(
                                                    move |h: &ResizeHandleContext,
                                                          window: &mut Window,
                                                          cx: &mut App| {
                                                        if h.state() == ResizeHandleState::Idle {
                                                            Some(div().into_any_element())
                                                        } else {
                                                            shown(h, window, cx)
                                                        }
                                                    },
                                                )
                                            })
                                            .children(panels),
                                    ),
                                )
                                .children(self.render_adding(cx)),
                        ),
                )
                .child(
                    canvas(
                        move |b, _, _| viewport.set(Some(b)),
                        move |_, _, _, _| painted.set(Some(Instant::now())),
                    )
                    .absolute()
                    .inset_0(),
                )
                .into_any_element()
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
            .bg(crate::ui::palette::page(cx))
            .text_color(cx.theme().foreground)
            .children(self.render_conflict_warning(cx))
            .children(self.render_stale_warning(cx))
            .when(!self.showing_source, |this| {
                this.children(self.render_removed(cx))
                    .children(self.render_picks(cx))
            })
            .child(body)
            .children(self.render_presence_names(cx))
            .into_any_element()
    }
}

fn plot_prints(spec: &Spec, source: &str) -> HashMap<String, String> {
    let mut starts: Vec<usize> = spec
        .sources
        .iter()
        .map(|b| b.name_span.0)
        .chain(spec.queries.iter().map(|b| b.span.0))
        .chain(spec.plots.iter().map(|b| b.span.0))
        .chain(spec.filters.iter().map(|b| b.span.0))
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
            let sql = spec
                .queries
                .iter()
                .find(|q| q.name == plot.query)
                .map_or("", |q| q.sql.as_str());
            let text = format!("{block}\n{sql}")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            (plot.name.clone(), text)
        })
        .collect()
}

fn presence_tag(color: Hsla) -> Div {
    h_flex()
        .gap_1()
        .items_center()
        .px_1p5()
        .rounded(px(4.))
        .bg(color)
        .text_color(gpui_kit::white())
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
}

fn log_line(did: &presence::Did, titles: &HashMap<String, String>) -> String {
    let named = |plots: &[String]| {
        plots
            .iter()
            .map(|p| format!("\u{201c}{}\u{201d}", titles.get(p).unwrap_or(p)))
            .collect::<Vec<_>>()
            .join(tr("presence.list_separator"))
    };
    match did {
        presence::Did::Read(plots) => trf("presence.log.read", &[&named(plots)]),
        presence::Did::Checked => tr("presence.log.checked").to_string(),
        presence::Did::Replied(plots) => trf("presence.log.replied", &[&named(plots)]),
        presence::Did::Edited {
            changed,
            added,
            removed,
        } => {
            let parts = [
                ("presence.log.changed", *changed),
                ("presence.log.added", *added),
                ("presence.log.removed", *removed),
            ]
            .into_iter()
            .filter(|(_, count)| *count > 0)
            .map(|(key, count)| trf(key, &[&count.to_string()]))
            .collect::<Vec<_>>()
            .join(tr("presence.list_separator"));
            let mut chars = parts.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        }
    }
}

fn presence_dot(id: SharedString, color: Hsla, large: bool, ongoing: bool) -> impl IntoElement {
    div()
        .map(|d| if large { d.size_2() } else { d.size_1p5() })
        .rounded_full()
        .bg(color)
        .with_animation(id, pulse(ongoing), |dot, delta| dot.opacity(delta))
}

fn pulse(ongoing: bool) -> Animation {
    if ongoing {
        Animation::new(std::time::Duration::from_millis(1200))
            .repeat()
            .with_easing(|t| 0.35 + 0.65 * (0.5 - 0.5 * (t * std::f32::consts::TAU).cos()))
    } else {
        Animation::new(std::time::Duration::from_millis(1)).with_easing(|_| 1.)
    }
}

struct Run {
    spec_error: Option<String>,
    spec: Option<Arc<Spec>>,
    prints: HashMap<String, String>,
    plots: Vec<PreparedPlot>,
    results: HashMap<String, Arc<QueryResult>>,
    outcomes: Outcomes,
}

/// Read, parse, validate, run, and prepare a `.dash` file off the UI thread.
fn load(path: &Path, picks: &HashMap<String, Pick>, reuse: &Outcomes) -> Run {
    let display = path.display().to_string();
    let parsed = (|| -> Result<(Spec, String), String> {
        let source = std::fs::read_to_string(path).map_err(|e| format!("{display}: {e}"))?;
        let file =
            model::parse(&source).map_err(|e| format!("{display}:{}: {}", e.line, e.message))?;
        let spec = model::validate(&file).map_err(|diags| {
            diags
                .iter()
                .map(|d| format!("{display}:{}: {}", d.line, d.message))
                .collect::<Vec<_>>()
                .join("\n")
        })?;
        Ok((spec, source))
    })();
    let (spec, prints) = match parsed {
        Ok((spec, source)) => {
            let prints = plot_prints(&spec, &source);
            (spec, prints)
        }
        Err(spec_error) => {
            return Run {
                spec_error: Some(spec_error),
                spec: None,
                prints: HashMap::new(),
                plots: Vec::new(),
                results: HashMap::new(),
                outcomes: HashMap::new(),
            };
        }
    };

    let base = super::source::base_of(path);
    let search_path = super::source::search_path(&base);
    let mut outcomes: Outcomes = HashMap::new();
    for query in &spec.queries {
        let query_picks = picks_for(&spec, query, picks);
        // Validate the post-substitution SQL once (when picks are empty,
        // `filter::apply` equals `filter::neutral`). Re-run `cli::validate_sql`
        // only if `source::expand` actually rewrote the SQL.
        let narrowed = super::filter::apply(&query.sql, &query_picks);
        let sql = super::validate_readonly_sql(&narrowed).and_then(|()| {
            let expanded = super::source::expand(&narrowed, &spec.sources, &base);
            if expanded != narrowed {
                crate::cli::validate_sql(&expanded).map_err(|error| error.message().to_string())?;
            }
            Ok(expanded)
        });
        let entry = match sql {
            Err(error) => (String::new(), Err(error)),
            Ok(sql) => match reuse.get(&query.name) {
                Some((ran, outcome)) if *ran == sql => (sql, outcome.clone()),
                _ => {
                    let outcome = match crate::query::run_searching(search_path.as_deref(), &sql) {
                        Ok(QueryOutcome::Rows(result)) => Ok(Arc::new(result)),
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

    let plots = spec
        .plots
        .iter()
        .map(|plot| prepare(plot, outcomes.get(&plot.query).map(|(_, o)| o)))
        .collect();
    let results = outcomes
        .iter()
        .filter_map(|(name, (_, o))| o.as_ref().ok().map(|r| (name.clone(), r.clone())))
        .collect();

    Run {
        spec_error: None,
        spec: Some(Arc::new(spec)),
        prints,
        plots,
        results,
        outcomes,
    }
}

fn picks_for(
    spec: &Spec,
    query: &model::Query,
    picks: &HashMap<String, Pick>,
) -> HashMap<String, Pick> {
    spec.filters_of(query)
        .into_iter()
        .filter(|filter| {
            spec.plots
                .iter()
                .find(|p| p.name == filter.plot)
                .is_none_or(|p| p.query != query.name)
        })
        .filter_map(|filter| {
            let pick = picks.get(&filter.name)?;
            Some((
                filter.name.clone(),
                Pick {
                    column: filter.column.clone(),
                    value: pick.value.clone(),
                },
            ))
        })
        .collect()
}

fn with_value_axis<T: 'static>(
    chart: AreaChart<T, SharedString, f64>,
    format: Option<NumberFormat>,
) -> AreaChart<T, SharedString, f64> {
    match format {
        Some(format) => chart.y_tick_format(move |v| format.ticks(&[v]).remove(0)),
        None => chart,
    }
}

fn chart_element(plot_ix: usize, plot: &PreparedPlot, cx: &App) -> AnyElement {
    let palette = crate::ui::palette::series(cx);
    let format = plot.format;
    let id = ("dashboard-chart", plot_ix);
    let named_id = || (ElementId::from("dashboard-chart"), plot.name.clone());
    let x_labels = x_label_count(&plot.points);
    let first_name = plot
        .series_names
        .first()
        .cloned()
        .unwrap_or_else(|| plot.title.clone());

    match plot.kind.as_str() {
        "pie" => {
            pie_parts(
                &plot.pie,
                first_name.into(),
                plot.format,
                PieLook::default(),
                named_id(),
                cx,
            )
            .0
        }
        "map" => match &plot.geo {
            Some(geo) => GeoPlot::new(named_id(), geo.clone()).into_any_element(),
            None => empty_chart(cx),
        },
        "bar" => GroupedBars::new(named_id(), plot).into_any_element(),
        "scatter" => SeriesPlot::scatter(named_id(), plot).into_any_element(),
        "area" => {
            let mut chart = with_value_axis(
                AreaChart::new(plot.points.clone())
                    .x(|d: &Arc<PlotPoint>| d.band.clone())
                    .linear()
                    .id(id)
                    .x_tick_count(x_labels)
                    .tooltip_value(move |_: &Arc<PlotPoint>, _: usize, v: f64| {
                        full_text(format, v).into()
                    }),
                format,
            );
            let names: Vec<String> = if plot.series_names.is_empty() {
                vec![first_name]
            } else {
                plot.series_names.clone()
            };
            for (s, series_name) in names.into_iter().enumerate() {
                let color = palette[s % palette.len()];
                chart = chart
                    .y(move |d: &Arc<PlotPoint>| d.values[s])
                    .stroke(color)
                    .fill(linear_gradient(
                        0.,
                        linear_color_stop(color.opacity(0.4), 1.),
                        linear_color_stop(color.opacity(0.05), 0.),
                    ))
                    .name(series_name);
            }
            chart.into_any_element()
        }
        _ => SeriesPlot::lines(named_id(), plot).into_any_element(),
    }
}

fn grid_rows(widths: impl IntoIterator<Item = u8>) -> Vec<Vec<usize>> {
    let mut rows: Vec<Vec<usize>> = Vec::new();
    let mut used = model::GRID_COLUMNS;
    for (ix, width) in widths.into_iter().enumerate() {
        if rows.is_empty() || used.saturating_add(width) > model::GRID_COLUMNS {
            rows.push(Vec::new());
            used = 0;
        }
        used = used.saturating_add(width);
        rows.last_mut().expect("pushed above").push(ix);
    }
    rows
}

fn card_value_size(value: &str, room: Option<f32>) -> f32 {
    use unicode_width::UnicodeWidthStr;
    let Some(room) = room.filter(|r| *r > 0.) else {
        return CARD_VALUE_MAX;
    };
    let ems = value.width().max(1) as f32 * 0.6;
    (room / ems).clamp(CARD_VALUE_MIN, CARD_VALUE_MAX)
}

fn render_card(plot: &PreparedPlot, size: f32, cx: &App) -> AnyElement {
    let value = plot.card.clone().unwrap_or_default();
    let tone = plot
        .tone
        .as_deref()
        .and_then(|name| crate::ui::palette::tone(name, cx));
    v_flex()
        .size_full()
        .px(px(CARD_INSET))
        .py_3()
        .gap_1()
        .justify_center()
        .overflow_hidden()
        .when_some(tone, |this, (rule, _)| {
            this.border_t_3()
                .border_color(rule)
                .rounded_t(px(PANEL_RADIUS - 1.))
        })
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .text_ellipsis()
                .child(plot.title.clone()),
        )
        .child(
            div()
                .text_size(px(size))
                .line_height(px(size * 1.25))
                .font_weight(FontWeight::NORMAL)
                .whitespace_nowrap()
                .text_ellipsis()
                .when_some(tone, |this, (_, ink)| this.text_color(ink))
                .child(value),
        )
        .when(plot.delta.is_some() || plot.note.is_some(), |this| {
            let muted = cx.theme().muted_foreground;
            let delta = plot.delta.clone().map(|delta| {
                let color = match delta.mood {
                    Mood::Good => crate::ui::palette::tone("good", cx).map(|(_, ink)| ink),
                    Mood::Bad => crate::ui::palette::tone("critical", cx).map(|(_, ink)| ink),
                    Mood::Flat => None,
                };
                div()
                    .flex_none()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color.unwrap_or(muted))
                    .child(delta.text)
            });
            this.child(
                h_flex()
                    .gap_2()
                    .min_w_0()
                    .text_xs()
                    .children(delta)
                    .when_some(plot.note.clone(), |this, note| {
                        this.child(
                            div()
                                .min_w_0()
                                .text_color(muted)
                                .text_ellipsis()
                                .child(note),
                        )
                    }),
            )
        })
        .when_some(plot.notice.clone(), |this, notice| {
            this.child(muted_xs(notice, cx).text_ellipsis())
        })
        .into_any_element()
}

fn render_text(plot: &PreparedPlot, cx: &App) -> AnyElement {
    v_flex()
        .size_full()
        .px(px(CARD_INSET + 1.))
        .py_3()
        .gap_1()
        .justify_center()
        .overflow_hidden()
        .when(!plot.title.is_empty(), |this| {
            this.child(
                div()
                    .text_2xl()
                    .font_weight(FontWeight::MEDIUM)
                    .text_ellipsis()
                    .child(plot.title.clone()),
            )
        })
        .when_some(plot.text.clone(), |this, text| {
            this.child(
                div()
                    .text_base()
                    .text_color(cx.theme().muted_foreground)
                    .child(text),
            )
        })
        .into_any_element()
}

fn empty_chart(cx: &App) -> AnyElement {
    centered_notice(
        IconName::ChartPie,
        cx.theme().muted_foreground.alpha(0.5),
        tr("chart.empty.no_rows"),
        None,
        false,
        cx,
    )
}

fn cell_paddings() -> Edges<Pixels> {
    Edges {
        top: px(2.),
        bottom: px(2.),
        left: px(10.),
        right: px(10.),
    }
}

struct SpecTableDelegate {
    columns: Vec<Column>,
    result: Arc<QueryResult>,
    order: Vec<usize>,
    resorted: Option<Vec<usize>>,
    menu_col: Option<usize>,
}

impl SpecTableDelegate {
    fn new(result: Arc<QueryResult>) -> Self {
        let columns = result
            .columns
            .iter()
            .enumerate()
            .map(|(ix, column)| {
                let width = fit_column_width(&column.name, &result.rows, ix, SORT_ICON_WIDTH);
                let mut spec = Column::new(format!("c{ix}"), column.name.clone())
                    .width(width)
                    .sortable();
                if column.kind == ColumnKind::Numeric {
                    spec = spec.text_right();
                }
                spec.paddings = Some(cell_paddings());
                spec
            })
            .collect();
        let order = (0..result.rows.len()).collect();
        Self {
            columns,
            result,
            order,
            resorted: None,
            menu_col: None,
        }
    }

    fn cell(&self, shown: usize, col: usize) -> &str {
        self.result
            .rows
            .get(self.source_row(shown))
            .and_then(|row| row.get(col))
            .map_or("", String::as_str)
    }

    fn row_text(&self, shown: usize) -> String {
        (0..self.columns.len())
            .map(|col| self.cell(shown, col))
            .collect::<Vec<_>>()
            .join("\t")
    }

    fn column_text(&self, col: usize) -> String {
        (0..self.order.len())
            .map(|shown| self.cell(shown, col))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn source_row(&self, shown: usize) -> usize {
        self.order.get(shown).copied().unwrap_or(shown)
    }
}

impl TableDelegate for SpecTableDelegate {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.result.rows.len()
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
        let order = sorted_rows(&self.result, col_ix, sort);
        self.resorted = Some(std::mem::replace(&mut self.order, order));
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        mut menu: PopupMenu,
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
        let col = self.menu_col.filter(|&col| col < self.columns.len());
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
        h_flex()
            .size_full()
            .when_some(column.paddings, |this, p| this.paddings(p))
            .child(
                Label::new(column.name.clone())
                    .text_align(column.align)
                    .text_sm()
                    .font_family(cx.theme().mono_font_family.clone())
                    .font_weight(FontWeight::BOLD)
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
        let text = self.cell(row_ix, col_ix).to_string();
        let is_null = text == "NULL";
        h_flex()
            .size_full()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |table, _, _, _| table.delegate_mut().menu_col = Some(col_ix)),
            )
            .when_some(column.paddings, |this, p| this.paddings(p))
            .overflow_hidden()
            .child(
                Label::new(text)
                    .text_align(column.align)
                    .text_ellipsis()
                    .font_family(cx.theme().mono_font_family.clone())
                    .when(is_null, |this| this.text_color(cx.theme().muted_foreground))
                    .flex_1()
                    .min_w_0(),
            )
    }
}

struct SpecCompletionProvider;

fn utf16_col_to_char_col(line: &str, utf16: u32) -> usize {
    let mut units = 0u32;
    for (index, ch) in line.chars().enumerate() {
        if units >= utf16 {
            return index;
        }
        units += ch.len_utf16() as u32;
    }
    line.chars().count()
}

fn spec_completions(text: &Rope, offset: usize) -> Vec<CompletionItem> {
    let source = text.to_string();
    let mut safe_offset = offset.min(source.len());
    while safe_offset > 0 && !source.is_char_boundary(safe_offset) {
        safe_offset -= 1;
    }
    let mut start = safe_offset;
    for (ix, ch) in source[..safe_offset]
        .char_indices()
        .rev()
        .take(MAX_PREFIX_SCAN)
    {
        if ch.is_alphanumeric() || ch == '_' {
            start = ix;
        } else {
            break;
        }
    }
    let prefix_lower = source[start..safe_offset].to_lowercase();
    let position = text.offset_to_position(safe_offset);
    let line_text = source
        .split('\n')
        .nth(position.line as usize)
        .unwrap_or("")
        .trim_end_matches('\r');
    let char_col = utf16_col_to_char_col(line_text, position.character);
    let candidates = complete::complete(&source, position.line as usize + 1, char_col + 1);
    let replace_range = lsp_types::Range {
        start: text.offset_to_position(start),
        end: position,
    };
    candidates
        .into_iter()
        .filter(|c| starts_with_ignore_case(&c.label, &prefix_lower))
        .enumerate()
        .map(|(index, c)| {
            let kind = match c.kind {
                CompletionKind::Block => CompletionItemKind::KEYWORD,
                CompletionKind::Attribute => CompletionItemKind::PROPERTY,
                CompletionKind::Value => CompletionItemKind::ENUM_MEMBER,
                CompletionKind::Reference => CompletionItemKind::REFERENCE,
            };
            CompletionItem {
                label: c.label,
                kind: Some(kind),
                detail: c.detail,
                sort_text: Some(format!("{index:02}")),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range: replace_range,
                    new_text: c.insert_text,
                })),
                ..Default::default()
            }
        })
        .collect()
}

impl CompletionProvider for SpecCompletionProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _trigger: CompletionContext,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<anyhow::Result<CompletionResponse>> {
        Task::ready(Ok(CompletionResponse::Array(spec_completions(
            text, offset,
        ))))
    }

    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
        new_text
            .chars()
            .last()
            .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.')
    }
}

#[cfg(test)]
mod tests {
    // Not `use super::*`: that brings `gpui_kit::*`, whose `test` macro
    // shadows the built-in `#[test]`.
    use super::{
        card_value_size, grid_rows, load, sorted_rows, spec_completions, Pick, Rope, Run,
        RunAction, RunQueue, SpecTableDelegate, CARD_VALUE_MAX, CARD_VALUE_MIN,
    };
    use crate::query::{ColumnKind, ColumnMeta, QueryResult};
    use gpui_kit::component::table::ColumnSort;
    use lsp_types::{CompletionTextEdit, Position};
    use std::collections::HashMap;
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
    fn a_pick_narrows_the_queries_that_read_it_and_reuses_the_rest() {
        let _guard = crate::db::connection_guard();
        crate::db::open_memory().unwrap();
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

        let fresh = load(&path, &HashMap::new(), &HashMap::new());
        assert_eq!(fresh.spec_error, None);
        assert_eq!(total(&fresh), "36");

        let mut picks = HashMap::new();
        picks.insert(
            "channel".to_string(),
            Pick {
                column: "channel".into(),
                value: Some("web".into()),
            },
        );
        let narrowed = load(&path, &picks, &fresh.outcomes);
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
        picks.get_mut("channel").unwrap().value = None;
        assert_eq!(total(&load(&path, &picks, &narrowed.outcomes)), "1");

        // A reload reuses nothing: every query runs.
        let reloaded = load(&path, &picks, &HashMap::new());
        assert!(!Arc::ptr_eq(
            &fresh.results["count"],
            &reloaded.results["count"]
        ));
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
            let file = crate::spec::model::parse(source).unwrap();
            let spec = crate::spec::model::validate(&file).unwrap();
            super::plot_prints(&spec, source)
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

    #[test]
    fn malicious_filter_picks_cannot_inject_via_escape_strings_or_nested_comments() {
        let _guard = crate::db::connection_guard();
        crate::db::open_memory().unwrap();
        crate::db::with_connection(|conn| {
            conn.execute_batch("CREATE TABLE victim (id INT); INSERT INTO victim VALUES (42);")?;
            Ok(())
        })
        .unwrap();
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/view-tests")
            .join(format!("sqli-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dash = r#"
query "picker" { sql = "SELECT 'x' AS k, 1 AS v" }
query "escape_attack" {
  sql = <<SQL
SELECT E'\' $f ' AS out
SQL
}
query "comment_attack" {
  sql = <<SQL
SELECT /* /* */ $f */ 1 AS out
SQL
}
plot "picker" { type = "bar" query = query.picker x = k y = v }
plot "a" { type = "card" query = query.escape_attack }
plot "b" { type = "card" query = query.comment_attack }
filter "f" { plot = plot.picker }
"#;
        let path = dir.join("attack.dash");
        std::fs::write(&path, dash).unwrap();

        let mut picks = HashMap::new();
        picks.insert(
            "f".to_string(),
            Pick {
                column: "k".into(),
                value: Some("*/; DROP TABLE victim; SELECT '".into()),
            },
        );
        let run = load(&path, &picks, &HashMap::new());
        assert_eq!(run.spec_error, None);
        // The payloads stay inert literals/comments and `victim` is untouched.
        assert_eq!(run.results["escape_attack"].rows[0][0], "' $f ");
        assert_eq!(run.results["comment_attack"].rows[0][0], "1");
        let count: i64 = crate::db::with_connection(|conn| {
            Ok(conn.query_row("SELECT count(*) FROM victim", [], |row| {
                row.get::<_, i64>(0)
            })?)
        })
        .unwrap();
        assert_eq!(count, 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn spec_completions_handles_offset_zero_cjk_and_utf16_emoji() {
        // Offset 0 on a file starting with an identifier char must not panic,
        // and must produce an empty prefix replace range 0:0..0:0.
        let rope = Rope::from("source \"orders\" { path = \"orders.csv\" }\n");
        let items = spec_completions(&rope, 0);
        assert!(!items.is_empty());
        let Some(CompletionTextEdit::Edit(edit)) = &items[0].text_edit else {
            panic!("expected text edit");
        };
        assert_eq!(edit.range.start, Position::new(0, 0));
        assert_eq!(edit.range.end, Position::new(0, 0));

        // Offset 0 on an unparsed top-level prefix also offers top-level blocks without panicking.
        let bare = Rope::from("plot");
        let bare_items = spec_completions(&bare, 0);
        let bare_labels: Vec<&str> = bare_items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(bare_labels, vec!["query", "plot", "source", "filter"]);

        // CJK identifier prefix scans across UTF-8 character boundaries cleanly.
        let cjk =
            "query \"销售汇总\" { sql = \"SELECT 1\" }\nplot \"p\" {\n  query = query.销售\n}\n";
        let cjk_rope = Rope::from(cjk);
        let cursor = cjk.find("销售\n").unwrap() + "销售".len();
        let cjk_items = spec_completions(&cjk_rope, cursor);
        assert_eq!(cjk_items.len(), 1);
        assert_eq!(cjk_items[0].label, "销售汇总");
        let Some(CompletionTextEdit::Edit(cjk_edit)) = &cjk_items[0].text_edit else {
            panic!("expected text edit");
        };
        assert_eq!(cjk_edit.range.start.character, 16);
        assert_eq!(cjk_edit.range.end.character, 18);

        // Non-BMP emoji before cursor: UTF-16 position (2 units for 📈) must
        // map to the exact 1-char column so the closing `}` right after the
        // cursor is not included in `before` (which would falsely leave the
        // `query` block and offer top-level keywords instead of `sql`).
        let emoji = "query \"📈\" { s = }";
        let emoji_rope = Rope::from(emoji);
        let before_brace = emoji.find('}').unwrap();
        let emoji_items = spec_completions(&emoji_rope, before_brace);
        let emoji_labels: Vec<&str> = emoji_items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(emoji_labels, vec!["sql"]);
    }

    #[test]
    fn run_queue_preserves_pending_reloads_and_scopes_external_reload() {
        let mut q = RunQueue::default();

        // Initial non-external reload starts immediately.
        assert_eq!(
            q.request_reload(false),
            Some(RunAction::Reload { external: false })
        );
        assert!(q.is_running());

        // External edit arrives while the initial run is in flight: must be
        // queued rather than dropped, and must NOT mark the in-flight run external.
        assert_eq!(q.request_reload(true), None);
        let (was_external, next) = q.finish();
        assert!(!was_external, "in-flight run was not external");
        assert_eq!(next, Some(RunAction::Reload { external: true }));
        assert!(q.is_running());

        // A refilter arrives, then a user save arrives while the external reload
        // is in flight: save supersedes pending external flag and subsumes refilter.
        assert_eq!(q.request_refilter(), None);
        q.clear_pending_external();
        assert_eq!(q.request_reload(false), None);

        let (was_external, next) = q.finish();
        assert!(was_external, "second run was the queued external reload");
        assert_eq!(next, Some(RunAction::Reload { external: false }));

        // Finishing the save's reload leaves the queue idle.
        let (was_external, next) = q.finish();
        assert!(!was_external);
        assert_eq!(next, None);
        assert!(!q.is_running());
    }
}
