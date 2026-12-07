//! Center workspace: query and dashboard tabs, active toolbar, editor/dashboard region, and results.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{
    Editor, EditorState, Input, InputEvent, InputState, RangeDecoration, RangeDecorationCollection,
    RangeDecorationStyle, TabSize, TextDecoration, TextDecorationCollection,
};
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::resizable::{resizable_panel, v_resizable};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{
    h_flex, v_flex, ActiveTheme, Disableable, Icon, IconName, Sizable, WindowExt,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::i18n::{tr, trf};
use crate::query::QueryOutcome;
use crate::spec::tabs::OpenDocument;
use crate::spec::view::{Dashboard, DashboardEvent};
use crate::state::{AppState, CatalogChanged, ConnectionChanged, QueryStats};
use crate::ui::completion;
use crate::ui::results::ResultsPanel;
use crate::ui::{pick_paths, PickerTarget, RunQuery, SaveSpec, StopQuery, WORKSPACE_KEY_CONTEXT};

const RESULTS_PANEL_DEFAULT: f32 = 320.;
const RESULTS_PANEL_MIN: f32 = 160.;
const RESULTS_PANEL_MAX: f32 = 640.;
const FIRST_RUN_TEXT_WIDTH: f32 = 400.;

pub struct QueryTab {
    pub id: u64,
    pub title: SharedString,
    pub editor: Entity<EditorState>,
    pub error_squiggles: TextDecorationCollection,
    pub error_fill: RangeDecorationCollection,
    pub results: Entity<ResultsPanel>,
    _subscription: Subscription,
}

pub struct DashboardTab {
    pub id: u64,
    pub title: SharedString,
    pub path: PathBuf,
    pub host: Entity<Dashboard>,
    /// Catalog changed while backgrounded; reloads when next activated.
    pub stale: bool,
    _events: Subscription,
}

pub enum WorkspaceTab {
    Query(QueryTab),
    Dashboard(DashboardTab),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabKind {
    Query,
    Dashboard,
}

impl TabKind {
    pub fn glyph(self) -> AssetIcon {
        match self {
            TabKind::Query => AssetIcon::SquareTerminal,
            TabKind::Dashboard => AssetIcon::ChartNoAxesColumn,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditorTarget {
    Active,
    Switch(usize),
    New,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueryMode {
    Run,
    Explain,
    Profile,
}

#[derive(Clone)]
struct DraggedTab {
    id: u64,
    title: SharedString,
    glyph: AssetIcon,
}

impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap_1p5()
            .items_center()
            .px_3()
            .py_1()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .shadow_md()
            .text_sm()
            .child(Icon::new(self.glyph).small())
            .child(self.title.clone())
    }
}

fn tab_menu(
    view: WeakEntity<Workspace>,
    tab_id: u64,
    index: usize,
    tab_count: usize,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, _, _| {
        let act = |f: fn(&mut Workspace, u64, &mut Window, &mut Context<Workspace>)| {
            let view = view.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                view.update(cx, |this, cx| f(this, tab_id, window, cx)).ok();
            }
        };
        menu.item(
            PopupMenuItem::new(tr("menu.close_tab"))
                .disabled(tab_count < 2)
                .on_click(act(Workspace::close_tab)),
        )
        .item(
            PopupMenuItem::new(tr("workspace.close.others"))
                .disabled(tab_count < 2)
                .on_click(act(|this, id, window, cx| {
                    this.close_tabs_except(id, |_, _| true, window, cx)
                })),
        )
        .item(
            PopupMenuItem::new(tr("workspace.close.to_the_right"))
                .disabled(index + 1 >= tab_count)
                .on_click(act(|this, id, window, cx| {
                    this.close_tabs_except(id, |index, anchor| index > anchor, window, cx)
                })),
        )
    }
}

fn toolbar(cx: &App) -> Div {
    h_flex()
        .w_full()
        .px_3()
        .py_2()
        .gap_2()
        .items_center()
        .border_b_1()
        .border_color(cx.theme().border)
}

fn default_title_number(title: &str) -> Option<u64> {
    let (before, after) = tr("workspace.tab.default_title").split_once("{}")?;
    title
        .strip_prefix(before)?
        .strip_suffix(after)?
        .parse()
        .ok()
}

fn active_after_close(active: usize, closed: usize, remaining: usize) -> usize {
    if remaining == 0 {
        0
    } else if active >= remaining {
        remaining - 1
    } else if active > closed {
        active - 1
    } else {
        active
    }
}

/// Route SQL aimed at "the active editor" to the active query tab, the last query tab, or a new one.
fn editor_target(kinds: &[TabKind], active: usize) -> EditorTarget {
    if kinds.get(active) == Some(&TabKind::Query) {
        return EditorTarget::Active;
    }
    match kinds.iter().rposition(|kind| *kind == TabKind::Query) {
        Some(index) => EditorTarget::Switch(index),
        None => EditorTarget::New,
    }
}

/// Titles appearing more than once, in order of first repetition.
pub(crate) fn duplicate_titles<'a>(titles: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let (mut seen, mut added, mut duplicates) = (HashSet::new(), HashSet::new(), Vec::new());
    for title in titles {
        if !seen.insert(title) && added.insert(title) {
            duplicates.push(title);
        }
    }
    duplicates
}

pub(crate) fn parent_name(path: &Path) -> Option<String> {
    path.parent()?
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
}

impl WorkspaceTab {
    pub fn id(&self) -> u64 {
        match self {
            WorkspaceTab::Query(tab) => tab.id,
            WorkspaceTab::Dashboard(tab) => tab.id,
        }
    }

    pub fn title(&self) -> &SharedString {
        match self {
            WorkspaceTab::Query(tab) => &tab.title,
            WorkspaceTab::Dashboard(tab) => &tab.title,
        }
    }

    fn disambiguator(&self) -> Option<String> {
        self.as_dashboard().and_then(|tab| parent_name(&tab.path))
    }

    pub fn as_query(&self) -> Option<&QueryTab> {
        match self {
            WorkspaceTab::Query(tab) => Some(tab),
            WorkspaceTab::Dashboard(_) => None,
        }
    }

    pub fn kind(&self) -> TabKind {
        match self {
            WorkspaceTab::Query(_) => TabKind::Query,
            WorkspaceTab::Dashboard(_) => TabKind::Dashboard,
        }
    }

    pub fn as_dashboard(&self) -> Option<&DashboardTab> {
        match self {
            WorkspaceTab::Dashboard(tab) => Some(tab),
            WorkspaceTab::Query(_) => None,
        }
    }

    fn is_dirty_dashboard(&self, cx: &App) -> bool {
        self.as_dashboard()
            .is_some_and(|d| d.host.read(cx).is_dirty(cx))
    }

    pub fn editor(&self, cx: &App) -> Option<Entity<EditorState>> {
        match self {
            WorkspaceTab::Query(tab) => Some(tab.editor.clone()),
            WorkspaceTab::Dashboard(tab) => tab.host.read(cx).source_editor(),
        }
    }
}

/// Delivery target captured when a run starts so late answers land in the originating tab.
struct ActiveQuery {
    sql: String,
    squiggles: TextDecorationCollection,
    fill: RangeDecorationCollection,
    results: Entity<ResultsPanel>,
}

pub struct Workspace {
    state: Entity<AppState>,
    tabs: Vec<WorkspaceTab>,
    active: usize,
    next_tab_id: u64,
    mode: Option<QueryMode>,
    editor_shown: bool,
    renaming: Option<(u64, Entity<InputState>)>,
    _rename_subscription: Option<Subscription>,
    query_tabs_restored: bool,
    dashboards_restored: bool,
    dashboards_pending: Arc<Mutex<Option<Vec<OpenDocument>>>>,
    dashboards_write_lock: Arc<Mutex<()>>,
    _remember_query_tabs: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            state: state.clone(),
            tabs: Vec::new(),
            active: 0,
            next_tab_id: 1,
            mode: None,
            editor_shown: false,
            renaming: None,
            _rename_subscription: None,
            query_tabs_restored: false,
            dashboards_restored: false,
            dashboards_pending: Arc::new(Mutex::new(None)),
            dashboards_write_lock: Arc::new(Mutex::new(())),
            _remember_query_tabs: None,
            _subscriptions: vec![
                cx.subscribe(&state, |this, _, _: &ConnectionChanged, cx| {
                    for tab in &mut this.tabs {
                        if let WorkspaceTab::Dashboard(tab) = tab {
                            tab.stale = false;
                            tab.host.update(cx, |dashboard, cx| dashboard.reload(cx));
                        }
                    }
                    cx.notify()
                }),
                cx.subscribe(&state, |this, _, _: &CatalogChanged, cx| {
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
        tab.editor.update(cx, |editor, cx| {
            editor.set_value(tr("workspace.welcome_sql"), window, cx);
        });
        this.tabs.push(WorkspaceTab::Query(tab));
        let on_quit = cx.on_app_quit(|this, cx| {
            let tabs = this.query_tabs_restored.then(|| this.query_tabs_state(cx));
            let dashboards = this
                .dashboards_restored
                .then(|| this.open_dashboards_state());
            async move {
                if let Some(tabs) = tabs {
                    crate::query_tabs::remember(&tabs);
                }
                if let Some(open) = dashboards {
                    crate::spec::tabs::remember(&open);
                }
            }
        });
        this._subscriptions.push(on_quit);
        this
    }

    fn next_id(&mut self) -> u64 {
        loop {
            let id = self.next_tab_id;
            self.next_tab_id = id.checked_add(1).unwrap_or(1);
            if self.tab_index(id).is_none() {
                return id;
            }
        }
    }

    fn active_tab(&self) -> Option<&WorkspaceTab> {
        self.tabs.get(self.active)
    }

    fn active_query(&self) -> Option<&QueryTab> {
        self.active_tab().and_then(WorkspaceTab::as_query)
    }

    fn active_dashboard(&self) -> Option<&DashboardTab> {
        self.active_tab().and_then(WorkspaceTab::as_dashboard)
    }

    fn tab_index(&self, tab_id: u64) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.id() == tab_id)
    }

    fn tab_by_id(&self, tab_id: u64) -> Option<&WorkspaceTab> {
        self.tabs.iter().find(|tab| tab.id() == tab_id)
    }

    fn new_tab_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) -> QueryTab {
        let id = self.next_id();
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .tab_size(TabSize {
                    tab_size: 2,
                    hard_tabs: false,
                })
        });
        let provider = completion::SqlCompletionProvider::new(self.state.clone());
        let (error_squiggles, error_fill) = editor.update(cx, |state, cx| {
            state.lsp_mut().completion_provider = Some(provider);
            cx.notify();
            (
                state.create_decorations_collection(Vec::new(), cx),
                state.create_range_decorations_collection(Vec::new(), cx),
            )
        });
        // `secondary-enter` inserts a newline in Input before PressEnter fires; undo it and run.
        let subscription = cx.subscribe_in(&editor, window, |this, editor, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                this.remember_query_tabs(cx);
            }
            if matches!(
                event,
                InputEvent::PressEnter {
                    secondary: true,
                    ..
                }
            ) {
                Self::remove_secondary_enter_newline(editor, window, cx);
                this.run_active(window, cx);
            }
        });
        QueryTab {
            id,
            title: trf("workspace.tab.default_title", &[&id.to_string()]).into(),
            editor,
            error_squiggles,
            error_fill,
            results: cx.new(|cx| ResultsPanel::new(window, cx)),
            _subscription: subscription,
        }
    }

    fn push_query_tab(&mut self, tab: QueryTab, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs.push(WorkspaceTab::Query(tab));
        self.active = self.tabs.len() - 1;
        self.editor_shown = true;
        self.remember_query_tabs(cx);
        cx.notify();
        self.focus_active_editor(window, cx);
    }

    pub fn open_dashboard(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let path = std::path::absolute(&path).unwrap_or(path);
        let existing = self.tabs.iter().position(|tab| {
            tab.as_dashboard()
                .is_some_and(|dashboard| crate::recents::same_file(&dashboard.path, &path))
        });
        if let Some(ix) = existing {
            let title = self.tabs[ix].title().to_string();
            self.note_recent(&path, crate::recents::RecentKind::Dashboard, &title, cx);
            self.activate(ix, window, cx);
            return;
        }

        let id = self.next_id();
        let title = crate::spec::tabs::title_for(&path);
        let host = cx.new(|cx| Dashboard::new(id, path.clone(), cx));
        let events = cx.subscribe_in(&host, window, |this, _, event, window, cx| match event {
            DashboardEvent::OpenSql { sql, title } => {
                this.open_query_tab(sql.clone(), Some(title.clone()), window, cx);
            }
        });
        self.tabs.push(WorkspaceTab::Dashboard(DashboardTab {
            id,
            title: title.clone().into(),
            path: path.clone(),
            host,
            stale: false,
            _events: events,
        }));
        self.active = self.tabs.len() - 1;
        self.note_recent(&path, crate::recents::RecentKind::Dashboard, &title, cx);
        self.remember_dashboards(cx);
        cx.notify();
    }

    fn note_recent(
        &self,
        path: &Path,
        kind: crate::recents::RecentKind,
        title: &str,
        cx: &mut Context<Self>,
    ) {
        let path = path.to_path_buf();
        let title = title.to_string();
        let state = self.state.clone();
        let task = cx
            .background_executor()
            .spawn(async move { crate::recents::add(&path, kind, &title) });
        cx.spawn(async move |_, cx| {
            task.await;
            state.update(cx, |_, cx| cx.emit(crate::state::RecentsChanged));
        })
        .detach();
    }

    pub fn dashboards_restored(&mut self, cx: &mut Context<Self>) {
        self.dashboards_restored = true;
        self.remember_dashboards(cx);
    }

    fn query_tabs_state(&self, cx: &App) -> crate::query_tabs::QueryTabs {
        let mut state = crate::query_tabs::QueryTabs::default();
        for (index, tab) in self.tabs.iter().enumerate() {
            if let WorkspaceTab::Query(tab) = tab {
                if index == self.active {
                    state.active = Some(state.tabs.len());
                }
                state.tabs.push(crate::query_tabs::QueryTabState {
                    title: tab.title.to_string(),
                    sql: tab.editor.read(cx).value().to_string(),
                });
            }
        }
        state
    }

    fn remember_query_tabs(&mut self, cx: &mut Context<Self>) {
        if !self.query_tabs_restored {
            return;
        }
        self._remember_query_tabs = Some(cx.spawn(async move |this, cx| {
            smol::Timer::after(std::time::Duration::from_millis(800)).await;
            let Ok(tabs) = this.update(cx, |this, cx| this.query_tabs_state(cx)) else {
                return;
            };
            smol::unblock(move || crate::query_tabs::remember(&tabs)).await;
        }));
    }

    pub fn restore_query_tabs(
        &mut self,
        saved: crate::query_tabs::QueryTabs,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        self.query_tabs_restored = true;
        if saved.tabs.is_empty() {
            return None;
        }
        let welcome_untouched = matches!(
            self.tabs.as_slice(),
            [WorkspaceTab::Query(tab)]
                if tab.editor.read(cx).value().as_ref() == tr("workspace.welcome_sql")
        );
        if welcome_untouched {
            self.tabs.clear();
        }
        let start = self.tabs.len();
        for saved_tab in saved.tabs {
            let mut tab = self.new_tab_editor(window, cx);
            if let Some(next) =
                default_title_number(&saved_tab.title).and_then(|n| n.checked_add(1))
            {
                self.next_tab_id = self.next_tab_id.max(next);
            }
            tab.title = saved_tab.title.into();
            tab.editor
                .update(cx, |editor, cx| editor.set_value(saved_tab.sql, window, cx));
            self.tabs.push(WorkspaceTab::Query(tab));
        }
        let front = saved
            .active
            .and_then(|index| start.checked_add(index))
            .filter(|&ix| ix < self.tabs.len());
        self.active = front.unwrap_or(start).min(self.tabs.len() - 1);
        cx.notify();
        front
    }

    pub fn show_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor_shown = true;
        if self.active_query().is_none() {
            match self.tabs.iter().position(|tab| tab.as_query().is_some()) {
                Some(index) => self.activate(index, window, cx),
                None => self.add_query_tab(window, cx),
            }
        }
        cx.notify();
    }

    pub fn apply_presence(
        &mut self,
        update: &crate::spec::presence::Update,
        cx: &mut Context<Self>,
    ) {
        let path = PathBuf::from(&update.path);
        for tab in &self.tabs {
            if let WorkspaceTab::Dashboard(tab) = tab {
                if crate::recents::same_file(&tab.path, &path) {
                    tab.host
                        .update(cx, |dashboard, cx| dashboard.apply_presence(update, cx));
                }
            }
        }
        cx.notify();
    }

    fn open_dashboards_state(&self) -> Vec<OpenDocument> {
        self.tabs
            .iter()
            .filter_map(|tab| {
                tab.as_dashboard().map(|dashboard| {
                    OpenDocument::new(dashboard.path.clone(), dashboard.title.to_string())
                })
            })
            .collect()
    }

    fn remember_dashboards(&self, cx: &mut Context<Self>) {
        if !self.dashboards_restored {
            return;
        }
        let open = self.open_dashboards_state();
        *self
            .dashboards_pending
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(open);
        let pending = self.dashboards_pending.clone();
        let write_lock = self.dashboards_write_lock.clone();
        cx.background_executor()
            .spawn(async move {
                let _guard = write_lock.lock().unwrap_or_else(|e| e.into_inner());
                let latest = pending.lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some(open) = latest {
                    crate::spec::tabs::remember(&open);
                }
            })
            .detach();
    }

    pub fn focus_active_editor(&self, window: &mut Window, cx: &mut App) {
        if let Some(editor) = self.active_tab().and_then(|tab| tab.editor(cx)) {
            editor.read(cx).focus_handle(cx).focus(window, cx);
        }
    }

    pub fn fill_active_editor(&mut self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        let kinds: Vec<TabKind> = self.tabs.iter().map(WorkspaceTab::kind).collect();
        self.active = match editor_target(&kinds, self.active) {
            EditorTarget::Active => self.active,
            EditorTarget::Switch(index) => index,
            EditorTarget::New => {
                self.open_query_tab(sql, None, window, cx);
                return;
            }
        };
        if let Some(tab) = self.active_query() {
            tab.editor
                .update(cx, |editor, cx| editor.set_value(sql, window, cx));
        }
        self.editor_shown = true;
        cx.notify();
        self.focus_active_editor(window, cx);
    }

    pub fn run_for_overview(&mut self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        self.fill_active_editor(sql, window, cx);
        if let Some(tab) = self.active_query() {
            tab.results
                .update(cx, |results, cx| results.expect_overview(cx));
        }
        self.run_active(window, cx);
    }

    /// Delete the `"\n" + indent` inserted by the editor right before `PressEnter` fired.
    fn remove_secondary_enter_newline(
        editor: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let range = editor.update(cx, |editor, _| {
            let cursor = editor.cursor();
            let text = editor.text();
            let mut start = cursor;
            let mut chars = text.chars_at(cursor);
            let mut prev = chars.prev();
            while matches!(prev, Some(' ' | '\t')) {
                start -= 1;
                prev = chars.prev();
            }
            (prev == Some('\n')).then(|| start - 1..cursor)
        });
        if let Some(range) = range {
            editor.update(cx, |editor, cx| {
                editor.set_selected_range(range, cx);
                editor.replace("", window, cx);
            });
        }
    }

    pub fn snapshot(&self, cx: &App) -> serde_json::Value {
        use serde_json::json;
        let tabs = self
            .tabs
            .iter()
            .enumerate()
            .map(|(ix, tab)| {
                let mut entry = json!({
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
                }
                entry
            })
            .collect::<Vec<_>>();
        json!({"active_tab": self.active, "tabs": tabs})
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        self.active = index;
        self.refresh_stale_dashboard(cx);
        self.remember_query_tabs(cx);
        cx.notify();
        self.focus_active_editor(window, cx);
    }

    pub fn activate_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.tabs.len().saturating_sub(1);
        self.activate(index.min(last), window, cx);
    }

    pub fn cycle_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let len = self.tabs.len();
        if len < 2 {
            return;
        }
        let next = if forward {
            (self.active + 1) % len
        } else {
            (self.active + len - 1) % len
        };
        self.activate(next, window, cx);
    }

    fn refresh_stale_dashboard(&mut self, cx: &mut Context<Self>) {
        if let Some(WorkspaceTab::Dashboard(tab)) = self.tabs.get_mut(self.active) {
            if std::mem::take(&mut tab.stale) {
                tab.host.update(cx, |dashboard, cx| dashboard.reload(cx));
            }
        }
    }

    pub fn add_query_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.new_tab_editor(window, cx);
        self.push_query_tab(tab, window, cx);
    }

    pub fn open_query_tab(
        &mut self,
        sql: String,
        title: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        let mut tab = self.new_tab_editor(window, cx);
        let id = tab.id;
        if let Some(title) = title.filter(|t| !t.trim().is_empty()) {
            tab.title = title.into();
        }
        tab.editor
            .update(cx, |editor, cx| editor.set_value(sql, window, cx));
        self.push_query_tab(tab, window, cx);
        id
    }

    pub(crate) fn has_tab(&self, tab_id: u64) -> bool {
        self.tab_index(tab_id).is_some()
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.mode.is_some()
    }

    fn pick_dashboard_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("dashboard.picker.prompt").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                if crate::spec::tabs::is_spec(&path) {
                    this.open_dashboard(path, window, cx);
                } else {
                    window.push_notification(
                        trf("dashboard.picker.not_a_spec", &[&path.to_string_lossy()]),
                        cx,
                    );
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn close_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab() {
            self.close_tab(tab.id(), window, cx);
        }
    }

    fn close_tab(&mut self, tab_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() <= 1 {
            return;
        }
        let Some(ix) = self.tab_index(tab_id) else {
            return;
        };
        if self.tabs[ix].is_dirty_dashboard(cx) {
            self.confirm_close_dashboard(tab_id, window, cx);
            return;
        }
        self.close_tab_confirmed(tab_id, window, cx);
    }

    fn persist_tabs(&mut self, cx: &mut Context<Self>) {
        self.remember_dashboards(cx);
        self.remember_query_tabs(cx);
        cx.notify();
    }

    fn close_tab_confirmed(&mut self, tab_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() <= 1 {
            return;
        }
        let Some(ix) = self.tab_index(tab_id) else {
            return;
        };
        self.tabs.remove(ix);
        self.active = active_after_close(self.active, ix, self.tabs.len());
        self.refresh_stale_dashboard(cx);
        self.persist_tabs(cx);
        self.focus_active_editor(window, cx);
    }

    fn close_tabs_except(
        &mut self,
        keep: u64,
        which: impl Fn(usize, usize) -> bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(anchor) = self.tab_index(keep) else {
            return;
        };
        let mut kept_dirty = 0;
        let doomed: Vec<u64> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|&(index, _)| index != anchor && which(index, anchor))
            .filter_map(|(_, tab)| {
                if tab.is_dirty_dashboard(cx) {
                    kept_dirty += 1;
                    None
                } else {
                    Some(tab.id())
                }
            })
            .collect();
        for tab_id in doomed {
            self.close_tab_confirmed(tab_id, window, cx);
        }
        if let Some(index) = self.tab_index(keep) {
            self.activate(index, window, cx);
        }
        if kept_dirty > 0 {
            window.push_notification(
                trf("workspace.close.kept_unsaved", &[&kept_dirty.to_string()]),
                cx,
            );
        }
    }

    fn move_tab(&mut self, tab_id: u64, to: usize, cx: &mut Context<Self>) {
        let Some(from) = self.tab_index(tab_id) else {
            return;
        };
        let to = to.min(self.tabs.len() - 1);
        if from == to {
            return;
        }
        let active = self.tabs[self.active].id();
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = self.tab_index(active).unwrap_or(to);
        self.persist_tabs(cx);
    }

    fn confirm_close_dashboard(
        &mut self,
        tab_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(title) = self.tab_by_id(tab_id).map(|t| t.title().to_string()) else {
            return;
        };
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let act = |f: fn(&mut Workspace, u64, &mut Window, &mut Context<Workspace>)| {
                let view = view.clone();
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    window.close_dialog(cx);
                    view.update(cx, |this, cx| f(this, tab_id, window, cx)).ok();
                }
            };
            dialog
                .title(tr("dashboard.close_unsaved.title"))
                .w(crate::ui::scale::design(420.))
                .child(
                    div()
                        .text_sm()
                        .child(trf("dashboard.close_unsaved.body", &[&title])),
                )
                .footer(
                    DialogFooter::new()
                        .gap_2()
                        .child(super::dialog_cancel_button())
                        .child(
                            Button::new("discard")
                                .danger()
                                .label(tr("dashboard.close_unsaved.discard"))
                                .on_click(act(Workspace::close_tab_confirmed)),
                        )
                        .child(
                            Button::new("save-and-close")
                                .primary()
                                .label(tr("dashboard.close_unsaved.save_close"))
                                .on_click(act(|this, id, window, cx| {
                                    if this.save_dashboard(id, window, cx) {
                                        this.close_tab_confirmed(id, window, cx);
                                    }
                                })),
                        ),
                )
        });
    }

    fn save_dashboard(&mut self, tab_id: u64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(host) = self
            .tab_by_id(tab_id)
            .and_then(WorkspaceTab::as_dashboard)
            .map(|tab| tab.host.clone())
        else {
            return false;
        };
        match host.update(cx, |dashboard, cx| dashboard.save(cx)) {
            Ok(()) => true,
            Err(message) => {
                window.push_notification(Notification::error(message), cx);
                false
            }
        }
    }

    fn save_spec_action(&mut self, _: &SaveSpec, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab_id) = self.active_dashboard().map(|tab| tab.id) {
            self.save_dashboard(tab_id, window, cx);
        }
    }

    fn active_sql(&self, cx: &App) -> Option<ActiveQuery> {
        Self::query_from_tab(self.active_query()?, cx)
    }

    fn tab_sql(&self, tab_id: u64, cx: &App) -> Option<ActiveQuery> {
        Self::query_from_tab(self.tab_by_id(tab_id)?.as_query()?, cx)
    }

    fn query_from_tab(tab: &QueryTab, cx: &App) -> Option<ActiveQuery> {
        let sql = tab.editor.read(cx).value().to_string();
        (!sql.trim().is_empty()).then(|| ActiveQuery {
            sql,
            squiggles: tab.error_squiggles.clone(),
            fill: tab.error_fill.clone(),
            results: tab.results.clone(),
        })
    }

    fn start_rename(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let tab_id = tab.id();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(tab.title().clone()));
        input.update(cx, |state, cx| state.select_all(window, cx));
        input.read(cx).focus_handle(cx).focus(window, cx);
        self._rename_subscription =
            Some(
                cx.subscribe_in(&input, window, move |this, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                        this.commit_rename(cx);
                    }
                }),
            );
        self.renaming = Some((tab_id, input));
        cx.notify();
    }

    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some((tab_id, input)) = self.renaming.take() else {
            return;
        };
        self._rename_subscription = None;
        let title = input.read(cx).value().trim().to_string();
        if let Some(index) = self.tab_index(tab_id) {
            self.rename_tab(index, &title, cx);
        }
        cx.notify();
    }

    fn cancel_rename(&mut self, cx: &mut Context<Self>) {
        self.renaming = None;
        self._rename_subscription = None;
        cx.notify();
    }

    fn rename_tab(&mut self, index: usize, title: &str, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        let new_title: SharedString = if title.is_empty() {
            match tab {
                WorkspaceTab::Query(t) => trf("workspace.tab.default_title", &[&t.id.to_string()]),
                WorkspaceTab::Dashboard(t) => crate::spec::tabs::title_for(&t.path),
            }
            .into()
        } else {
            title.to_string().into()
        };
        match tab {
            WorkspaceTab::Query(t) => t.title = new_title,
            WorkspaceTab::Dashboard(t) => t.title = new_title,
        }
        self.persist_tabs(cx);
    }

    fn run_query_action(&mut self, _: &RunQuery, window: &mut Window, cx: &mut Context<Self>) {
        self.run_active(window, cx);
    }

    pub(crate) fn run_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(query) = (!self.is_busy()).then(|| self.active_sql(cx)).flatten() {
            self.run_query(query, window, cx);
        }
    }

    pub(crate) fn run_tab(&mut self, tab_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(query) = (!self.is_busy())
            .then(|| self.tab_sql(tab_id, cx))
            .flatten()
        {
            self.run_query(query, window, cx);
        }
    }

    fn begin_query(&mut self, mode: QueryMode, query: &ActiveQuery, cx: &mut Context<Self>) {
        self.mode = Some(mode);
        query.squiggles.clear(cx);
        query.fill.clear(cx);
        query
            .results
            .update(cx, |results, cx| results.set_running(cx));
        cx.notify();
    }

    fn run_query(&mut self, query: ActiveQuery, window: &mut Window, cx: &mut Context<Self>) {
        self.editor_shown = true;
        self.begin_query(QueryMode::Run, &query, cx);

        let sql = query.sql.clone();
        let state = self.state.clone();
        cx.spawn_in(window, async move |this, cx| {
            let run_sql = sql.clone();
            let (script, history, catalog) = smol::unblock(move || {
                let reload_catalog = crate::query::may_change_catalog(&run_sql);
                let script = crate::script::run(&run_sql);
                let (duration_ms, row_count, ok, error) = match &script {
                    Ok(script) => {
                        let mut duration_ms = 0i64;
                        let mut error = None;
                        for step in &script.steps {
                            match &step.outcome {
                                Some(Ok(outcome)) => duration_ms += outcome_elapsed(outcome) as i64,
                                Some(Err(e)) => error = Some(e.to_string()),
                                None => {}
                            }
                        }
                        let row_count = script
                            .primary()
                            .and_then(|ix| script.steps[ix].outcome.as_ref())
                            .and_then(|outcome| outcome.as_ref().ok())
                            .map(outcome_count);
                        (duration_ms, row_count, error.is_none(), error)
                    }
                    Err(e) => (0, None, false, Some(e.to_string())),
                };
                crate::history::record(&crate::history::HistoryEntry {
                    id: 0,
                    sql: run_sql,
                    started_at: crate::history::now_timestamp(),
                    duration_ms,
                    row_count,
                    ok,
                    error,
                })
                .ok();
                let history = crate::history::recent(200).unwrap_or_default();
                let catalog =
                    reload_catalog.then(|| crate::schema::load_catalog().unwrap_or_default());
                (script, history, catalog)
            })
            .await;

            this.update_in(cx, move |this, window, cx| {
                this.mode = None;
                let script = script.unwrap_or_else(|e| crate::script::ScriptOutcome {
                    steps: Vec::from([crate::script::Step {
                        piece: crate::script::Piece {
                            kind: crate::script::PieceKind::Sql,
                            range: 0..sql.len(),
                        },
                        outcome: Some(Err(e)),
                    }]),
                    search_path: None,
                });
                let primary = script
                    .primary()
                    .and_then(|ix| Some((ix, script.steps[ix].outcome.as_ref()?)));
                let stats = match primary {
                    Some((_, Ok(QueryOutcome::Rows(result)))) => Some(QueryStats {
                        elapsed_ms: result.elapsed_ms,
                        rows: result.row_count(),
                        cols: result.columns.len(),
                    }),
                    Some((_, Ok(QueryOutcome::Affected { elapsed_ms, count }))) => {
                        Some(QueryStats {
                            elapsed_ms: *elapsed_ms,
                            rows: *count as usize,
                            cols: 0,
                        })
                    }
                    Some((_, Err(_))) | None => None,
                };
                if let Some((ix, Err(error))) = primary {
                    Self::mark_sql_error(&query, script.steps[ix].piece.range.clone(), error, cx);
                }
                let search_path = script.search_path;
                query.results.update(cx, |results, cx| {
                    results.set_script(script.steps, sql.clone(), window, cx);
                });
                state.update(cx, |s, cx| {
                    s.set_history(history, cx);
                    if let Some(catalog) = catalog {
                        s.set_catalog(catalog, cx);
                    }
                    if search_path.is_some() {
                        s.set_search_path(search_path, cx);
                    }
                    if let Some(stats) = stats {
                        s.set_last_query(stats, sql.clone(), cx);
                    }
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn format_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_query() else {
            return;
        };
        tab.editor.update(cx, |editor, cx| {
            let sql = editor.value().to_string();
            let formatted = sqlformat::format(
                &sql,
                &sqlformat::QueryParams::None,
                &sqlformat::FormatOptions {
                    indent: sqlformat::Indent::Spaces(2),
                    uppercase: Some(true),
                    ..Default::default()
                },
            );
            if !formatted.trim().is_empty() {
                editor.replace_all(formatted, window, cx);
            }
        });
    }

    fn mark_sql_error(
        query: &ActiveQuery,
        piece: std::ops::Range<usize>,
        error: &anyhow::Error,
        cx: &mut App,
    ) {
        let Some(sql) = query.sql.get(piece.clone()) else {
            return;
        };
        let Some(range) = crate::query::error_byte_range(sql, &error.to_string()) else {
            return;
        };
        let range = piece.start + range.start..piece.start + range.end;
        let danger = cx.theme().danger;
        query.squiggles.set(
            vec![TextDecoration::new(
                range.clone(),
                HighlightStyle {
                    underline: Some(UnderlineStyle {
                        color: Some(danger),
                        thickness: px(1.),
                        wavy: true,
                    }),
                    ..Default::default()
                },
            )],
            cx,
        );
        query.fill.set(
            vec![RangeDecoration::new(range)
                .with_style(RangeDecorationStyle::Fill)
                .with_color(danger.opacity(0.1))],
            cx,
        );
    }

    fn run_analysis<T: Send + 'static>(
        &mut self,
        mode: QueryMode,
        run: fn(&duckdb::Connection, &str) -> anyhow::Result<T>,
        apply: fn(&mut ResultsPanel, anyhow::Result<T>, &mut Window, &mut Context<ResultsPanel>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_busy() {
            return;
        }
        let Some(query) = self.active_sql(cx) else {
            return;
        };
        self.begin_query(mode, &query, cx);
        cx.spawn_in(window, async move |this, cx| {
            let sql = query.sql.clone();
            let result =
                smol::unblock(move || crate::db::with_connection(|conn| run(conn, &sql))).await;
            this.update_in(cx, move |this, window, cx| {
                this.mode = None;
                if let Err(error) = &result {
                    Self::mark_sql_error(&query, 0..query.sql.len(), error, cx);
                }
                query
                    .results
                    .update(cx, |results, cx| apply(results, result, window, cx));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn render_tab_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab_count = self.tabs.len();
        let closable = tab_count > 1;
        let renaming = self.renaming.clone();
        let duplicates = duplicate_titles(self.tabs.iter().map(|tab| tab.title().as_ref()));
        let dot = |color: Hsla| div().size_1p5().rounded_full().bg(color);
        TabBar::new("query-tabs")
            .small()
            .selected_index(self.active)
            .on_click(cx.listener(|this, ix, window, cx| this.activate(*ix, window, cx)))
            .children(self.tabs.iter().enumerate().map(|(index, tab)| {
                let tab_id = tab.id();
                let title = tab.title().clone();
                let editor = renaming
                    .as_ref()
                    .filter(|(id, _)| *id == tab_id)
                    .map(|(_, input)| input.clone());
                let hint = duplicates
                    .contains(&title.as_ref())
                    .then(|| tab.disambiguator())
                    .flatten();
                let glyph = tab.kind().glyph();
                let (dirty, agent_here) = tab.as_dashboard().map_or((false, false), |d| {
                    let host = d.host.read(cx);
                    (host.is_dirty(cx), host.has_presence())
                });
                let dragged = DraggedTab {
                    id: tab_id,
                    title: title.clone(),
                    glyph,
                };
                Tab::new()
                    .aria_label(title.clone())
                    .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                    .drag_over::<DraggedTab>(|style, _, _, cx| style.bg(cx.theme().drop_target))
                    .on_drop(cx.listener(move |this, dragged: &DraggedTab, _, cx| {
                        this.move_tab(dragged.id, index, cx);
                    }))
                    .when(closable, |this| {
                        this.on_mouse_down(
                            MouseButton::Middle,
                            cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_tab(tab_id, window, cx);
                            }),
                        )
                    })
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(Icon::new(glyph).small())
                            .map(|this| match editor {
                                Some(input) => this.child(
                                    div()
                                        .w(crate::ui::scale::design(rename_width(&input, cx)))
                                        .border_b_1()
                                        .border_color(cx.theme().primary)
                                        .on_key_down(cx.listener(
                                            |this, event: &KeyDownEvent, _, cx| {
                                                if event.keystroke.key == "escape" {
                                                    cx.stop_propagation();
                                                    this.cancel_rename(cx);
                                                }
                                            },
                                        ))
                                        .child(Input::new(&input).xsmall().appearance(false)),
                                ),
                                None => this.child(
                                    div()
                                        .id(("tab-title", tab_id as usize))
                                        .child(title)
                                        .tooltip(super::tooltip(tr("workspace.rename.tooltip")))
                                        .on_click(cx.listener(
                                            move |this, event: &ClickEvent, window, cx| {
                                                if event.click_count() == 2 {
                                                    this.start_rename(index, window, cx);
                                                }
                                            },
                                        )),
                                ),
                            })
                            .when_some(hint, |this, hint| this.child(super::muted_xs(hint, cx)))
                            .context_menu(tab_menu(
                                cx.entity().downgrade(),
                                tab_id,
                                index,
                                tab_count,
                            )),
                    )
                    .when(closable || dirty || agent_here, |this| {
                        this.suffix(
                            h_flex()
                                .gap_1()
                                .pr_1()
                                .items_center()
                                .when(agent_here, |this| {
                                    this.child(dot(crate::ui::palette::presence(cx)))
                                })
                                .when(dirty, |this| this.child(dot(cx.theme().warning)))
                                .when(closable, |this| {
                                    this.child(
                                        Button::new(("close-tab", tab_id as usize))
                                            .ghost()
                                            .xsmall()
                                            .icon(IconName::Close)
                                            .tooltip(tr("menu.close_tab"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.close_tab(tab_id, window, cx);
                                            })),
                                    )
                                }),
                        )
                    })
            }))
            .suffix({
                let view = cx.entity().downgrade();
                Button::new("add-tab")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Plus)
                    .tooltip(tr("workspace.add_tab.tooltip"))
                    .dropdown_menu(move |menu, _, _| {
                        let act = |f: fn(&mut Workspace, &mut Window, &mut Context<Workspace>)| {
                            let view = view.clone();
                            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                view.update(cx, |this, cx| f(this, window, cx)).ok();
                            }
                        };
                        menu.item(
                            PopupMenuItem::new(tr("workspace.new_query"))
                                .icon(TabKind::Query.glyph())
                                .on_click(act(Workspace::add_query_tab)),
                        )
                        .item(
                            PopupMenuItem::new(tr("workspace.open_dashboard"))
                                .icon(TabKind::Dashboard.glyph())
                                .on_click(act(Workspace::pick_dashboard_file)),
                        )
                    })
            })
    }

    fn render_toolbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        match self.active_tab() {
            Some(WorkspaceTab::Dashboard(_)) => {
                self.render_dashboard_toolbar(cx).into_any_element()
            }
            _ => self.render_query_toolbar(cx).into_any_element(),
        }
    }

    fn render_query_toolbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.mode;
        let tool_btn = |id, icon, tip| Button::new(id).ghost().small().icon(icon).tooltip(tr(tip));
        toolbar(cx)
            .child(
                div()
                    .relative()
                    .child(
                        Button::new("run-query")
                            .primary()
                            .small()
                            .icon(IconName::Play)
                            .label(tr("workspace.run"))
                            .loading(mode == Some(QueryMode::Run))
                            .tooltip_with_action(
                                tr("workspace.run.tooltip"),
                                &RunQuery,
                                Some(WORKSPACE_KEY_CONTEXT),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.run_active(window, cx);
                            })),
                    )
                    .child(crate::ui::tour::anchor(crate::ui::tour::Target::Run)),
            )
            .when(
                matches!(mode, Some(QueryMode::Run | QueryMode::Profile)),
                |this| {
                    this.child(
                        Button::new("stop-query")
                            .outline()
                            .small()
                            .icon(AssetIcon::CircleStop)
                            .label(tr("workspace.stop"))
                            .tooltip_with_action(tr("workspace.stop.tooltip"), &StopQuery, None)
                            .on_click(|_, _, _| crate::db::interrupt()),
                    )
                },
            )
            .child(
                tool_btn(
                    "format-sql",
                    AssetIcon::WandSparkles,
                    "workspace.format.tooltip",
                )
                .on_click(cx.listener(|this, _, window, cx| this.format_active(window, cx))),
            )
            .child(
                tool_btn(
                    "explain-sql",
                    AssetIcon::ListTree,
                    "workspace.explain.tooltip",
                )
                .loading(mode == Some(QueryMode::Explain))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.run_analysis(
                        QueryMode::Explain,
                        crate::query::explain_of,
                        ResultsPanel::set_explain,
                        window,
                        cx,
                    );
                })),
            )
            .child(
                tool_btn("profile-sql", AssetIcon::Gauge, "workspace.profile.tooltip")
                    .loading(mode == Some(QueryMode::Profile))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.run_analysis(
                            QueryMode::Profile,
                            crate::query::profile_of,
                            ResultsPanel::set_profile,
                            window,
                            cx,
                        );
                    })),
            )
    }

    fn render_dashboard_toolbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let (path, host, running, showing_source, dirty) = match self.active_dashboard() {
            Some(tab) => {
                let d = tab.host.read(cx);
                (
                    Some(tab.path.clone()),
                    Some(tab.host.clone()),
                    d.is_running(),
                    d.is_showing_source(),
                    d.is_dirty(cx),
                )
            }
            None => (None, None, false, false, false),
        };
        let host_btn = |id: &'static str,
                        icon: Icon,
                        tip: &'static str,
                        loading: bool,
                        f: fn(&mut Dashboard, &mut Context<Dashboard>)| {
            Button::new(id)
                .outline()
                .small()
                .icon(icon)
                .loading(loading)
                .tooltip(tr(tip))
                .when_some(host.clone(), |this, host| {
                    this.on_click(cx.listener(move |_, _, _, cx| host.update(cx, f)))
                })
        };

        toolbar(cx)
            .child(
                Icon::new(AssetIcon::ChartNoAxesColumn)
                    .small()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .children(path.map(|path| path.to_string_lossy().to_string())),
            )
            .child(
                Button::new("dashboard-save")
                    .outline()
                    .small()
                    .icon(AssetIcon::Save)
                    .tooltip_with_action(
                        tr("dashboard.save.tooltip"),
                        &SaveSpec,
                        Some(WORKSPACE_KEY_CONTEXT),
                    )
                    .disabled(!dirty)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.save_spec_action(&SaveSpec, window, cx);
                    })),
            )
            .child(host_btn(
                "dashboard-source",
                Icon::new(if showing_source {
                    AssetIcon::ChartNoAxesColumn
                } else {
                    AssetIcon::Code
                }),
                if showing_source {
                    "dashboard.source.back"
                } else {
                    "dashboard.source.tooltip"
                },
                false,
                Dashboard::toggle_source,
            ))
            .child(host_btn(
                "dashboard-reload",
                Icon::new(IconName::RotateCw),
                "dashboard.reload.tooltip",
                running,
                Dashboard::reload,
            ))
    }

    fn render_region(&mut self) -> AnyElement {
        match self.active_tab() {
            Some(WorkspaceTab::Dashboard(tab)) => div()
                .flex_1()
                .min_h_0()
                .child(tab.host.clone())
                .into_any_element(),
            _ => {
                let query = self.active_query();
                let editor = query.map(|tab| tab.editor.clone());
                let results = query.map(|tab| tab.results.clone());
                div()
                    .flex_1()
                    .min_h_0()
                    .child(
                        v_resizable("editor-results")
                            .child(resizable_panel().child(div().size_full().when_some(
                                editor,
                                |this, editor| {
                                    this.child(Editor::new(&editor).h(relative(1.)).bordered(false))
                                },
                            )))
                            .child(
                                resizable_panel()
                                    .size(px(RESULTS_PANEL_DEFAULT))
                                    .size_range(px(RESULTS_PANEL_MIN)..px(RESULTS_PANEL_MAX))
                                    .children(results),
                            ),
                    )
                    .into_any_element()
            }
        }
    }

    fn is_first_run(&self, cx: &App) -> bool {
        let state = self.state.read(cx);
        !self.editor_shown
            && self.tabs.iter().all(|tab| tab.as_query().is_some())
            && state.is_ready()
            && !state.has_data()
    }

    fn render_first_run(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let pick_btn = |id: &'static str, target, label, prompt, primary: bool| {
            let state = self.state.clone();
            let btn = Button::new(id).label(tr(label));
            let btn = if primary {
                btn.primary()
            } else {
                btn.outline()
            };
            btn.on_click(move |_, window, cx| {
                pick_paths(state.clone(), target, tr(prompt), window, cx);
            })
        };

        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .child(
                Icon::new(IconName::FolderOpen)
                    .large()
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
                    .max_w(crate::ui::scale::design(FIRST_RUN_TEXT_WIDTH))
                    .text_center()
                    .child(tr("workspace.empty.description")),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(pick_btn(
                        "first-run-open-files",
                        PickerTarget::Files,
                        "workspace.empty.open_files",
                        "workspace.empty.files_prompt",
                        true,
                    ))
                    .child(pick_btn(
                        "first-run-open-folder",
                        PickerTarget::Folder,
                        "workspace.empty.open_folder",
                        "workspace.empty.folder_prompt",
                        false,
                    ))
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
            .child(super::muted_xs(tr("workspace.empty.cli_hint"), cx))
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
            .on_action(cx.listener(Self::save_spec_action))
            .when(first_run, |this| this.child(self.render_first_run(cx)))
            .when(!first_run, |this| {
                let region = self.render_region();
                this.child(self.render_tab_bar(cx))
                    .child(self.render_toolbar(cx))
                    .child(region)
            })
    }
}

