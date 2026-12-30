//! Center workspace: query tabs and dashboard tabs, the toolbar that belongs
//! to whichever is active, the SQL editor or the dashboard, and the results
//! panel, split vertically by a resizable handle.
//!
//! A tab is either a query — an editor and the results of running it — or a
//! dashboard, a `.dash` spec rendered as a stack of resizable plots. They are
//! peers: the tab strip mixes them, closing one is closing a tab, and
//! renaming works on both. What differs is the region and the toolbar
//! behind the strip, which is why every path that reaches for "the active
//! editor" goes through `as_query` rather than assuming one.

mod documents;
mod live_preview;
mod tabs;
mod toolbar;

pub use self::tabs::{
    destination_menu, DashboardTab, Destination, NotebookTab, TabKind, WorkspaceTab,
};
pub(crate) use self::tabs::{document_hint, duplicate_titles, parent_name};

use std::path::PathBuf;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{
    Editor, InputState, RangeDecorationCollection, TextDecorationCollection,
};
use gpui_kit::component::resizable::{resizable_panel, v_resizable};
use gpui_kit::component::{h_flex, v_flex, ActiveTheme, Icon, IconName, Sizable, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use self::tabs::{editor_target, EditorTarget};
use crate::i18n::tr;
use crate::storage::history::{HistoryEntry, Thread};
use crate::workspace::state::{AppState, CatalogChanged, ConnectionChanged};
use crate::workspace::ui::results::ResultsPanel;
use crate::workspace::ui::{pick_paths, PickerTarget, RunAll, RunQuery, WORKSPACE_KEY_CONTEXT};

/// What the editor opens at: about six lines, which most queries fit. The
/// results have the rest, and the height a tab is dragged to stays.
const EDITOR_PANEL_DEFAULT: f32 = 150.;
const EDITOR_PANEL_MIN: f32 = 80.;
const RESULTS_PANEL_MIN: f32 = 160.;

/// Line length the first-run description wraps at. Wide enough for the
/// sentence to read as one thought, narrow enough that the eye does not have
/// to travel the whole window.
const FIRST_RUN_TEXT_WIDTH: f32 = 400.;

/// One run's delivery target: the SQL as run, where its outcome is shown,
/// and the editor decorations an error is marked with. Captured before the
/// run starts so a late answer still lands in the tab that asked.
pub(super) struct ActiveQuery {
    pub(super) sql: String,
    /// Where `sql` starts in the editor: past zero for a selection, so a
    /// span the error names lands on the text it came from.
    pub(super) offset: usize,
    pub(super) squiggles: TextDecorationCollection,
    pub(super) fill: RangeDecorationCollection,
    pub(super) results: Entity<ResultsPanel>,
    /// The tab, as the history ties its runs together.
    pub(super) thread: Thread,
}

/// How long a run goes before Stop is offered.
const STOP_AFTER: std::time::Duration = std::time::Duration::from_millis(400);

pub struct Workspace {
    pub(super) state: Entity<AppState>,
    pub(super) tabs: Vec<WorkspaceTab>,
    pub(super) active: usize,
    tab_scroll: ScrollHandle,
    revealed_tab: Option<(u64, usize)>,
    pub(super) next_tab_id: u64,
    pub(super) query_save_revision: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub(super) running: bool,
    pub(super) profiling: bool,
    /// Where the query tabs' Run sends SQL, and the targets that can be
    /// picked (`run_target`).
    pub(super) run_targets: crate::workspace::ui::run_target::RunTargets,
    /// Whether the run under way went to a remote target, which the
    /// window's Stop does not reach.
    pub(super) running_remote: bool,
    /// The query tab and its editor selection as the pointer went down on
    /// the toolbar or the results, for the button it lands on: by the click, the press has
    /// moved focus to the button and the editor's selection is not to be
    /// relied on.
    pub(super) toolbar_press: Option<(u64, std::ops::Range<usize>)>,
    /// Set once the user asks for the editor on a connection with no data yet,
    /// which is otherwise the first-run screen's job to keep out of the way.
    pub(super) editor_shown: bool,
    /// The tab whose title is being edited in place (double-click on it),
    /// with the editor standing in for its label.
    pub(super) renaming: Option<(u64, Entity<InputState>)>,
    pub(super) _rename_subscription: Option<Subscription>,
    /// Set once the remembered query tabs are back. Until then nothing is
    /// written, or the welcome tab would overwrite them.
    pub(super) query_tabs_restored: bool,
    /// Set once the remembered dashboards are open again. Until then the
    /// list is not rewritten: each reopening would write a partial list, and
    /// a tab closed before the restore landed would write none.
    pub(super) dashboards_restored: bool,
    /// The same, for the open notebooks.
    pub(super) notebooks_restored: bool,
    /// The window is moving to another workspace, so what is open here is no
    /// longer written down.
    left: bool,
    /// The pending write of the open query tabs; replacing it debounces.
    pub(super) _remember_query_tabs: Option<Task<()>>,
    /// Whether a run has gone on long enough to offer Stop, and the wait
    /// until it has; each run replaces the last one's.
    pub(super) stop_offered: bool,
    /// The first rows of a query as it is typed, when turned on.
    live_preview: live_preview::LivePreview,
    _offer_stop: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            state: state.clone(),
            tabs: Vec::new(),
            active: 0,
            tab_scroll: ScrollHandle::new(),
            revealed_tab: None,
            next_tab_id: 1,
            query_save_revision: Default::default(),
            running: false,
            profiling: false,
            run_targets: if crate::compute::execution::Place::remote_offered() {
                crate::workspace::ui::run_target::RunTargets::load()
            } else {
                Default::default()
            },
            running_remote: false,
            toolbar_press: None,
            editor_shown: false,
            renaming: None,
            _rename_subscription: None,
            query_tabs_restored: false,
            dashboards_restored: false,
            notebooks_restored: false,
            left: false,
            _remember_query_tabs: None,
            stop_offered: false,
            live_preview: live_preview::LivePreview::load(),
            _offer_stop: None,
            _subscriptions: vec![
                cx.subscribe(&state, |this, _, _: &ConnectionChanged, cx| {
                    // A dashboard queries the window's connection, so a switch
                    // of database re-runs it.
                    for tab in &mut this.tabs {
                        if let WorkspaceTab::Dashboard(tab) = tab {
                            tab.stale = false;
                            tab.host.update(cx, |dashboard, cx| dashboard.reload(cx));
                        }
                    }
                    cx.notify()
                }),
                cx.subscribe(&state, |this, _, _: &CatalogChanged, cx| {
                    // A table a dashboard reads may have changed: re-run the
                    // one on screen, and the rest when they are next shown.
                    // Re-running every open dashboard after each DDL would
                    // compete with the user's next query.
                    for tab in &mut this.tabs {
                        if let WorkspaceTab::Dashboard(tab) = tab {
                            tab.stale = true;
                        }
                    }
                    this.refresh_stale_dashboard(cx);
                }),
            ],
        };
        let tab = this.new_tab_editor(window, cx);
        // No "press ⌘↵" comment: the empty results panel under it says so.
        tab.editor.update(cx, |editor, cx| {
            editor.set_value(tr("workspace.welcome_sql"), window, cx);
        });
        this.tabs.push(WorkspaceTab::Query(tab));
        // The last moment of typing, which the debounced write may not have
        // reached yet.
        let on_quit = cx.on_app_quit(|this, cx| {
            let tabs = this.keeps_tabs().then(|| this.query_tabs_state(cx));
            let (revision, ticket) = this.next_query_save();
            async move {
                if let Some(tabs) = tabs {
                    crate::workspace::query_tabs::remember(&tabs, &revision, ticket);
                }
            }
        });
        this._subscriptions.push(on_quit);
        this
    }

    /// Whether startup has put back everything that was open.
    pub(crate) fn is_restored(&self) -> bool {
        self.query_tabs_restored && self.dashboards_restored && self.notebooks_restored
    }

    /// Whether the open query tabs are written down as they change.
    pub(super) fn keeps_tabs(&self) -> bool {
        self.query_tabs_restored && !self.left
    }

    /// The window is about to move to another workspace: write down the last
    /// moment of typing, as quitting does, and nothing after it. By the time
    /// a later write ran, the store would be the other workspace's.
    pub(crate) fn leave(&mut self, cx: &mut Context<Self>) {
        if self.keeps_tabs() {
            let tabs = self.query_tabs_state(cx);
            let (revision, ticket) = self.next_query_save();
            crate::workspace::query_tabs::remember(&tabs, &revision, ticket);
        }
        self._remember_query_tabs = None;
        self.left = true;
    }

    /// The move did not happen.
    pub(crate) fn stay(&mut self) {
        self.left = false;
    }

    /// Offer Stop once the run just started has gone on for `STOP_AFTER`. Most
    /// queries end well before, and a button that appears and vanishes in a
    /// blink reads as something having gone wrong.
    pub(super) fn offer_stop_later(&mut self, cx: &mut Context<Self>) {
        self.stop_offered = false;
        self._offer_stop = Some(cx.spawn(async move |this, cx| {
            smol::Timer::after(STOP_AFTER).await;
            this.update(cx, |this, cx| {
                this.stop_offered = true;
                cx.notify();
            })
            .ok();
        }));
    }

    /// Put the editor up in place of the first-run screen, as its "New query"
    /// button does, with a query tab in front: what the guide's editor and
    /// results steps point at.
    pub fn show_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor_shown = true;
        if self.active_tab().and_then(WorkspaceTab::as_query).is_none() {
            match self.tabs.iter().position(|tab| tab.as_query().is_some()) {
                Some(index) => self.activate(index, window, cx),
                None => self.add_query_tab(window, cx),
            }
        }
        cx.notify();
    }

    /// An agent's command said what it is doing to a dashboard: the tab that
    /// has that spec open shows it. A spec not open here is no one's to show.
    pub fn apply_presence(
        &mut self,
        update: &crate::workspace::spec::presence::Update,
        cx: &mut Context<Self>,
    ) {
        let path = PathBuf::from(&update.path);
        for tab in &self.tabs {
            if let WorkspaceTab::Dashboard(tab) = tab {
                if crate::storage::files::same_file(&tab.path, &path) {
                    tab.host
                        .update(cx, |dashboard, cx| dashboard.apply_presence(update, cx));
                }
            }
        }
        cx.notify();
    }

    pub fn focus_active_editor(&self, window: &mut Window, cx: &mut App) {
        if let Some(editor) = self.tabs.get(self.active).and_then(|tab| tab.editor(cx)) {
            editor.read(cx).focus_handle(cx).focus(window, cx);
        }
    }

    /// Replace the active editor's content with SQL the sidebar made: a
    /// history entry, a table's SELECT, a column, a metric.
    ///
    /// The replacement is one edit in the editor's history, so ⌘Z brings
    /// back what was there: one click must not cost someone the query they
    /// were writing.
    ///
    /// A dashboard's editor holds `.dash` spec rather than SQL, so the SQL goes to the query tab the reader would
    /// expect it in: the last one open, or a new one. Sending it nowhere
    /// would make the action look broken, and sending it to a hidden editor
    /// would be the same thing with extra steps.
    pub fn fill_active_editor(&mut self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        let kinds: Vec<TabKind> = self.tabs.iter().map(WorkspaceTab::kind).collect();
        self.active = match editor_target(&kinds, self.active) {
            EditorTarget::Active => self.active,
            EditorTarget::Switch(index) => index,
            EditorTarget::New => {
                let tab = self.new_tab_editor(window, cx);
                self.tabs.push(WorkspaceTab::Query(tab));
                self.tabs.len() - 1
            }
        };
        if let Some(tab) = self.tabs.get(self.active).and_then(WorkspaceTab::as_query) {
            tab.editor.update(cx, |editor, cx| {
                editor.replace_all(sql, window, cx);
            });
        }
        self.editor_shown = true;
        cx.notify();
        self.focus_active_editor(window, cx);
    }

    /// Go back to a run in the history: to its result, in the tab that ran
    /// it, while that is kept, leaving the editor alone; else to its SQL, in
    /// that tab's editor. A run of a tab since closed, of a notebook, or from
    /// before runs were tied to a tab goes to the active editor.
    pub fn open_history_run(
        &mut self,
        entry: &HistoryEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = entry.thread.as_ref().and_then(|thread| {
            self.tabs.iter().enumerate().find_map(|(ix, tab)| {
                let tab = tab.as_query().filter(|tab| tab.thread == thread.id)?;
                Some((ix, tab.results.clone()))
            })
        });
        if let Some((ix, results)) = tab {
            if ix != self.active {
                self.activate(ix, window, cx);
            }
            let shown = results.update(cx, |results, cx| {
                results.show_history_run(entry.id, window, cx)
            });
            if shown {
                self.editor_shown = true;
                cx.notify();
                return;
            }
        }
        self.fill_active_editor(entry.sql.clone(), window, cx);
    }

    /// Put `sql` in the editor, run it, and show its column overview rather
    /// than its rows.
    /// The active query tab's SQL, as its editor holds it.
    #[cfg(test)]
    pub(crate) fn active_editor_text(&self, cx: &App) -> Option<String> {
        let tab = self.tabs.get(self.active)?.as_query()?;
        Some(tab.editor.read(cx).value().to_string())
    }

    pub fn run_for_overview(&mut self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        self.fill_active_editor(sql, window, cx);
        if let Some(tab) = self.tabs.get(self.active).and_then(WorkspaceTab::as_query) {
            tab.results
                .update(cx, |results, cx| results.expect_overview(cx));
        }
        self.run_active(window, cx);
    }

    /// Every tab as `ducklocal open --state` reports it, and which is in front.
    pub fn snapshot(&self, cx: &App) -> serde_json::Value {
        use serde_json::json;
        let tabs = self
            .tabs
            .iter()
            .enumerate()
            .map(|(ix, tab)| {
                let mut entry = json!({
                    "id": tab.id(),
                    "title": tab.title().to_string(),
                    "active": ix == self.active,
                });
                match tab {
                    WorkspaceTab::Query(tab) => {
                        entry["kind"] = json!("query");
                        entry["sql"] = json!(tab.editor.read(cx).value().to_string());
                        entry["result"] = tab.results.read(cx).summary();
                    }
                    WorkspaceTab::Dashboard(tab) => {
                        let host = tab.host.read(cx);
                        entry["kind"] = json!("dashboard");
                        entry["path"] = json!(tab.path.display().to_string());
                        entry["unsaved"] = json!(host.is_dirty(cx));
                        entry["dashboard"] = host.summary();
                    }
                    WorkspaceTab::Notebook(tab) => {
                        let host = tab.host.read(cx);
                        entry["kind"] = json!("notebook");
                        if let Some(path) = &tab.path {
                            entry["path"] = json!(path.display().to_string());
                        }
                        entry["unsaved"] = json!(host.is_dirty(cx));
                        entry["notebook"] = host.summary(cx);
                    }
                }
                entry
            })
            .collect::<Vec<_>>();
        json!({"active_tab": self.active, "tabs": tabs})
    }

    /// The sidebar's empty semantic models row: the front query tab's
    /// result in its Overview, which offers the model; a note when there is
    /// no result to make one from.
    pub fn offer_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self
            .active_tab()
            .and_then(WorkspaceTab::as_query)
            .map(|tab| tab.results.clone())
            .is_some_and(|results| results.update(cx, |results, cx| results.show_overview(cx)));
        if !shown {
            window.push_notification(tr("workspace.make_model.no_result"), cx);
        }
    }

    pub(super) fn active_tab(&self) -> Option<&WorkspaceTab> {
        self.tabs.get(self.active)
    }

    /// Re-run the active tab's dashboard if the catalog changed since it last
    /// ran (see `DashboardTab::stale`).
    pub(super) fn refresh_stale_dashboard(&mut self, cx: &mut Context<Self>) {
        let active = self.active;
        if let Some(WorkspaceTab::Dashboard(tab)) = self.tabs.get_mut(active) {
            if std::mem::take(&mut tab.stale) {
                tab.host.update(cx, |dashboard, cx| dashboard.reload(cx));
            }
        }
    }

    /// The workspace of the window `window` is: what a dashboard's plot or a
    /// result's chart sends itself to, wherever it is drawn. A test window
    /// whose root is the workspace itself answers too.
    pub fn of_window(window: &Window, cx: &App) -> Option<Entity<Workspace>> {
        let root = window.root::<gpui_kit::base::Root>().flatten()?;
        let view = root.read(cx).view().clone();
        match view.clone().downcast::<Workspace>() {
            Ok(workspace) => Some(workspace),
            Err(_) => view
                .downcast::<crate::workspace::app::DuckLocalApp>()
                .ok()
                .map(|app| app.read(cx).workspace().clone()),
        }
    }

    /// The active query's SQL, with everything a run delivers into: the
    /// results panel the outcome lands in, and the decoration collections an
    /// error is marked with. All of it is captured when the run starts, so a
    /// result that lands after the user switched tabs still goes to the tab
    /// that asked.
    ///
    /// The selection is the one kept at a toolbar press, when a button
    /// asked; a key press reads the editor's own.
    pub(super) fn active_sql(&mut self, scope: Scope, cx: &App) -> Option<ActiveQuery> {
        let press = self.toolbar_press.take();
        let tab = self
            .tabs
            .get(self.active)
            .and_then(WorkspaceTab::as_query)?;
        let editor = tab.editor.read(cx);
        let text = editor.value();
        let selected = match press {
            Some((id, selected)) if id == tab.id => selected,
            _ => editor.selected_range(),
        };
        let range = run_range(&text, selected, scope);
        let sql = text[range.clone()].to_string();
        (!sql.trim().is_empty()).then(|| ActiveQuery {
            sql,
            offset: range.start,
            squiggles: tab.error_squiggles.clone(),
            fill: tab.error_fill.clone(),
            results: tab.results.clone(),
            thread: Thread {
                id: tab.thread.clone(),
                title: tab.title.to_string(),
            },
        })
    }

    fn run_query_action(&mut self, _: &RunQuery, window: &mut Window, cx: &mut Context<Self>) {
        // A key press reads the editor as it is now, not a toolbar press
        // that never became a click.
        self.toolbar_press = None;
        // A notebook runs its selected cell; a cell's own editor handles ⌘↵
        // before it gets here.
        if let Some(notebook) = self.active_tab().and_then(WorkspaceTab::as_notebook) {
            let host = notebook.host.clone();
            host.update(cx, |notebook, cx| notebook.run_selected(window, cx));
            return;
        }
        self.run_at_cursor(window, cx);
    }

    /// ⇧⌘↵: every statement of the tab, or every cell of the notebook.
    fn run_all_action(&mut self, _: &RunAll, window: &mut Window, cx: &mut Context<Self>) {
        self.toolbar_press = None;
        if let Some(notebook) = self.active_tab().and_then(WorkspaceTab::as_notebook) {
            let host = notebook.host.clone();
            host.update(cx, |notebook, cx| notebook.run_all(window, cx));
            return;
        }
        self.run_active(window, cx);
    }

    /// Run the whole of the active query tab.
    pub(crate) fn run_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_scope(Scope::All, window, cx);
    }

    /// Run the selection, or the statement the cursor is in.
    pub(crate) fn run_at_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_scope(Scope::AtCursor, window, cx);
    }

    fn run_scope(&mut self, scope: Scope, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        // The first run on a remote target asks before any SQL leaves.
        if !self.run_targets.may_send() {
            let view = cx.entity().downgrade();
            crate::workspace::ui::run_target::ask_consent(
                &self.run_targets.current,
                move |window, cx| {
                    view.update(cx, |this, cx| {
                        this.run_targets.consent(cx);
                        this.run_scope(scope, window, cx);
                    })
                    .ok();
                },
                window,
                cx,
            );
            return;
        }
        let Some(query) = self.active_sql(scope, cx) else {
            return;
        };
        let place = self.run_targets.current.clone();
        self.live_preview.stop();
        // ⌘↵ on the first-run screen means "I want to write SQL": show the
        // editor the results belong to instead of running behind it.
        self.editor_shown = true;
        self.running = true;
        self.running_remote = !place.is_local();
        self.offer_stop_later(cx);
        // The previous run's mark names a range in SQL that is about to be
        // judged again; stale red is worse than none.
        query.squiggles.clear(cx);
        query.fill.clear(cx);
        query
            .results
            .update(cx, |results, cx| results.set_running(cx));
        cx.notify();

        let sql = query.sql.clone();
        let thread = query.thread.clone();
        let state = self.state.clone();
        cx.spawn_in(window, async move |this, cx| {
            let run_sql = sql.clone();
            let executed = crate::storage::epoch::unblock(move || {
                crate::workspace::ui::run::execute_on(&place, &run_sql, thread)
            })
            .await;

            this.update_in(cx, move |this, window, cx| {
                this.running = false;
                this.running_remote = false;
                if let Some((ix, Err(error))) = executed.primary() {
                    let range = executed.script.steps[ix].piece.range.clone();
                    Self::mark_sql_error(&query, range, error, cx);
                }
                crate::workspace::ui::unsigned_extensions::ask_if_refused(
                    &state, &executed, window, cx,
                );
                let execution = executed.script.execution.clone();
                let history_id = executed.history_id;
                let steps = executed.publish(&state, &sql, cx);
                let placement = crate::workspace::ui::run::placement(&state, &sql, cx);
                query.results.update(cx, |results, cx| {
                    results.set_script(steps, sql.clone(), window, cx);
                    results.set_provenance(Some(execution), placement, cx);
                    results.set_history_id(history_id);
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Underline the span a failed run's error named in the query's editor;
    /// see `run::mark_sql_error`.
    pub(super) fn mark_sql_error(
        query: &ActiveQuery,
        piece: std::ops::Range<usize>,
        error: &anyhow::Error,
        cx: &mut App,
    ) {
        crate::workspace::ui::run::mark_sql_error(
            &query.sql,
            query.offset,
            &query.squiggles,
            &query.fill,
            piece,
            error,
            cx,
        );
    }

    /// Whether the window connection is already running something of ours.
    pub(crate) fn busy(&self) -> bool {
        self.running || self.profiling
    }

    /// Bring query tab `id` forward and run it, for `ducklocal open --run`.
    /// False when that tab is gone or a run is already going.
    pub(crate) fn run_query_tab(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let tab = self
            .tabs
            .iter()
            .position(|tab| matches!(tab, WorkspaceTab::Query(tab) if tab.id == id));
        let Some(ix) = tab.filter(|_| !self.busy()) else {
            return false;
        };
        if ix != self.active {
            self.activate(ix, window, cx);
        }
        self.toolbar_press = None;
        self.run_active(window, cx);
        true
    }

    /// What query tab `id` shows, as the state reports it; `None` once closed.
    pub(crate) fn query_tab_result(&self, id: u64, cx: &App) -> Option<serde_json::Value> {
        self.tabs.iter().find_map(|tab| match tab {
            WorkspaceTab::Query(tab) if tab.id == id => Some(tab.results.read(cx).summary()),
            _ => None,
        })
    }

    /// The tab's own region: a query is an editor over its results, and a
    /// dashboard is the view itself, with nothing split off below it.
    fn render_region(&mut self, cx: &mut Context<Self>) -> AnyElement {
        match self.active_tab() {
            Some(WorkspaceTab::Dashboard(tab)) => div()
                .flex_1()
                .min_h_0()
                .child(tab.host.clone())
                .into_any_element(),
            Some(WorkspaceTab::Notebook(tab)) => div()
                .flex_1()
                .min_h_0()
                .child(tab.host.clone())
                .into_any_element(),
            _ => {
                let query = self.tabs.get(self.active).and_then(WorkspaceTab::as_query);
                let editor = query.map(|tab| tab.editor.clone());
                let results = query.map(|tab| tab.results.clone());
                div()
                    .flex_1()
                    .min_h_0()
                    .child(
                        v_resizable("editor-results")
                            .child(
                                resizable_panel()
                                    .size(crate::workspace::ui::scale::design(EDITOR_PANEL_DEFAULT))
                                    .size_range(px(EDITOR_PANEL_MIN)..Pixels::MAX)
                                    // A taller window is more rows, not more
                                    // empty lines.
                                    .fixed()
                                    .child(div().size_full().when_some(editor, |this, editor| {
                                        crate::workspace::ui::editor_keys::tab_accepts_completion(
                                            this, &editor,
                                        )
                                        .child(Editor::new(&editor).h(relative(1.)).bordered(false))
                                    })),
                            )
                            .child(
                                resizable_panel()
                                    .size_range(px(RESULTS_PANEL_MIN)..Pixels::MAX)
                                    // The line above the results is this
                                    // split's: a notebook puts them in a
                                    // rounded box, which it would cut across.
                                    .child(
                                        div()
                                            .size_full()
                                            // The plan tab is of the statement
                                            // at the cursor.
                                            .capture_any_mouse_down(cx.listener(
                                                |this, _, _, cx| this.note_toolbar_press(cx),
                                            ))
                                            .border_t_1()
                                            .border_color(cx.theme().border)
                                            .children(results),
                                    ),
                            ),
                    )
                    .into_any_element()
            }
        }
    }

    /// The first-run screen stands where the editor would be: only once
    /// startup has landed, only while there is nothing to query, and only
    /// until the user asks for the editor instead. A dashboard tab is
    /// something to look at, so it takes the screen over the invitation.
    fn is_first_run(&self, cx: &App) -> bool {
        let state = self.state.read(cx);
        !self.editor_shown
            && self.tabs.iter().all(|tab| tab.as_query().is_some())
            && state.is_ready()
            && !state.has_data()
    }

    /// What the app opens onto before any data is around: the drop zone. The
    /// window accepts drops anywhere, so this is the invitation rather than the
    /// only target.
    fn render_first_run(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.clone();
        let picker_state = state.clone();

        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .child(
                // Drawn from the bundle the app ships: the wider Lucide
                // catalog names icons whose SVGs are not embedded.
                Icon::new(IconName::FolderOpen)
                    .large()
                    // Deliberately faded: the icon is decoration, not data.
                    .text_color(cx.theme().muted_foreground.alpha(0.5)),
            )
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child(tr("workspace.empty.title")),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .max_w(crate::workspace::ui::scale::design(FIRST_RUN_TEXT_WIDTH))
                    .text_center()
                    .child(tr("workspace.empty.description")),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("first-run-open-files")
                            .primary()
                            .label(tr("workspace.empty.open_files"))
                            .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                pick_paths(
                                    state.clone(),
                                    PickerTarget::Files,
                                    tr("workspace.empty.files_prompt"),
                                    window,
                                    cx,
                                );
                            }),
                    )
                    .child(
                        Button::new("first-run-open-folder")
                            .outline()
                            .label(tr("workspace.empty.open_folder"))
                            .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                pick_paths(
                                    picker_state.clone(),
                                    PickerTarget::Folder,
                                    tr("workspace.empty.folder_prompt"),
                                    window,
                                    cx,
                                );
                            }),
                    )
                    .child(
                        Button::new("first-run-new-query")
                            .ghost()
                            .label(tr("workspace.new_query"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.editor_shown = true;
                                cx.notify();
                                this.focus_active_editor(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr("workspace.empty.cli_hint")),
            )
    }
}

impl Render for Workspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let first_run = self.is_first_run(cx);

        v_flex()
            .id("workspace")
            .size_full()
            .min_w_0()
            .key_context(WORKSPACE_KEY_CONTEXT)
            .on_action(cx.listener(Self::run_query_action))
            .on_action(cx.listener(Self::run_all_action))
            .on_action(cx.listener(Self::save_spec_action))
            .on_action(cx.listener(Self::toggle_live_preview))
            .when(first_run, |this| this.child(self.render_first_run(cx)))
            .when(!first_run, |this| {
                let region = self.render_region(cx);
                this.child(self.render_tab_bar(cx))
                    .child(self.render_toolbar(cx))
                    .child(region)
            })
    }
}

/// How much of the editor a command acts on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scope {
    /// The selection when it holds more than blanks, else the statement the
    /// cursor is in: Run and the plan tab.
    AtCursor,
    /// The whole text: Run all.
    All,
}