fn rename_width(input: &Entity<InputState>, cx: &App) -> f32 {
    let chars = input.read(cx).value().chars().count() as f32;
    (chars * 8. + 24.).clamp(64., 240.)
}

fn outcome_elapsed(outcome: &QueryOutcome) -> u128 {
    match outcome {
        QueryOutcome::Rows(result) => result.elapsed_ms,
        QueryOutcome::Affected { elapsed_ms, .. } => *elapsed_ms,
    }
}

fn outcome_count(outcome: &QueryOutcome) -> i64 {
    match outcome {
        QueryOutcome::Rows(result) => result.row_count() as i64,
        QueryOutcome::Affected { count, .. } => *count as i64,
    }
}

#[cfg(test)]
mod tests {
    // Deliberately not `use super::*`: that pulls in `gpui_kit::*`, whose
    // `test` macro shadows the built-in `#[test]`.
    use super::{
        active_after_close, default_title_number, duplicate_titles, editor_target, parent_name,
        EditorTarget, TabKind,
    };
    use std::path::Path;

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

    #[gpui_kit::test]
    fn per_tab_subscriptions_do_not_accumulate_and_tab_sql_targets_exact_tab(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::{px, size, AppContext, Bounds, Point, WindowBounds, WindowOptions};

        cx.update(|cx| {
            gpui_kit::init(cx);
        });
        let (window, workspace) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: Point::default(),
                            size: size(px(800.), px(600.)),
                        })),
                        ..Default::default()
                    },
                    cx,
                    |window, cx| {
                        let state = cx.new(crate::state::AppState::new);
                        cx.new(|cx| super::Workspace::new(state, window, cx))
                    },
                )
            })
            .expect("open test window");

        cx.update_window(window, |_, window, cx| {
            let base_subs = workspace.read(cx)._subscriptions.len();
            let id1 = workspace.update(cx, |ws, cx| {
                ws.open_query_tab("SELECT 1".into(), Some("First".into()), window, cx)
            });
            let id2 = workspace.update(cx, |ws, cx| {
                ws.open_query_tab("SELECT 2".into(), Some("Second".into()), window, cx)
            });
            // Workspace-level subscriptions must not grow with per-tab editors.
            assert_eq!(workspace.read(cx)._subscriptions.len(), base_subs);
            assert!(workspace.read(cx).has_tab(id1));
            assert!(workspace.read(cx).has_tab(id2));
            // Active tab is `id2`, yet `tab_sql(id1)` still resolves `id1`'s SQL.
            assert_eq!(
                workspace.read(cx).tab_sql(id1, cx).map(|q| q.sql),
                Some("SELECT 1".to_string())
            );
            assert_eq!(
                workspace.read(cx).tab_sql(id2, cx).map(|q| q.sql),
                Some("SELECT 2".to_string())
            );

            // Closing `id1` removes it so `has_tab` / `tab_sql` return false / None.
            workspace.update(cx, |ws, cx| ws.close_tab(id1, window, cx));
            assert!(!workspace.read(cx).has_tab(id1));
            assert!(workspace.read(cx).tab_sql(id1, cx).is_none());
            assert_eq!(workspace.read(cx)._subscriptions.len(), base_subs);
        })
        .unwrap();
    }
}