/// The part of the editor's `text` that `scope` takes, `selected` being its
/// selection or its cursor.
fn run_range(text: &str, selected: std::ops::Range<usize>, scope: Scope) -> std::ops::Range<usize> {
    if scope == Scope::All {
        return 0..text.len();
    }
    match text.get(selected.clone()) {
        Some(part) if !part.trim().is_empty() => selected,
        _ => crate::compute::script::statement_at(text, selected.end).unwrap_or(0..text.len()),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::test_support::Opened as _;
    // Deliberately not `use super::*`: that pulls in `gpui_kit::*`, whose
    // `test` macro shadows the built-in `#[test]`.
    use super::documents::{sql_file_name, starter_dashboard};
    use super::tabs::{
        active_after_close, default_title_number, document_hint, duplicate_titles, editor_target,
        parent_name, EditorTarget, TabKind,
    };
    use super::{run_range, Scope};

    #[test]
    fn matching_parent_folders_need_a_longer_hint() {
        let paths = [
            "root/a/orders/report.dash",
            "root/b/orders/report.dash",
            "root/c/sales/report.dash",
        ]
        .map(Path::new);
        assert_eq!(
            document_hint(paths[0], paths.into_iter()),
            Some(Path::new("a").join("orders").display().to_string())
        );
        assert_eq!(
            document_hint(paths[2], paths.into_iter()).as_deref(),
            Some("sales")
        );
        assert_eq!(
            document_hint(
                paths[0],
                [Path::new("root/a/orders/other.dash")].into_iter()
            )
            .as_deref(),
            Some("report.dash")
        );
    }

    /// A new dashboard is a spec that checks, whatever its hint says.
    #[test]
    fn a_new_dashboard_starts_as_a_valid_spec() {
        for hint in ["加一个 source", r#"a "quoted" \ hint"#] {
            let text = starter_dashboard(hint);
            let parsed = crate::workspace::spec::model::parse(&text).unwrap();
            let spec = crate::workspace::spec::model::validate(&parsed)
                .unwrap_or_else(|e| panic!("{e:?}\n{text}"));
            assert_eq!(spec.plots.len(), 1);
            assert_eq!(spec.plots[0].text.as_deref(), Some(hint));
        }
    }

    #[test]
    fn a_query_title_becomes_a_file_name() {
        assert_eq!(sql_file_name("Query 1"), "Query 1.sql");
        assert_eq!(sql_file_name("sales: by month?"), "sales_ by month_.sql");
        assert_eq!(sql_file_name("report.SQL"), "report.SQL");
        assert_eq!(sql_file_name("  "), "query.sql");
        assert_eq!(sql_file_name("trailing. "), "trailing.sql");
    }

    #[test]
    fn a_selection_runs_by_itself_and_a_cursor_runs_its_statement() {
        let text = "SELECT 1;\nSELECT 2;\n";
        let at = |selected| run_range(text, selected, Scope::AtCursor);
        assert_eq!(at(10..19), 10..19);
        assert_eq!(&text[at(10..19)], "SELECT 2;");
        // A cursor, or a selection of nothing but blanks, is its statement.
        assert_eq!(&text[at(4..4)], "SELECT 1");
        assert_eq!(&text[at(9..10)], "SELECT 2");
        // A range off the end of the text is at its end.
        assert_eq!(&text[at(5..99)], "SELECT 2");
        // Run all takes the text whatever is selected.
        assert_eq!(run_range(text, 10..19, Scope::All), 0..text.len());
        // Nothing but a comment: there is no statement to pick.
        assert_eq!(run_range("-- hm", 2..2, Scope::AtCursor), 0..5);
    }

    /// A real workspace's state, with a result in its tab, against the
    /// published schema: the contract is what the window sends, not a copy of
    /// it in a test.
    #[gpui_kit::test]
    fn the_state_a_workspace_reports_fits_the_published_schema(cx: &mut gpui_kit::TestAppContext) {
        use crate::compute::query::{ColumnKind, ColumnMeta, QueryOutcome, QueryResult};
        use crate::compute::script::{Piece, PieceKind, Step};
        use crate::workspace::handoff::{contract::schema_violations, publish, ActionLog};
        use gpui_kit::component::{Theme, ThemeMode};
        use gpui_kit::{AppContext, Bounds, Point, WindowBounds, WindowOptions};

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        let (window, workspace) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: Point::default(),
                            size: gpui_kit::size(gpui_kit::px(1024.), gpui_kit::px(640.)),
                        })),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        let state = cx.new(crate::workspace::state::AppState::new);
                        cx.new(|cx| super::Workspace::new(state, window, cx))
                    },
                )
            })
            .opened(cx)
            .expect("open test window");
        cx.update_window(window, |_, window, cx| {
            let sql = "SELECT n FROM t".to_string();
            let tab = workspace.update(cx, |workspace, cx| {
                let tab = workspace.open_query_tab(sql.clone(), None, window, cx);
                let Some(super::WorkspaceTab::Query(query)) = workspace.tabs.last() else {
                    panic!("the tab just opened is a query tab");
                };
                let rows = QueryResult {
                    columns: vec![ColumnMeta {
                        name: "n".into(),
                        kind: ColumnKind::Numeric,
                        duck_type: "INTEGER".into(),
                    }],
                    rows: (0..100).map(|n| vec![n.to_string()]).collect(),
                    elapsed_ms: 1,
                    truncated: true,
                    text_nulls: Default::default(),
                };
                let step = Step {
                    piece: Piece {
                        kind: PieceKind::Sql,
                        range: 0..sql.len(),
                    },
                    outcome: Some(Ok(QueryOutcome::Rows(rows))),
                };
                query.results.update(cx, |results, cx| {
                    results.set_script(vec![step], sql.clone(), window, cx);
                    // As a run hands it over: where it ran comes with it.
                    results.set_provenance(
                        Some(crate::compute::execution::Execution::local()),
                        None,
                        cx,
                    );
                });
                tab
            });
            let read = |cx: &gpui_kit::App| {
                let mut body = workspace.read(cx).snapshot(cx);
                body["database"] = serde_json::json!(":memory:");
                body["attached"] = serde_json::json!([]);
                publish(body, &ActionLog::default())
            };
            let state = read(cx);
            assert_eq!(schema_violations(&state), Vec::<String>::new());

            let tabs = state["tabs"].as_array().unwrap();
            let shown = tabs.iter().find(|t| t["id"] == serde_json::json!(tab));
            let result = &shown.expect("the tab is reported under its id")["result"];
            assert_eq!(result["status"], "rows");
            assert_eq!(result["view"], "table");
            assert_eq!(result["row_count"], 100);
            assert_eq!(result["truncated"], true);
            assert_eq!(result["execution"]["target"], "local");
            assert_eq!(result["execution"]["engine"], "duckdb");
            assert_eq!(
                result["preview"].as_array().unwrap().len(),
                crate::workspace::remote::STATE_PREVIEW_ROWS
            );

            // Nothing changed, so nothing is stale; an edit makes it so.
            assert_eq!(read(cx)["revision"], state["revision"]);
            workspace.update(cx, |workspace, cx| {
                let Some(super::WorkspaceTab::Query(query)) = workspace.tabs.last() else {
                    panic!("the tab just opened is a query tab");
                };
                query
                    .editor
                    .update(cx, |editor, cx| editor.set_value("SELECT 2", window, cx));
            });
            assert_ne!(read(cx)["revision"], state["revision"]);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn restored_dashboard_title_and_extreme_query_titles_survive(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::component::{Theme, ThemeMode};
        use gpui_kit::{AppContext, WindowOptions};

        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        let (window, workspace) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    let state = cx.new(crate::workspace::state::AppState::new);
                    cx.new(|cx| super::Workspace::new(state, window, cx))
                })
            })
            .opened(cx)
            .expect("open test window");
        cx.update_window(window, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                let saved = crate::workspace::query_tabs::QueryTabs {
                    tabs: [u64::MAX - 1, u64::MAX]
                        .into_iter()
                        .map(|n| crate::workspace::query_tabs::QueryTabState {
                            title: crate::i18n::trf(
                                "workspace.tab.default_title",
                                &[&n.to_string()],
                            ),
                            ..Default::default()
                        })
                        .collect(),
                    active: Some(usize::MAX),
                };
                assert!(workspace.restore_query_tabs(saved, window, cx).is_none());
                workspace.open_query_tab("SELECT 1".into(), None, window, cx);
                let ids: std::collections::HashSet<_> =
                    workspace.tabs.iter().map(super::WorkspaceTab::id).collect();
                assert_eq!(ids.len(), workspace.tabs.len());
                let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("examples/orders_dashboard/dashboard.dash");
                workspace.restore_dashboard(path, Some("Monthly totals"), window, cx);
                assert_eq!(
                    workspace.tabs[workspace.active].title().as_ref(),
                    "Monthly totals"
                );
            });
        })
        .unwrap();
        // The restored dashboard's first run is real I/O on a blocking thread
        // (`Dashboard::new` reloads): parking allowed, as the spec board tests
        // do, and the run settled before the test ends, or its wake lands
        // after the test is over and the strict scheduler aborts the process.
        for _ in 0..2000 {
            cx.run_until_parked();
            let running = cx.read(|cx| {
                workspace
                    .read(cx)
                    .tabs
                    .iter()
                    .filter_map(super::WorkspaceTab::as_dashboard)
                    .any(|tab| tab.host.read(cx).is_running())
            });
            if !running {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// What Run sends from a real editor: the selected statement alone, at
    /// its place in the text, and the cursor's once the selection is gone.
    #[gpui_kit::test]
    fn run_takes_the_editor_selection(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::component::{Theme, ThemeMode};
        use gpui_kit::{AppContext, WindowOptions};

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        let (window, workspace) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    let state = cx.new(crate::workspace::state::AppState::new);
                    cx.new(|cx| super::Workspace::new(state, window, cx))
                })
            })
            .opened(cx)
            .expect("open test window");
        cx.update_window(window, |_, window, cx| {
            let text = "SELECT 1 AS first;\nSELECT 2 AS second;";
            workspace.update(cx, |workspace, cx| {
                workspace.open_query_tab(text.to_string(), None, window, cx);
            });
            let editor = |cx: &mut gpui_kit::App| {
                workspace
                    .read(cx)
                    .tabs
                    .last()
                    .and_then(super::WorkspaceTab::as_query)
                    .unwrap()
                    .editor
                    .clone()
            };
            let second = text.find("SELECT 2").unwrap();
            editor(cx).update(cx, |editor, cx| {
                editor.set_selected_range(second..text.len(), cx)
            });
            let active_sql = |cx: &mut gpui_kit::App| {
                workspace.update(cx, |workspace, cx| {
                    workspace.active_sql(Scope::AtCursor, cx).unwrap()
                })
            };
            let query = active_sql(cx);
            assert_eq!(query.sql, "SELECT 2 AS second;");
            assert_eq!(query.offset, second);

            // A button runs what was selected as the pointer went down on
            // the toolbar, whatever the press did to the editor since.
            workspace.update(cx, |workspace, cx| workspace.note_toolbar_press(cx));
            editor(cx).update(cx, |editor, cx| editor.set_selected_range(3..3, cx));
            let query = active_sql(cx);
            assert_eq!(query.sql, "SELECT 2 AS second;");
            assert_eq!(query.offset, second);

            // The press is used once; the next run reads the editor.
            let query = active_sql(cx);
            assert_eq!(query.sql, "SELECT 1 AS first");
            assert_eq!(query.offset, 0);
            let all = workspace.update(cx, |workspace, cx| {
                workspace.active_sql(Scope::All, cx).unwrap()
            });
            assert_eq!(all.sql, text);
        })
        .unwrap();
    }

    /// The keys as pressed in the editor: ⌘↵ runs the cursor's statement and
    /// ⇧⌘↵ the whole script, neither leaving a newline behind.
    #[gpui_kit::test]
    fn the_run_keys_take_a_statement_or_the_script(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::component::{Theme, ThemeMode};
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{AppContext, Focusable, WindowOptions};

        cx.executor().allow_parking();
        let _guard = crate::compute::db::connection_guard();
        crate::compute::db::open_memory().unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        let (window, workspace) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    let state = cx.new(crate::workspace::state::AppState::new);
                    cx.new(|cx| super::Workspace::new(state, window, cx))
                })
            })
            .opened(cx)
            .expect("open test window");
        let text = "SELECT 1 AS first;\nSELECT 2 AS second;";
        let tab = |cx: &gpui_kit::App| {
            let workspace = workspace.read(cx);
            let tab = workspace.tabs[workspace.active].as_query().unwrap();
            (tab.editor.clone(), tab.results.clone())
        };
        cx.update_window(window, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.editor_shown = true;
                workspace.open_query_tab(text.to_string(), None, window, cx);
            });
            let (editor, _) = tab(cx);
            editor.update(cx, |editor, cx| editor.set_selected_range(3..3, cx));
            editor.read(cx).focus_handle(cx).focus(window, cx);
            window.render_frame(cx);
        })
        .unwrap();

        for (keys, column) in [
            ("secondary-enter", "first"),
            ("secondary-shift-enter", "second"),
        ] {
            cx.simulate_keystrokes(window, keys);
            for _ in 0..500 {
                cx.run_until_parked();
                if cx.update(|cx| !workspace.read(cx).busy()) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            cx.update(|cx| {
                let (editor, results) = tab(cx);
                let shown = results.read(cx).summary();
                assert_eq!(shown["columns"][0]["name"], column, "{keys}: {shown}");
                assert_eq!(editor.read(cx).value().as_ref() as &str, text);
            });
        }
    }

    /// A `LOAD` refused for want of a signature asks; Cancel leaves it refused,
    /// and allowing gets the same `LOAD` past the signature.
    #[gpui_kit::test]
    fn an_unsigned_extension_is_asked_about(cx: &mut gpui_kit::TestAppContext) {
        use crate::compute::extensions::{refused_as_unsigned, unsigned_allowed};
        use gpui_kit::component::{Theme, ThemeMode, WindowExt as _};
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{AppContext, TestAppContext, WindowOptions};

        cx.executor().allow_parking();
        let _guard = crate::compute::db::connection_guard();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        crate::storage::history::with_test_history(|| {
            crate::compute::db::open_memory().unwrap();
            let (window, workspace) = cx
                .update(|cx| {
                    gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                        let state = cx.new(crate::workspace::state::AppState::new);
                        cx.new(|cx| super::Workspace::new(state, window, cx))
                    })
                })
                .opened(cx)
                .expect("open test window");
            // Run the active tab and say what it failed with, and whether a
            // dialog is up.
            let run = |cx: &mut TestAppContext| {
                cx.update_window(window, |_, window, cx| {
                    workspace.update(cx, |workspace, cx| workspace.run_active(window, cx));
                })
                .unwrap();
                for _ in 0..500 {
                    cx.run_until_parked();
                    if cx.update(|cx| !workspace.read(cx).busy()) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                cx.update_window(window, |_, window, cx| {
                    window.render_frame(cx);
                    let workspace = workspace.read(cx);
                    let tab = workspace.tabs[workspace.active].as_query().unwrap();
                    let error = tab.results.read(cx).summary()["error"].clone();
                    (
                        error.as_str().unwrap_or_default().to_string(),
                        window.has_active_dialog(cx),
                    )
                })
                .unwrap()
            };
            let click = |cx: &mut TestAppContext, id: &'static str| {
                cx.update_window(window, |_, window, cx| {
                    window.click(id, cx);
                    window.render_frame(cx);
                })
                .unwrap();
                cx.run_until_parked();
            };
            let path = crate::compute::extensions::tests::unsigned_file("asked");
            cx.update_window(window, |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.open_query_tab(format!("LOAD '{path}'"), None, window, cx);
                });
            })
            .unwrap();

            let (error, asked) = run(cx);
            assert!(refused_as_unsigned(&error) && asked, "{error}");
            click(cx, "unsigned-extensions-cancel");
            assert!(!unsigned_allowed());

            let (error, asked) = run(cx);
            assert!(refused_as_unsigned(&error) && asked, "{error}");
            click(cx, "unsigned-extensions-allow");
            for _ in 0..500 {
                cx.run_until_parked();
                if unsigned_allowed() && crate::compute::db::is_connected() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(unsigned_allowed());

            // The file is no extension, which DuckDB now gets to find out.
            let (error, asked) = run(cx);
            assert!(!error.is_empty() && !refused_as_unsigned(&error), "{error}");
            assert!(!asked);
        });
    }

    /// The plan tab plans the statement at the cursor without running it, runs
    /// it only when asked what it costs, and leaves the result alone.
    #[gpui_kit::test]
    fn the_plan_tab_leaves_the_result_alone(cx: &mut gpui_kit::TestAppContext) {
        use crate::i18n::tr;
        use gpui_kit::component::{Theme, ThemeMode};
        use gpui_kit::test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _};
        use gpui_kit::{AppContext, TestAppContext, WindowOptions};

        cx.executor().allow_parking();
        let _guard = crate::compute::db::connection_guard();
        crate::compute::db::open_memory().unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        let (window, workspace) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    let state = cx.new(crate::workspace::state::AppState::new);
                    cx.new(|cx| super::Workspace::new(state, window, cx))
                })
            })
            .opened(cx)
            .expect("open test window");
        let shown = |cx: &mut TestAppContext| {
            cx.update(|cx| {
                let workspace = workspace.read(cx);
                let tab = workspace.tabs[workspace.active].as_query().unwrap();
                tab.results.read(cx).summary()
            })
        };
        let wait = |cx: &mut TestAppContext, status: &str| {
            for _ in 0..500 {
                cx.run_until_parked();
                if shown(cx)["status"] == status {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let shown = shown(cx);
            assert_eq!(shown["status"], status, "{shown}");
            shown
        };
        let click_label = |cx: &mut TestAppContext, label: &str| {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let at = window.find_by_label(label).bounds().center();
                let left = gpui_kit::MouseButton::Left;
                window.pointer_move(at, None, cx);
                window.pointer_down(at, left, cx);
                window.pointer_up(at, left, cx);
                window.render_frame(cx);
            })
            .unwrap();
        };

        cx.update_window(window, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                let sql = "SELECT 1 AS first;\nSELECT 2 AS second;";
                workspace.editor_shown = true;
                workspace.open_query_tab(sql.to_string(), None, window, cx);
                workspace.run_active(window, cx);
            });
        })
        .unwrap();
        assert_eq!(wait(cx, "rows")["columns"][0]["name"], "second");

        cx.update(|cx| {
            let editor = workspace.read(cx).tabs[workspace.read(cx).active]
                .as_query()
                .unwrap()
                .editor
                .clone();
            editor.update(cx, |editor, cx| editor.set_selected_range(3..3, cx));
        });
        click_label(cx, tr("results.tab.plan"));
        let plan = wait(cx, "explain");
        assert_eq!(plan["view"], "plan");
        assert_eq!(plan["sql"], "SELECT 1 AS first");

        click_label(cx, tr("results.plan.measure"));
        assert_eq!(wait(cx, "profile")["sql"], "SELECT 1 AS first");
        // The same statement again: what was measured is still there.
        click_label(cx, tr("results.tab.plan"));
        cx.run_until_parked();
        assert_eq!(shown(cx)["status"], "profile");

        click_label(cx, tr("results.tab.table"));
        let rows = wait(cx, "rows");
        assert_eq!(rows["columns"][0]["name"], "second");
        assert_eq!(rows["view"], "table");

        // Run shows its rows, from the plan tab as from any other.
        click_label(cx, tr("results.tab.plan"));
        cx.update_window(window, |_, window, cx| {
            workspace.update(cx, |workspace, cx| workspace.run_at_cursor(window, cx));
        })
        .unwrap();
        let rows = wait(cx, "rows");
        assert_eq!(rows["columns"][0]["name"], "first");
        assert_eq!(rows["view"], "table");
    }

    /// A result worked on with the pointer, start to end: its numbers added
    /// up, its cells copied as SQL, its rows narrowed to a value and that
    /// made a query of its own, and the result before the last brought back.
    #[gpui_kit::test]
    fn a_result_is_narrowed_into_a_query_and_gone_back_to(cx: &mut gpui_kit::TestAppContext) {
        use crate::i18n::{tr, trf};
        use gpui_kit::component::{Theme, ThemeMode};
        use gpui_kit::test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _};
        use gpui_kit::{AppContext, TestAppContext, WindowOptions};

        cx.executor().allow_parking();
        let _guard = crate::compute::db::connection_guard();
        crate::compute::db::open_memory().unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        crate::storage::history::with_test_history(|| {
            let (window, workspace) = cx
                .update(|cx| {
                    gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                        let state = cx.new(crate::workspace::state::AppState::new);
                        cx.new(|cx| super::Workspace::new(state, window, cx))
                    })
                })
                .opened(cx)
                .expect("open test window");
            let wait = |cx: &mut TestAppContext| {
                for _ in 0..500 {
                    cx.run_until_parked();
                    if cx.update(|cx| !workspace.read(cx).busy()) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                cx.update_window(window, |_, window, cx| window.render_frame(cx))
                    .unwrap();
            };
            let shown = |cx: &mut TestAppContext| {
                cx.update(|cx| {
                    let workspace = workspace.read(cx);
                    let tab = workspace.tabs[workspace.active].as_query().unwrap();
                    tab.results.read(cx).summary()
                })
            };
            let click_label = |cx: &mut TestAppContext, label: &str| {
                cx.update_window(window, |_, window, cx| {
                    window.render_frame(cx);
                    let at = window.find_by_label(label).bounds().center();
                    let left = gpui_kit::MouseButton::Left;
                    window.pointer_move(at, None, cx);
                    window.pointer_down(at, left, cx);
                    window.pointer_up(at, left, cx);
                    window.render_frame(cx);
                })
                .unwrap();
                cx.run_until_parked();
            };
            let cell = |row: u64, col: u64| ("table-cell", (row << 32) | col);

            let sql = "SELECT range AS n, 'k' || range % 2 AS kind FROM range(6)";
            cx.update_window(window, |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.open_query_tab(sql.to_string(), None, window, cx);
                    workspace.run_active(window, cx);
                });
            })
            .unwrap();
            wait(cx);

            // 1 + 2 + 3, and the text beside them is not a number.
            cx.update_window(window, |_, window, cx| {
                window.drag_to(cell(1, 1), cell(3, 2), cx);
                window.render_frame(cx);
                let stats = trf("results.selection.stats", &["6", "2", "1", "3"]);
                let said = window.find("selection-size");
                assert!(said.label().unwrap().ends_with(&stats), "{said:?}");
                window.drag_to(cell(1, 2), cell(3, 2), cx);
                window.right_click(cell(2, 2), cx);
            })
            .unwrap();
            click_label(cx, tr("results.copy.in_list"));
            let copied = cx.update(|cx| cx.read_from_clipboard().unwrap().text().unwrap());
            assert_eq!(copied, "('k1', 'k0')");

            cx.update_window(window, |_, window, cx| {
                window.click(cell(1, 2), cx);
                window.right_click(cell(1, 2), cx);
            })
            .unwrap();
            click_label(cx, &trf("results.filter.only", &["k1"]));
            cx.update_window(window, |_, window, cx| {
                assert!(window.try_find(("filter-condition", 0usize)).is_some());
                // Three rows are left, and no fourth.
                assert!(window.try_find(cell(2, 1)).is_some());
                assert!(window.try_find(cell(3, 1)).is_none());
                window.click("filter-to-query", cx);
            })
            .unwrap();
            wait(cx);
            let asked = shown(cx);
            assert_eq!(asked["row_count"], 3, "{asked}");
            assert!(
                asked["sql"].as_str().unwrap().contains("\"kind\" = 'k1'"),
                "{asked}"
            );

            // The same tab runs another query; the result before it is a
            // menu away, and so is the way back.
            cx.update_window(window, |_, window, cx| {
                assert!(window.try_find("results-runs").is_none());
                workspace.update(cx, |workspace, cx| {
                    workspace.fill_active_editor("SELECT 42 AS answer".into(), window, cx);
                    workspace.run_active(window, cx);
                });
            })
            .unwrap();
            wait(cx);
            assert_eq!(shown(cx)["columns"][0]["name"], "answer");
            cx.update_window(window, |_, window, cx| window.click("results-runs", cx))
                .unwrap();
            let earlier = cx
                .update_window(window, |_, window, cx| {
                    window.render_frame(cx);
                    let rows = trf("results.script.rows", &["3"]);
                    window
                        .elements()
                        .iter()
                        .filter_map(|e| e.label().map(|label| label.to_string()))
                        .find(|label| label.contains("SELECT * FROM") && label.contains(&rows))
                        .expect("the earlier run is in the menu")
                })
                .unwrap();
            click_label(cx, &earlier);
            assert_eq!(shown(cx)["row_count"], 3);
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                assert!(window.try_find("past-run").is_some());
                window.click("past-run-latest", cx);
                window.render_frame(cx);
                assert!(window.try_find("past-run").is_none());
            })
            .unwrap();
            assert_eq!(shown(cx)["columns"][0]["name"], "answer");
        });
    }

    /// A run in the history opens on the result its tab still holds, whatever
    /// tab is in front, and on its SQL once that result is gone. The tab's
    /// line goes on in the tab a relaunch puts back.
    #[gpui_kit::test]
    fn a_run_in_the_history_is_gone_back_to(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::component::{Theme, ThemeMode};
        use gpui_kit::{AppContext, TestAppContext, WindowOptions};

        cx.executor().allow_parking();
        let _guard = crate::compute::db::connection_guard();
        crate::compute::db::open_memory().unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        crate::storage::history::with_test_history(|| {
            let (window, workspace) = cx
                .update(|cx| {
                    gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                        let state = cx.new(crate::workspace::state::AppState::new);
                        cx.new(|cx| super::Workspace::new(state, window, cx))
                    })
                })
                .opened(cx)
                .expect("open test window");
            let run = |cx: &mut TestAppContext| {
                cx.update_window(window, |_, window, cx| {
                    workspace.update(cx, |workspace, cx| workspace.run_active(window, cx));
                })
                .unwrap();
                for _ in 0..500 {
                    cx.run_until_parked();
                    if cx.update(|cx| !workspace.read(cx).busy()) {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                panic!("the run did not finish");
            };
            let open = |cx: &mut TestAppContext, sql: &str, title: &str| {
                cx.update_window(window, |_, window, cx| {
                    workspace.update(cx, |workspace, cx| {
                        workspace.open_query_tab(sql.into(), Some(title.into()), window, cx)
                    })
                })
                .unwrap()
            };
            // The title, SQL and first result column of the tab in front.
            let front = |cx: &mut TestAppContext| {
                cx.update(|cx| {
                    let workspace = workspace.read(cx);
                    let tab = workspace.tabs[workspace.active].as_query().unwrap();
                    let result = tab.results.read(cx).summary();
                    (
                        tab.title.to_string(),
                        tab.editor.read(cx).value().to_string(),
                        result["columns"][0]["name"]
                            .as_str()
                            .unwrap_or("")
                            .to_string(),
                    )
                })
            };
            let go_to = |cx: &mut TestAppContext, sql: &str| {
                let entry = crate::storage::history::recent(10)
                    .unwrap()
                    .into_iter()
                    .find(|entry| entry.sql == sql)
                    .expect("the run is in the history");
                cx.update_window(window, |_, window, cx| {
                    workspace.update(cx, |workspace, cx| {
                        workspace.open_history_run(&entry, window, cx)
                    });
                })
                .unwrap();
                entry
            };
            let is = |title: &str, sql: &str, column: &str| {
                (title.to_string(), sql.to_string(), column.to_string())
            };

            let revenue = open(cx, "SELECT 1 AS first", "Revenue");
            run(cx);
            cx.update_window(window, |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.fill_active_editor("SELECT 2 AS second".into(), window, cx)
                });
            })
            .unwrap();
            run(cx);
            open(cx, "SELECT 3 AS third", "Other");
            run(cx);

            // Kept: the result comes back in its tab, and the text stays.
            let first = go_to(cx, "SELECT 1 AS first");
            assert_eq!(front(cx), is("Revenue", "SELECT 2 AS second", "first"));
            let second = go_to(cx, "SELECT 2 AS second");
            assert_eq!(front(cx), is("Revenue", "SELECT 2 AS second", "second"));
            assert_eq!(first.thread, second.thread, "one tab, one line");
            let third = go_to(cx, "SELECT 3 AS third");
            assert_eq!(front(cx), is("Other", "SELECT 3 AS third", "third"));
            assert_ne!(first.thread, third.thread);

            // A relaunch: the same tabs, none of their results.
            cx.update_window(window, |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    let saved = workspace.query_tabs_state(cx);
                    workspace.tabs.clear();
                    workspace.restore_query_tabs(saved, window, cx);
                    assert!(workspace.query_tab_result(revenue, cx).is_none());
                });
            })
            .unwrap();
            go_to(cx, "SELECT 1 AS first");
            assert_eq!(front(cx), is("Revenue", "SELECT 1 AS first", ""));
            run(cx);
            let again = crate::storage::history::recent(1).unwrap().remove(0);
            assert_eq!(again.thread, first.thread, "the line goes on");
        });
    }

    /// Three tabs with a dashboard in the middle, the arrangement the branch
    /// mistakes would show up in.
    const MIXED: [TabKind; 3] = [TabKind::Query, TabKind::Dashboard, TabKind::Query];

    #[test]
    fn only_titles_carried_twice_are_duplicates() {
        let titles = ["Query 1", "dashboard", "sales", "dashboard", "dashboard"];
        assert_eq!(duplicate_titles(titles), vec!["dashboard"]);
        assert!(duplicate_titles(["Query 1", "Query 2"]).is_empty());
    }

    #[test]
    fn a_document_is_told_apart_by_its_folder() {
        assert_eq!(
            parent_name(Path::new("/x/examples/usage_dashboard/dashboard.dash")).as_deref(),
            Some("usage_dashboard")
        );
        assert_eq!(parent_name(Path::new("/")), None);
    }

    #[test]
    fn only_a_default_title_names_a_tab_number() {
        let default = crate::i18n::trf("workspace.tab.default_title", &["7"]);
        assert_eq!(default_title_number(&default), Some(7));
        assert_eq!(default_title_number("Revenue by month"), None);
        assert_eq!(default_title_number(&format!("{default} copy")), None);
    }

    #[test]
    fn closing_the_active_tab_moves_to_the_one_before_it() {
        // The dashboard in the middle closes: the tab that takes its place is the
        // one that slid into its index.
        assert_eq!(active_after_close(1, 1, 2), 1);
        // The last tab closes: there is nothing after it to move to.
        assert_eq!(active_after_close(2, 2, 2), 1);
        // The only tab left cannot be closed, and the index stays put.
        assert_eq!(active_after_close(0, 0, 1), 0);
        assert_eq!(active_after_close(0, 0, 0), 0);
    }

    #[test]
    fn closing_a_tab_before_the_active_one_keeps_its_place() {
        // A query tab before the active dashboard closes: the dashboard is
        // still the active tab, one index earlier.
        assert_eq!(active_after_close(2, 0, 2), 1);
        assert_eq!(active_after_close(1, 0, 2), 0);
    }

    #[test]
    fn closing_a_tab_after_the_active_one_leaves_the_index_alone() {
        assert_eq!(active_after_close(0, 2, 2), 0);
        assert_eq!(active_after_close(0, 1, 2), 0);
    }

    #[test]
    fn a_dashboard_tab_never_takes_editor_content() {
        // The active tab is the dashboard: the content goes to a query tab,
        // and never into the dashboard's spec editor.
        assert_eq!(editor_target(&MIXED, 1), EditorTarget::Switch(2));
        // With the dashboard last, the query tab before it is the nearest one.
        let active_dashboard_last = [TabKind::Query, TabKind::Query, TabKind::Dashboard];
        assert_eq!(
            editor_target(&active_dashboard_last, 2),
            EditorTarget::Switch(1)
        );
    }

    #[test]
    fn a_query_tab_takes_the_content_where_it_stands() {
        assert_eq!(editor_target(&MIXED, 0), EditorTarget::Active);
        assert_eq!(editor_target(&MIXED, 2), EditorTarget::Active);
    }

    #[test]
    fn with_no_query_tab_open_the_content_needs_a_new_one() {
        let only_dashboards = [TabKind::Dashboard, TabKind::Dashboard];
        assert_eq!(editor_target(&only_dashboards, 0), EditorTarget::New);
        assert_eq!(editor_target(&[], 0), EditorTarget::New);
    }

    /// What "Open in a notebook" does with a dashboard plot's cells: a new
    /// notebook is those cells, not its empty starter plus them; and sent
    /// again, the name the notebook already has takes a suffix, which the
    /// plot drawing it follows.
    #[gpui_kit::test]
    fn cells_sent_to_a_notebook_land_at_its_end_under_free_names(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use crate::workspace::notebook::{Cell, CellKind};
        use gpui_kit::component::{Theme, ThemeMode};
        use gpui_kit::{AppContext, WindowOptions};

        // Sending cells runs the first SQL cell, on a real blocking thread.
        cx.executor().allow_parking();
        let _guard = crate::compute::db::connection_guard();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        let (window, workspace) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    let state = cx.new(crate::workspace::state::AppState::new);
                    cx.new(|cx| super::Workspace::new(state, window, cx))
                })
            })
            .opened(cx)
            .expect("open test window");
        let host = cx
            .update_window(window, |_, window, cx| {
                let found =
                    super::Workspace::of_window(window, cx).expect("the window's workspace");
                assert_eq!(found, workspace);
                let cells = || {
                    vec![
                        Cell {
                            kind: CellKind::Sql,
                            source: "SELECT 1 AS n".into(),
                            name: Some("monthly".into()),
                        },
                        Cell {
                            kind: CellKind::Plot,
                            source: "data = monthly\ntype = \"bar\"\nx = n".into(),
                            name: None,
                        },
                    ]
                };
                workspace.update(cx, |workspace, cx| {
                    workspace.send_to_notebook(super::Destination::New, cells(), window, cx)
                });
                let notebook = |cx: &gpui_kit::App| {
                    let tab = workspace.read(cx).tabs.last().unwrap();
                    tab.as_notebook().expect("a notebook in front").host.clone()
                };
                let doc = notebook(cx).read(cx).document(cx);
                assert_eq!(doc.cells, cells());

                let id = workspace.read(cx).tabs.last().unwrap().id();
                workspace.update(cx, |workspace, cx| {
                    workspace.send_to_notebook(super::Destination::Tab(id), cells(), window, cx)
                });
                let doc = notebook(cx).read(cx).document(cx);
                assert_eq!(doc.cells.len(), 4);
                assert_eq!(doc.cells[2].name.as_deref(), Some("monthly_2"));
                assert!(
                    doc.cells[3].source.starts_with("data = monthly_2\n"),
                    "{}",
                    doc.cells[3].source
                );
                notebook(cx)
            })
            .unwrap();
        // The runs those cells started use the connection this test holds,
        // on threads the executor does not wait for. Left running, one can
        // still be inside DuckDB when the test process exits.
        for _ in 0..500 {
            cx.run_until_parked();
            if !cx.update(|cx| host.read(cx).is_running()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("timed out waiting for the notebook's runs");
    }

    /// Quitting or closing the window asks while a notebook holds edits no
    /// file has: an untitled notebook is not reopened at the next launch.
    #[gpui_kit::test]
    fn leaving_asks_while_a_document_is_unsaved(cx: &mut gpui_kit::TestAppContext) {
        use crate::workspace::notebook::{Cell, CellKind};
        use gpui_kit::component::{Theme, ThemeMode};
        use gpui_kit::{AppContext, WindowOptions};

        cx.executor().allow_parking();
        let _guard = crate::compute::db::connection_guard();
        crate::compute::db::open_memory().unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        let state = cx.update(|cx| cx.new(crate::workspace::state::AppState::new));
        let (window, workspace) = cx
            .update(|cx| {
                let state = state.clone();
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| super::Workspace::new(state, window, cx))
                })
            })
            .opened(cx)
            .expect("open test window");
        let may_close = |cx: &mut gpui_kit::TestAppContext| {
            let state = state.clone();
            cx.update_window(window, |_, window, cx| {
                crate::workspace::ui::save_database::may_close(state, window, cx)
            })
            .unwrap()
        };
        assert!(may_close(cx), "nothing to lose, nothing to ask");

        let host = cx
            .update_window(window, |_, window, cx| {
                let cells = vec![Cell {
                    kind: CellKind::Sql,
                    source: "SELECT 1 AS n".into(),
                    name: None,
                }];
                workspace.update(cx, |workspace, cx| {
                    workspace.send_to_notebook(super::Destination::New, cells, window, cx)
                });
                let unsaved = workspace.read(cx).unsaved_documents(cx);
                assert_eq!(unsaved.len(), 1, "{unsaved:?}");
                let tab = workspace.read(cx).tabs.last().unwrap();
                tab.as_notebook().unwrap().host.clone()
            })
            .unwrap();
        assert!(!may_close(cx), "the notebook's cells are in no file");

        // The run the cell started uses the connection this test holds.
        for _ in 0..500 {
            cx.run_until_parked();
            if !cx.update(|cx| host.read(cx).is_running()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("timed out waiting for the notebook's run");
    }

    #[gpui_kit::test]
    fn new_and_activated_tabs_scroll_into_view(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::component::{Theme, ThemeMode};
        use gpui_kit::{AppContext, WindowOptions};

        let _guard = crate::compute::db::connection_guard();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        let (window, workspace) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    let state = cx.new(crate::workspace::state::AppState::new);
                    cx.new(|cx| super::Workspace::new(state, window, cx))
                })
            })
            .opened(cx)
            .expect("open test window");
        cx.update_window(window, |_, window, cx| {
            let scroll = workspace.update(cx, |workspace, cx| {
                for _ in 0..14 {
                    workspace.add_query_tab(window, cx);
                }
                workspace.tab_scroll.clone()
            });
            window.draw(cx).clear(cx);
            assert!(scroll.max_offset().x > gpui_kit::px(0.));
            assert!(scroll.offset().x < gpui_kit::px(0.));
            workspace.update(cx, |workspace, cx| workspace.activate_tab(0, window, cx));
            window.draw(cx).clear(cx);
            assert_eq!(scroll.offset().x, gpui_kit::px(0.));
        })
        .unwrap();
    }

    /// SQL the sidebar puts in the editor replaces what was typed there, and
    /// one undo brings the typed text back.
    #[gpui_kit::test]
    fn a_sidebar_fill_is_undone_by_one_undo(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::component::{Theme, ThemeMode};
        use gpui_kit::{AppContext, WindowOptions};

        let _guard = crate::compute::db::connection_guard();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        let (window, workspace) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    let state = cx.new(crate::workspace::state::AppState::new);
                    cx.new(|cx| super::Workspace::new(state, window, cx))
                })
            })
            .opened(cx)
            .expect("open test window");
        let text = |cx: &mut gpui_kit::TestAppContext| {
            cx.update(|cx| workspace.read(cx).active_editor_text(cx))
                .unwrap()
        };
        cx.update_window(window, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.fill_active_editor(String::new(), window, cx)
            });
        })
        .unwrap();
        cx.run_until_parked();
        cx.simulate_input(window, "SELECT 'mine'");
        cx.run_until_parked();
        assert_eq!(text(cx), "SELECT 'mine'");

        cx.update_window(window, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.fill_active_editor("SELECT * FROM orders".into(), window, cx)
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(text(cx), "SELECT * FROM orders");

        #[cfg(target_os = "macos")]
        cx.simulate_keystrokes(window, "cmd-z");
        #[cfg(not(target_os = "macos"))]
        cx.simulate_keystrokes(window, "ctrl-z");
        cx.run_until_parked();
        assert_eq!(text(cx), "SELECT 'mine'", "undo brings the typed SQL back");
    }
}
