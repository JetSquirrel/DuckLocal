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

use std::path::{Path, PathBuf};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{
    Editor, EditorState, Input, InputEvent, InputState, RangeDecorationCollection, TabSize,
    TextDecorationCollection,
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
use crate::workspace::spec::tabs::OpenDocument;
use crate::workspace::spec::view::{Dashboard, DashboardEvent};
use crate::workspace::state::{AppState, CatalogChanged, ConnectionChanged};
use crate::workspace::ui::completion;
use crate::workspace::ui::notebook::{Notebook, NotebookEvent};
use crate::workspace::ui::results::ResultsPanel;
use crate::workspace::ui::{
    pick_paths, PickerTarget, RunQuery, SaveSpec, StopQuery, WORKSPACE_KEY_CONTEXT,
};
use gpui_kit::assets::IconName as AssetIcon;

const RESULTS_PANEL_DEFAULT: f32 = 320.;
const RESULTS_PANEL_MIN: f32 = 160.;
const RESULTS_PANEL_MAX: f32 = 640.;

/// Line length the first-run description wraps at. Wide enough for the
/// sentence to read as one thought, narrow enough that the eye does not have
/// to travel the whole window.
const FIRST_RUN_TEXT_WIDTH: f32 = 400.;

pub struct QueryTab {
    pub id: u64,
    pub title: SharedString,
    pub editor: Entity<EditorState>,
    /// Where the last failed run's error landed, underlined in the editor.
    /// The collections live on the tab rather than inside the run so a new
    /// run clears them before it starts, without the editor in scope; the
    /// ranges themselves follow edits and never enter undo history.
    pub error_squiggles: TextDecorationCollection,
    /// The quiet fill behind the same span.
    pub error_fill: RangeDecorationCollection,
    /// This tab's own results. One panel shared by every tab showed tab A's
    /// rows under tab B's editor — and exported them with A's SQL.
    pub results: Entity<ResultsPanel>,
}

/// A `.dash` spec, open as a tab.
pub struct DashboardTab {
    pub id: u64,
    pub title: SharedString,
    pub path: PathBuf,
    pub host: Entity<Dashboard>,
    /// The catalog changed while this tab was in the background; it re-runs
    /// when it is next shown rather than competing with the query that
    /// changed it.
    pub stale: bool,
    /// What the dashboard asks of the workspace; dropped with the tab.
    _events: Subscription,
}

/// A notebook — a `.sql` file of cells — open as a tab, or an untitled one
/// not yet saved.
pub struct NotebookTab {
    pub id: u64,
    pub title: SharedString,
    /// The file, once there is one; kept here as well as in the notebook so
    /// the strip can tell same-named notebooks apart without reading it.
    pub path: Option<PathBuf>,
    pub host: Entity<Notebook>,
    /// Redraws the strip's unsaved dot as cells are edited, and follows a
    /// Save As to its new file; dropped with the tab.
    _subscriptions: [Subscription; 2],
}

pub enum WorkspaceTab {
    Query(QueryTab),
    Dashboard(DashboardTab),
    Notebook(NotebookTab),
}

/// Where a destination menu sends something: an open tab, or a new document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    Tab(u64),
    New,
}

/// A menu of where to send something: each open notebook or dashboard (as
/// `kind` says) by title, then a new one. `send` runs on the pick, with the
/// window's workspace to send through. Without a workspace — nothing to send
/// to — the menu stays as it came.
pub fn destination_menu(
    menu: PopupMenu,
    kind: TabKind,
    window: &Window,
    cx: &App,
    send: impl Fn(Entity<Workspace>, Destination, &mut Window, &mut App) + 'static,
) -> PopupMenu {
    let Some(workspace) = Workspace::of_window(window, cx) else {
        return menu;
    };
    let send = std::rc::Rc::new(send);
    let item = |label: SharedString, to: Destination| {
        let send = send.clone();
        let workspace = workspace.clone();
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            send(workspace.clone(), to, window, cx);
        })
    };
    let tabs = workspace.read(cx).tabs_of(kind);
    let mut menu = menu;
    for (id, title) in &tabs {
        menu = menu.item(item(title.clone(), Destination::Tab(*id)).icon(kind.glyph()));
    }
    if !tabs.is_empty() {
        menu = menu.separator();
    }
    let new = match kind {
        TabKind::Dashboard => tr("destination.new_dashboard"),
        _ => tr("destination.new_notebook"),
    };
    menu.item(item(new.into(), Destination::New).icon(IconName::Plus))
}

/// Which kind a tab is, without borrowing it.
///
/// The editor commands are decided from a list of these rather than from the
/// tabs themselves, so the decision is testable without a window: a dashboard
/// is not an editor, and the arithmetic of what stays active after a
/// close does not depend on what the tabs hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabKind {
    Query,
    Dashboard,
    Notebook,
}

impl TabKind {
    /// The one glyph a kind of tab wears — on the tab, in the `+` menu, and
    /// for dashboards in the sidebar too — so a kind reads the same everywhere.
    pub fn glyph(self) -> AssetIcon {
        match self {
            TabKind::Query => AssetIcon::SquareTerminal,
            TabKind::Dashboard => AssetIcon::ChartNoAxesColumn,
            TabKind::Notebook => AssetIcon::FileText,
        }
    }
}

/// Where content aimed at "the active editor" lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditorTarget {
    /// The active tab is a query: write into it.
    Active,
    /// Write into the query tab at this index.
    Switch(usize),
    /// No query tab is open, so the content needs a new one.
    New,
}

/// A tab on its way along the strip, drawn under the pointer the way the
/// tab itself looks.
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

/// A tab's right-click menu: close it, the others, or the ones after it.
/// Each acts through the workspace, so closing asks about unsaved edits the
/// way the × does.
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
                .on_click(act(|this, id, window, cx| this.close_tab(id, window, cx))),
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

/// `n` when `title` is the default "Query n" in the current language.
fn default_title_number(title: &str) -> Option<u64> {
    let (before, after) = tr("workspace.tab.default_title").split_once("{}")?;
    title
        .strip_prefix(before)?
        .strip_suffix(after)?
        .parse()
        .ok()
}

/// The tab index left active after the tab at `closed` is removed.
fn active_after_close(active: usize, closed: usize, remaining: usize) -> usize {
    if remaining == 0 {
        return 0;
    }
    if active >= remaining {
        remaining - 1
    } else if active > closed {
        active - 1
    } else {
        active
    }
}

/// Where a request for the active editor's content goes.
///
/// A dashboard's editor holds `.dash` spec rather than SQL, so the request is answered by the nearest query tab
/// — the last one open — or by a new one. Sending it nowhere would make the
/// action look broken, and writing into a hidden editor would be the same
/// thing with extra steps.
fn editor_target(kinds: &[TabKind], active: usize) -> EditorTarget {
    if kinds.get(active) == Some(&TabKind::Query) {
        return EditorTarget::Active;
    }
    match kinds.iter().rposition(|kind| *kind == TabKind::Query) {
        Some(index) => EditorTarget::Switch(index),
        None => EditorTarget::New,
    }
}

/// The titles that more than one tab carries. Two `dashboard.dash` files from
/// different folders both default to `dashboard`, and a strip of identical
/// labels gives no way to tell which tab is which.
pub(crate) fn duplicate_titles<'a>(titles: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    let mut seen = Vec::new();
    let mut duplicates = Vec::new();
    for title in titles {
        if seen.contains(&title) {
            if !duplicates.contains(&title) {
                duplicates.push(title);
            }
        } else {
            seen.push(title);
        }
    }
    duplicates
}

/// The name of the folder `path` sits in: what tells two same-titled
/// documents apart.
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
            WorkspaceTab::Notebook(tab) => tab.id,
        }
    }

    pub fn title(&self) -> &SharedString {
        match self {
            WorkspaceTab::Query(tab) => &tab.title,
            WorkspaceTab::Dashboard(tab) => &tab.title,
            WorkspaceTab::Notebook(tab) => &tab.title,
        }
    }

    /// What to show after a title another tab shares: the folder a document
    /// came from. A query tab is only ever named by the user, so it has none.
    fn disambiguator(&self) -> Option<String> {
        match self {
            WorkspaceTab::Query(_) => None,
            WorkspaceTab::Dashboard(tab) => parent_name(&tab.path),
            WorkspaceTab::Notebook(tab) => tab.path.as_deref().and_then(parent_name),
        }
    }

    /// The tab as a query, which is the only kind whose editor takes SQL and
    /// has a toolbar of SQL commands and a result set to run into.
    pub fn as_query(&self) -> Option<&QueryTab> {
        match self {
            WorkspaceTab::Query(tab) => Some(tab),
            WorkspaceTab::Dashboard(_) | WorkspaceTab::Notebook(_) => None,
        }
    }

    pub fn kind(&self) -> TabKind {
        match self {
            WorkspaceTab::Query(_) => TabKind::Query,
            WorkspaceTab::Dashboard(_) => TabKind::Dashboard,
            WorkspaceTab::Notebook(_) => TabKind::Notebook,
        }
    }

    pub fn as_dashboard(&self) -> Option<&DashboardTab> {
        match self {
            WorkspaceTab::Dashboard(tab) => Some(tab),
            WorkspaceTab::Query(_) | WorkspaceTab::Notebook(_) => None,
        }
    }

    pub fn as_notebook(&self) -> Option<&NotebookTab> {
        match self {
            WorkspaceTab::Notebook(tab) => Some(tab),
            WorkspaceTab::Query(_) | WorkspaceTab::Dashboard(_) => None,
        }
    }

    /// The document holds edits its file does not: a dashboard's source, or
    /// a notebook's cells.
    pub fn is_dirty(&self, cx: &App) -> bool {
        match self {
            WorkspaceTab::Query(_) => false,
            WorkspaceTab::Dashboard(tab) => tab.host.read(cx).is_dirty(cx),
            WorkspaceTab::Notebook(tab) => tab.host.read(cx).is_dirty(cx),
        }
    }

    /// The tab's focusable text editor: a query's SQL editor, a dashboard's
    /// source editor once its source view has been opened, or a notebook's
    /// selected cell.
    pub fn editor(&self, cx: &App) -> Option<Entity<EditorState>> {
        match self {
            WorkspaceTab::Query(tab) => Some(tab.editor.clone()),
            WorkspaceTab::Dashboard(tab) => tab.host.read(cx).source_editor(),
            WorkspaceTab::Notebook(tab) => tab.host.read(cx).focused_editor(),
        }
    }
}

/// One run's delivery target: the SQL as run, where its outcome is shown,
/// and the editor decorations an error is marked with. Captured before the
/// run starts so a late answer still lands in the tab that asked.
struct ActiveQuery {
    sql: String,
    /// Where `sql` starts in the editor: past zero for a selection, so a
    /// span the error names lands on the text it came from.
    offset: usize,
    squiggles: TextDecorationCollection,
    fill: RangeDecorationCollection,
    results: Entity<ResultsPanel>,
}

/// A new dashboard's text: one text panel saying what to add.
fn starter_dashboard(hint: &str) -> String {
    let escaped = hint.replace('\\', "\\\\").replace('"', "\\\"");
    format!("plot \"start\" {{\n  type = \"text\"\n  text = \"{escaped}\"\n}}\n")
}

/// How long a run goes before Stop is offered.
const STOP_AFTER: std::time::Duration = std::time::Duration::from_millis(400);

pub struct Workspace {
    state: Entity<AppState>,
    tabs: Vec<WorkspaceTab>,
    active: usize,
    next_tab_id: u64,
    query_save_revision: std::sync::Arc<std::sync::atomic::AtomicU64>,
    running: bool,
    explaining: bool,
    profiling: bool,
    /// Where the query tabs' Run sends SQL, and the targets that can be
    /// picked (`run_target`).
    run_targets: crate::workspace::ui::run_target::RunTargets,
    /// Whether the run under way went to a remote target, which the
    /// window's Stop does not reach.
    running_remote: bool,
    /// The query tab and its editor selection as the pointer went down on
    /// the toolbar, for the button it lands on: by the click, the press has
    /// moved focus to the button and the editor's selection is not to be
    /// relied on.
    toolbar_press: Option<(u64, std::ops::Range<usize>)>,
    /// Set once the user asks for the editor on a connection with no data yet,
    /// which is otherwise the first-run screen's job to keep out of the way.
    editor_shown: bool,
    /// The tab whose title is being edited in place (double-click on it),
    /// with the editor standing in for its label.
    renaming: Option<(u64, Entity<InputState>)>,
    _rename_subscription: Option<Subscription>,
    /// Set once the remembered query tabs are back. Until then nothing is
    /// written, or the welcome tab would overwrite them.
    query_tabs_restored: bool,
    /// Set once the remembered dashboards are open again. Until then the
    /// list is not rewritten: each reopening would write a partial list, and
    /// a tab closed before the restore landed would write none.
    dashboards_restored: bool,
    /// The same, for the open notebooks.
    notebooks_restored: bool,
    /// The pending write of the open query tabs; replacing it debounces.
    _remember_query_tabs: Option<Task<()>>,
    /// Whether a run has gone on long enough to offer Stop, and the wait
    /// until it has; each run replaces the last one's.
    stop_offered: bool,
    _offer_stop: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            state: state.clone(),
            tabs: Vec::new(),
            active: 0,
            next_tab_id: 1,
            query_save_revision: Default::default(),
            running: false,
            explaining: false,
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
            _remember_query_tabs: None,
            stop_offered: false,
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
            let tabs = this.query_tabs_restored.then(|| this.query_tabs_state(cx));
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

    fn next_id(&mut self) -> u64 {
        loop {
            let id = self.next_tab_id;
            self.next_tab_id = id.checked_add(1).unwrap_or(1);
            if !self.tabs.iter().any(|tab| tab.id() == id) {
                return id;
            }
        }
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
            // DuckDB's SQL: "names" and FROM-first queries.
            state.set_highlighter_factory(crate::workspace::ui::sql_highlight::factory(), cx);
            cx.notify();
            (
                state.create_decorations_collection(Vec::new(), cx),
                state.create_range_decorations_collection(Vec::new(), cx),
            )
        });
        // ⌘↵ reaches the editor as `secondary-enter`, which the Input key
        // context (deeper than the workspace's) binds to "insert newline".
        // The keybinding in `ui::init` therefore never fires while the editor
        // is focused; the PressEnter event is the only signal left. The
        // newline is already inserted by then, so undo it before running.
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
                crate::workspace::ui::run::remove_enter_newline(editor, window, cx);
                this.run_active(window, cx);
            }
        });
        self._subscriptions.push(subscription);
        QueryTab {
            id,
            title: trf("workspace.tab.default_title", &[&id.to_string()]).into(),
            editor,
            error_squiggles,
            error_fill,
            results: cx.new(|cx| ResultsPanel::new(window, cx)),
        }
    }

    /// Open a `.dash` spec as a dashboard tab. The same file twice is the
    /// same tab brought forward, and the open set is remembered
    /// between launches.
    pub fn open_dashboard(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.restore_dashboard(path, None, window, cx);
    }

    pub(crate) fn restore_dashboard(
        &mut self,
        path: PathBuf,
        title: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Absolute before anything keeps it: `ducklocal report.dash` names a
        // file in the shell's folder, and the remembered tabs and the recent
        // list are read back by a launch from anywhere.
        let path = std::path::absolute(&path).unwrap_or(path);
        let existing = self.tabs.iter().position(|tab| {
            tab.as_dashboard()
                .is_some_and(|dashboard| crate::storage::files::same_file(&dashboard.path, &path))
        });
        if let Some(ix) = existing {
            let title = self.tabs[ix].title().to_string();
            self.note_recent(
                &path,
                crate::workspace::recents::RecentKind::Dashboard,
                &title,
                cx,
            );
            self.activate(ix, window, cx);
            return;
        }

        let id = self.next_id();
        let title = title
            .map(str::to_owned)
            .unwrap_or_else(|| crate::workspace::spec::tabs::title_for(&path));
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
        self.note_recent(
            &path,
            crate::workspace::recents::RecentKind::Dashboard,
            &title,
            cx,
        );
        self.remember_dashboards();
        cx.notify();
    }

    /// Open a `.sql` file as a notebook tab; the same file twice is the same
    /// tab brought forward.
    pub fn open_notebook(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let path = std::path::absolute(&path).unwrap_or(path);
        let existing = self.tabs.iter().position(|tab| {
            tab.as_notebook()
                .and_then(|notebook| notebook.path.as_deref())
                .is_some_and(|open| crate::storage::files::same_file(open, &path))
        });
        if let Some(ix) = existing {
            let title = self.tabs[ix].title().to_string();
            self.note_recent(
                &path,
                crate::workspace::recents::RecentKind::Notebook,
                &title,
                cx,
            );
            self.activate(ix, window, cx);
            return;
        }
        let title = crate::workspace::notebook::title_for(&path);
        self.note_recent(
            &path,
            crate::workspace::recents::RecentKind::Notebook,
            &title,
            cx,
        );
        self.push_notebook(Some(path), title, window, cx);
    }

    /// The `+` menu's "New notebook": one empty SQL cell, saved to a file
    /// the first time it is saved.
    pub fn new_notebook(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.push_notebook(None, tr("notebook.untitled").to_string(), window, cx);
    }

    fn push_notebook(
        &mut self,
        path: Option<PathBuf>,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_id();
        let state = self.state.clone();
        let host = cx.new(|cx| Notebook::new(state, path.clone(), window, cx));
        let observe = cx.observe(&host, |_, _, cx| cx.notify());
        let events = cx.subscribe(
            &host,
            move |this, _, event: &NotebookEvent, cx| match event {
                NotebookEvent::SavedAs(path) => {
                    let untitled = tr("notebook.untitled");
                    let mut title = None;
                    if let Some(WorkspaceTab::Notebook(tab)) =
                        this.tabs.iter_mut().find(|tab| tab.id() == id)
                    {
                        // A tab still called "Untitled" takes the file's name; one
                        // the user named keeps it.
                        if tab.title.as_ref() == untitled {
                            tab.title = crate::workspace::notebook::title_for(path).into();
                        }
                        tab.path = Some(path.clone());
                        title = Some(tab.title.to_string());
                    }
                    if let Some(title) = title {
                        this.note_recent(
                            path,
                            crate::workspace::recents::RecentKind::Notebook,
                            &title,
                            cx,
                        );
                    }
                    this.remember_notebooks();
                    cx.notify();
                }
            },
        );
        self.tabs.push(WorkspaceTab::Notebook(NotebookTab {
            id,
            title: title.into(),
            path,
            host,
            _subscriptions: [observe, events],
        }));
        self.active = self.tabs.len() - 1;
        self.editor_shown = true;
        self.remember_notebooks();
        cx.notify();
        self.focus_active_editor(window, cx);
    }

    /// Startup has reopened the remembered notebooks: from here on the open
    /// set is written whenever it changes.
    pub fn notebooks_restored(&mut self) {
        self.notebooks_restored = true;
        self.remember_notebooks();
    }

    /// Write the open notebooks that have a file down for the next launch.
    /// An untitled one has nowhere to be reopened from.
    fn remember_notebooks(&self) {
        if !self.notebooks_restored {
            return;
        }
        let open: Vec<OpenDocument> = self
            .tabs
            .iter()
            .filter_map(|tab| {
                let notebook = tab.as_notebook()?;
                let path = notebook.path.clone()?;
                Some(OpenDocument::new(path, notebook.title.to_string()))
            })
            .collect();
        crate::workspace::notebook::remember(&open);
    }

    /// The `+` menu's "Open notebook…": a `.sql` file, from the system
    /// picker.
    pub fn pick_notebook_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(tr("notebook.picker.prompt").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                for path in paths {
                    if crate::workspace::notebook::is_notebook(&path) {
                        this.open_notebook(path, window, cx);
                    } else {
                        window.push_notification(
                            trf("notebook.picker.not_a_notebook", &[&path.to_string_lossy()]),
                            cx,
                        );
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Note an opening in the sidebar's recent-documents list, and let the
    /// sidebar know its document groups changed.
    fn note_recent(
        &self,
        path: &std::path::Path,
        kind: crate::workspace::recents::RecentKind,
        title: &str,
        cx: &mut Context<Self>,
    ) {
        crate::workspace::recents::add(path, kind, title);
        self.state
            .update(cx, |_, cx| cx.emit(crate::workspace::state::RecentsChanged));
    }

    /// Startup has reopened the remembered dashboards: from here on the
    /// open set is written whenever it changes, starting now.
    pub fn dashboards_restored(&mut self) {
        self.dashboards_restored = true;
        self.remember_dashboards();
    }

    /// The open query tabs as the next launch should get them back.
    fn query_tabs_state(&self, cx: &App) -> crate::workspace::query_tabs::QueryTabs {
        let mut state = crate::workspace::query_tabs::QueryTabs::default();
        for (index, tab) in self.tabs.iter().enumerate() {
            if let WorkspaceTab::Query(tab) = tab {
                if index == self.active {
                    state.active = Some(state.tabs.len());
                }
                state
                    .tabs
                    .push(crate::workspace::query_tabs::QueryTabState {
                        title: tab.title.to_string(),
                        sql: tab.editor.read(cx).value().to_string(),
                    });
            }
        }
        state
    }

    fn next_query_save(&self) -> (std::sync::Arc<std::sync::atomic::AtomicU64>, u64) {
        let revision = self.query_save_revision.clone();
        let ticket = revision
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            .wrapping_add(1);
        (revision, ticket)
    }

    /// Write the open query tabs down a moment from now, off the UI thread.
    /// Each call replaces the last one's pending write, so a burst of typing
    /// is one write.
    fn remember_query_tabs(&mut self, cx: &mut Context<Self>) {
        if !self.query_tabs_restored {
            return;
        }
        let (revision, ticket) = self.next_query_save();
        self._remember_query_tabs = Some(cx.spawn(async move |this, cx| {
            smol::Timer::after(std::time::Duration::from_millis(800)).await;
            let Ok(tabs) = this.update(cx, |this, cx| this.query_tabs_state(cx)) else {
                return;
            };
            smol::unblock(move || crate::workspace::query_tabs::remember(&tabs, &revision, ticket))
                .await;
        }));
    }

    /// Offer Stop once the run just started has gone on for `STOP_AFTER`. Most
    /// queries end well before, and a button that appears and vanishes in a
    /// blink reads as something having gone wrong.
    fn offer_stop_later(&mut self, cx: &mut Context<Self>) {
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

    /// Put back the query tabs the last run left open, in place of the
    /// welcome tab — unless something was typed into it already, when they
    /// go after it. Answers the index of the tab that was in front, when a
    /// query tab was, for the caller to bring forward once the remembered
    /// dashboards are open too.
    pub fn restore_query_tabs(
        &mut self,
        saved: crate::workspace::query_tabs::QueryTabs,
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
            // A title like "Query 7" must not come round again on a new tab.
            if let Some(number) =
                default_title_number(&saved_tab.title).and_then(|n| n.checked_add(1))
            {
                self.next_tab_id = self.next_tab_id.max(number);
            }
            tab.title = saved_tab.title.into();
            tab.editor
                .update(cx, |editor, cx| editor.set_value(saved_tab.sql, window, cx));
            self.tabs.push(WorkspaceTab::Query(tab));
        }
        let front = saved
            .active
            .and_then(|index| start.checked_add(index))
            .filter(|&index| index < self.tabs.len());
        self.active = front.unwrap_or(start).min(self.tabs.len() - 1);
        cx.notify();
        front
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

    /// Write the open dashboards down, so the next launch can put them back.
    fn remember_dashboards(&self) {
        if !self.dashboards_restored {
            return;
        }
        let open: Vec<OpenDocument> = self
            .tabs
            .iter()
            .filter_map(|tab| {
                tab.as_dashboard().map(|dashboard| {
                    OpenDocument::new(dashboard.path.clone(), dashboard.title.to_string())
                })
            })
            .collect();
        crate::workspace::spec::tabs::remember(&open);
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
            use gpui_kit::component::WindowExt;
            window.push_notification(tr("workspace.make_model.no_result"), cx);
        }
    }

    fn active_tab(&self) -> Option<&WorkspaceTab> {
        self.tabs.get(self.active)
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

    /// ⌘1–⌘9: tab `index`, or the last one when there are fewer.
    pub fn activate_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.tabs.len().saturating_sub(1);
        self.activate(index.min(last), window, cx);
    }

    /// Ctrl-Tab and Ctrl-Shift-Tab: the tab after the one in front, or
    /// before it, wrapping around either end.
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

    /// Re-run the active tab's dashboard if the catalog changed since it last
    /// ran (see `DashboardTab::stale`).
    fn refresh_stale_dashboard(&mut self, cx: &mut Context<Self>) {
        let active = self.active;
        if let Some(WorkspaceTab::Dashboard(tab)) = self.tabs.get_mut(active) {
            if std::mem::take(&mut tab.stale) {
                tab.host.update(cx, |dashboard, cx| dashboard.reload(cx));
            }
        }
    }

    pub fn add_query_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.new_tab_editor(window, cx);
        self.tabs.push(WorkspaceTab::Query(tab));
        self.active = self.tabs.len() - 1;
        self.editor_shown = true;
        self.remember_query_tabs(cx);
        cx.notify();
        self.focus_active_editor(window, cx);
    }

    /// A new query tab holding `sql`, in front — what `ducklocal open --sql`
    /// asks for. The SQL is the tab's own, not a history refill, so it never
    /// overwrites a tab someone is writing in.
    pub fn open_query_tab(
        &mut self,
        sql: String,
        title: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> u64 {
        let mut tab = self.new_tab_editor(window, cx);
        let id = tab.id;
        if let Some(title) = title.filter(|title| !title.trim().is_empty()) {
            tab.title = title.into();
        }
        tab.editor
            .update(cx, |editor, cx| editor.set_value(sql, window, cx));
        self.tabs.push(WorkspaceTab::Query(tab));
        self.active = self.tabs.len() - 1;
        self.editor_shown = true;
        self.remember_query_tabs(cx);
        cx.notify();
        self.focus_active_editor(window, cx);
        id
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

    /// The open tabs of `kind`, by id and title, in strip order: where a
    /// destination menu can send something.
    fn tabs_of(&self, kind: TabKind) -> Vec<(u64, SharedString)> {
        self.tabs
            .iter()
            .filter(|tab| tab.kind() == kind)
            .map(|tab| (tab.id(), tab.title().clone()))
            .collect()
    }

    /// Put `cells` at the end of a notebook — an open one, or a new one —
    /// bring it forward, and run the first SQL cell among them, so what came
    /// over shows what it showed where it came from.
    pub fn send_to_notebook(
        &mut self,
        to: Destination,
        cells: Vec<crate::workspace::notebook::Cell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cells.is_empty() {
            return;
        }
        if to == Destination::New {
            self.new_notebook(window, cx);
        }
        let id = match to {
            Destination::Tab(id) => id,
            Destination::New => match self.tabs.last() {
                Some(tab) => tab.id(),
                None => return,
            },
        };
        let Some(ix) = self.tabs.iter().position(|tab| tab.id() == id) else {
            return;
        };
        let Some(host) = self.tabs[ix].as_notebook().map(|tab| tab.host.clone()) else {
            return;
        };
        self.activate(ix, window, cx);
        host.update(cx, |notebook, cx| notebook.append_cells(cells, window, cx));
    }

    /// Add `.dash` blocks — `make(name)`, under a name built from `base` that
    /// the dashboard has free — to an open dashboard, as an unsaved edit in
    /// its source, or to a new `.dash` file, asked for where, and opened.
    pub fn send_to_dashboard(
        &mut self,
        to: Destination,
        base: &str,
        make: impl FnOnce(&str) -> String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = match to {
            Destination::Tab(id) => id,
            Destination::New => {
                // A file of its own: nothing else is named there yet.
                let text = make(base);
                self.new_dashboard_file(text, window, cx);
                return;
            }
        };
        let Some(ix) = self.tabs.iter().position(|tab| tab.id() == id) else {
            return;
        };
        let Some(host) = self.tabs[ix].as_dashboard().map(|tab| tab.host.clone()) else {
            return;
        };
        self.activate(ix, window, cx);
        let added = host.update(cx, |dashboard, cx| {
            dashboard.append_blocks(base, make, window, cx)
        });
        match added {
            Ok(()) => {
                window.push_notification(Notification::info(tr("notify.dash_blocks_added")), cx)
            }
            Err(error) => window.push_notification(Notification::error(error), cx),
        }
        cx.notify();
    }

    /// The `+` menu's "New dashboard…": a `.dash` file the system picker
    /// names, holding one text panel that says what to add, opened as a tab.
    /// A dashboard is a file from the start: its blocks are edited in it.
    pub fn new_dashboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = starter_dashboard(tr("dashboard.new.starter"));
        self.new_dashboard_file(text, window, cx);
    }

    /// "New dashboard…" in a destination menu: `text` as a `.dash` file the
    /// system picker names, then open as a tab.
    fn new_dashboard_file(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_new_path(
            &crate::workspace::ui::save_database::start_directory(),
            Some(tr("dashboard.new.suggested_name")),
        );
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else {
                return;
            };
            let path = if crate::workspace::spec::tabs::is_spec(&path) {
                path
            } else {
                path.with_extension(crate::workspace::spec::tabs::EXTENSION)
            };
            let written = path.clone();
            let result = smol::unblock(move || std::fs::write(&written, text)).await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(()) => this.open_dashboard(path, window, cx),
                Err(e) => window.push_notification(
                    Notification::error(trf(
                        "dashboard.save_failed",
                        &[&path.to_string_lossy(), &e.to_string()],
                    )),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    /// The `+` menu's "Open dashboard…": a `.dash` file, from the system
    /// picker. Anything else is refused with a note, not opened as data.
    pub fn pick_dashboard_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                if crate::workspace::spec::tabs::is_spec(&path) {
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

    /// The notebooks and dashboards holding edits their files do not, as
    /// (tab id, title): what quitting or closing the window would lose.
    pub fn unsaved_documents(&self, cx: &App) -> Vec<(u64, String)> {
        self.tabs
            .iter()
            .filter(|tab| tab.is_dirty(cx))
            .map(|tab| (tab.id(), tab.title().to_string()))
            .collect()
    }

    /// Bring the tab with this id to the front, if it is still open.
    pub fn show_tab(&mut self, tab_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.tabs.iter().position(|tab| tab.id() == tab_id) {
            self.activate_tab(index, window, cx);
        }
    }

    /// ⌘W and the File menu: the tab in front, asking first if it holds
    /// unsaved edits, the way the tab's own close button does.
    pub fn close_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(self.active) {
            self.close_tab(tab.id(), window, cx);
        }
    }

    fn close_tab(&mut self, tab_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() <= 1 {
            return;
        }
        let Some(ix) = self.tabs.iter().position(|tab| tab.id() == tab_id) else {
            return;
        };
        // A document with unsaved edits asks first; everything else closes.
        if self.tabs[ix].is_dirty(cx) {
            self.confirm_close_dashboard(tab_id, window, cx);
            return;
        }
        self.close_tab_confirmed(tab_id, window, cx);
    }

    fn close_tab_confirmed(&mut self, tab_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() <= 1 {
            return;
        }
        let Some(ix) = self.tabs.iter().position(|tab| tab.id() == tab_id) else {
            return;
        };
        self.tabs.remove(ix);
        self.active = active_after_close(self.active, ix, self.tabs.len());
        self.refresh_stale_dashboard(cx);
        self.remember_dashboards();
        self.remember_notebooks();
        self.remember_query_tabs(cx);
        cx.notify();
        self.focus_active_editor(window, cx);
    }

    /// The tab menu's "Close others" and "Close tabs to the right": every tab
    /// `which` picks, apart from dashboards holding unsaved edits, which stay
    /// open rather than ask once each. The tab the menu was opened on ends
    /// up in front.
    fn close_tabs_except(
        &mut self,
        keep: u64,
        which: impl Fn(usize, usize) -> bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(anchor) = self.tabs.iter().position(|tab| tab.id() == keep) else {
            return;
        };
        let mut kept_dirty = 0;
        let doomed: Vec<u64> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|&(index, _)| index != anchor && which(index, anchor))
            .filter_map(|(_, tab)| {
                if tab.is_dirty(cx) {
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
        if let Some(index) = self.tabs.iter().position(|tab| tab.id() == keep) {
            self.activate(index, window, cx);
        }
        if kept_dirty > 0 {
            window.push_notification(
                trf("workspace.close.kept_unsaved", &[&kept_dirty.to_string()]),
                cx,
            );
        }
    }

    /// Move the tab `tab_id` to where the tab at `to` is, as a drag along the
    /// strip does; the tab in front stays in front.
    fn move_tab(&mut self, tab_id: u64, to: usize, cx: &mut Context<Self>) {
        let Some(from) = self.tabs.iter().position(|tab| tab.id() == tab_id) else {
            return;
        };
        let to = to.min(self.tabs.len() - 1);
        if from == to {
            return;
        }
        let active = self.tabs[self.active].id();
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = self
            .tabs
            .iter()
            .position(|tab| tab.id() == active)
            .unwrap_or(to);
        self.remember_dashboards();
        self.remember_notebooks();
        self.remember_query_tabs(cx);
        cx.notify();
    }

    /// Closing a dashboard or notebook that holds unsaved edits: save and
    /// close, close without saving, or stay.
    fn confirm_close_dashboard(
        &mut self,
        tab_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(title) = self
            .tabs
            .iter()
            .find(|tab| tab.id() == tab_id)
            .map(|tab| tab.title().to_string())
        else {
            return;
        };
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .title(tr("dashboard.close_unsaved.title"))
                .w(crate::workspace::ui::scale::design(420.))
                .child(
                    div()
                        .text_sm()
                        .child(trf("dashboard.close_unsaved.body", &[&title])),
                )
                .footer(
                    DialogFooter::new()
                        .gap_2()
                        .child(
                            Button::new("cancel")
                                .outline()
                                .label(tr("common.cancel"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("discard")
                                .danger()
                                .label(tr("dashboard.close_unsaved.discard"))
                                .on_click({
                                    let view = view.clone();
                                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                        window.close_dialog(cx);
                                        if let Some(view) = view.upgrade() {
                                            view.update(cx, |this, cx| {
                                                this.close_tab_confirmed(tab_id, window, cx);
                                            });
                                        }
                                    }
                                }),
                        )
                        .child(
                            Button::new("save-and-close")
                                .primary()
                                .label(tr("dashboard.close_unsaved.save_close"))
                                .on_click({
                                    let view = view.clone();
                                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                        window.close_dialog(cx);
                                        if let Some(view) = view.upgrade() {
                                            view.update(cx, |this, cx| {
                                                // A failed or cancelled save
                                                // keeps the tab: closing now
                                                // would lose the edits the
                                                // dialog promised to keep.
                                                this.save_tab(tab_id, true, window, cx);
                                            });
                                        }
                                    }
                                }),
                        ),
                )
        });
    }

    /// Save the dashboard tab's source back to its file; `false` — with the
    /// reason notified — when the write failed.
    fn save_dashboard(&mut self, tab_id: u64, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(host) = self
            .tabs
            .iter()
            .find(|tab| tab.id() == tab_id)
            .and_then(|tab| tab.as_dashboard())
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

    /// ⌘S saves the active dashboard's source or notebook, or a query tab's
    /// SQL to a `.sql` file.
    fn save_spec_action(&mut self, _: &SaveSpec, window: &mut Window, cx: &mut Context<Self>) {
        match self.tabs.get(self.active) {
            Some(WorkspaceTab::Query(_)) => self.save_query_as_sql(window, cx),
            Some(tab) => {
                let tab_id = tab.id();
                self.save_tab(tab_id, false, window, cx);
            }
            None => {}
        }
    }

    /// Write the active query tab's whole text to a `.sql` file the user
    /// names in the save panel, which starts on the tab's title.
    fn save_query_as_sql(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active).and_then(WorkspaceTab::as_query) else {
            return;
        };
        let sql = tab.editor.read(cx).value().to_string();
        let name = sql_file_name(&tab.title);
        let rx = cx.prompt_for_new_path(
            &crate::workspace::ui::save_database::start_directory(),
            Some(&name),
        );
        cx.spawn_in(window, async move |_, cx| {
            let Ok(Ok(Some(path))) = rx.await else {
                return;
            };
            let shown = path.to_string_lossy().into_owned();
            let result = smol::unblock(move || std::fs::write(&path, sql)).await;
            cx.update(|window, cx| match result {
                Ok(()) => window.push_notification(trf("notify.query_saved", &[&shown]), cx),
                Err(e) => window.push_notification(
                    Notification::error(trf("notify.query_save_failed", &[&shown, &e.to_string()])),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    /// Save a dashboard's source or a notebook's cells, then close the tab
    /// when `close` asks and the save went through. An untitled notebook asks
    /// where to save first, so its close waits for the answer.
    fn save_tab(&mut self, tab_id: u64, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter().find(|tab| tab.id() == tab_id) else {
            return;
        };
        match tab {
            WorkspaceTab::Query(_) => {}
            WorkspaceTab::Dashboard(_) => {
                if self.save_dashboard(tab_id, window, cx) && close {
                    self.close_tab_confirmed(tab_id, window, cx);
                }
            }
            WorkspaceTab::Notebook(tab) => {
                let host = tab.host.clone();
                let view = cx.entity().downgrade();
                host.update(cx, |notebook, cx| {
                    notebook.save(window, cx, move |window, cx| {
                        if close {
                            view.update(cx, |this, cx| {
                                this.close_tab_confirmed(tab_id, window, cx)
                            })
                            .ok();
                        }
                    })
                });
            }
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
    fn active_sql(&mut self, cx: &App) -> Option<ActiveQuery> {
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
        let range = run_range(&text, selected);
        let sql = text[range.clone()].to_string();
        (!sql.trim().is_empty()).then(|| ActiveQuery {
            sql,
            offset: range.start,
            squiggles: tab.error_squiggles.clone(),
            fill: tab.error_fill.clone(),
            results: tab.results.clone(),
        })
    }

    /// Put an editor over the title of the tab at `index`, as a double-click
    /// on it does. Enter or clicking away keeps the new title; Escape keeps
    /// the old one.
    fn start_rename(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let tab_id = tab.id();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(tab.title().clone()));
        input.update(cx, |state, cx| state.select_all(window, cx));
        input.read(cx).focus_handle(cx).focus(window, cx);
        self._rename_subscription = Some(cx.subscribe_in(
            &input,
            window,
            move |this, _, event: &InputEvent, _, cx| match event {
                InputEvent::PressEnter { .. } | InputEvent::Blur => this.commit_rename(cx),
                _ => {}
            },
        ));
        self.renaming = Some((tab_id, input));
        cx.notify();
    }

    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some((tab_id, input)) = self.renaming.take() else {
            return;
        };
        self._rename_subscription = None;
        let title = input.read(cx).value().trim().to_string();
        if let Some(index) = self.tabs.iter().position(|tab| tab.id() == tab_id) {
            self.rename_tab(index, &title, cx);
        }
        cx.notify();
    }

    fn cancel_rename(&mut self, cx: &mut Context<Self>) {
        self.renaming = None;
        self._rename_subscription = None;
        cx.notify();
    }

    /// Rename the tab at `index`; an empty title falls back to the tab's own
    /// name.
    fn rename_tab(&mut self, index: usize, title: &str, cx: &mut Context<Self>) {
        let default_title = self.tabs.get(index).map(|tab| match tab {
            WorkspaceTab::Query(tab) => trf("workspace.tab.default_title", &[&tab.id.to_string()]),
            WorkspaceTab::Dashboard(tab) => crate::workspace::spec::tabs::title_for(&tab.path),
            WorkspaceTab::Notebook(tab) => match &tab.path {
                Some(path) => crate::workspace::notebook::title_for(path),
                None => tr("notebook.untitled").to_string(),
            },
        });
        let Some(tab) = self.tabs.get_mut(index) else {
            return;
        };
        let fallback = default_title.unwrap_or_default();
        let title = if title.is_empty() {
            fallback
        } else {
            title.to_string()
        };
        match tab {
            WorkspaceTab::Query(tab) => tab.title = title.into(),
            WorkspaceTab::Dashboard(tab) => tab.title = title.into(),
            WorkspaceTab::Notebook(tab) => tab.title = title.into(),
        }
        self.remember_dashboards();
        self.remember_notebooks();
        self.remember_query_tabs(cx);
        cx.notify();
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
        self.run_active(window, cx);
    }

    /// Keep the active query tab's selection as the pointer goes down on
    /// the toolbar, before the press moves focus to a button.
    fn note_toolbar_press(&mut self, cx: &App) {
        self.toolbar_press = self
            .tabs
            .get(self.active)
            .and_then(WorkspaceTab::as_query)
            .map(|tab| (tab.id, tab.editor.read(cx).selected_range()));
    }

    pub(crate) fn run_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                        this.run_targets.consent();
                        this.run_active(window, cx);
                    })
                    .ok();
                },
                window,
                cx,
            );
            return;
        }
        let Some(query) = self.active_sql(cx) else {
            return;
        };
        let place = self.run_targets.current.clone();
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
        let state = self.state.clone();
        cx.spawn_in(window, async move |this, cx| {
            let run_sql = sql.clone();
            let executed =
                smol::unblock(move || crate::workspace::ui::run::execute_on(&place, &run_sql))
                    .await;

            this.update_in(cx, move |this, window, cx| {
                this.running = false;
                this.running_remote = false;
                if let Some((ix, Err(error))) = executed.primary() {
                    let range = executed.script.steps[ix].piece.range.clone();
                    Self::mark_sql_error(&query, range, error, cx);
                }
                let execution = executed.script.execution.clone();
                let steps = executed.publish(&state, &sql, cx);
                let placement = crate::workspace::ui::run::placement(&state, &sql, cx);
                query.results.update(cx, |results, cx| {
                    results.set_script(steps, sql.clone(), window, cx);
                    results.set_provenance(Some(execution), placement, cx);
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn format_active(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active).and_then(WorkspaceTab::as_query) else {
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

    /// Underline the span a failed run's error named in the query's editor;
    /// see `run::mark_sql_error`.
    fn mark_sql_error(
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

    fn explain_active(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let Some(query) = self.active_sql(cx) else {
            return;
        };
        self.explaining = true;
        query.squiggles.clear(cx);
        query.fill.clear(cx);
        query
            .results
            .update(cx, |results, cx| results.set_running(cx));
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let explain_sql = query.sql.clone();
            let result = smol::unblock(move || crate::compute::query::explain(&explain_sql)).await;
            this.update_in(cx, move |this, window, cx| {
                this.explaining = false;
                if let Err(error) = &result {
                    Self::mark_sql_error(&query, 0..query.sql.len(), error, cx);
                }
                query.results.update(cx, |results, cx| {
                    results.set_explain(result, window, cx);
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Whether the window connection is already running something of ours.
    pub(crate) fn busy(&self) -> bool {
        self.running || self.explaining || self.profiling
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

    fn profile_active(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let Some(query) = self.active_sql(cx) else {
            return;
        };
        self.profiling = true;
        self.offer_stop_later(cx);
        query.squiggles.clear(cx);
        query.fill.clear(cx);
        query
            .results
            .update(cx, |results, cx| results.set_running(cx));
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let profile_sql = query.sql.clone();
            let result = smol::unblock(move || crate::compute::query::profile(&profile_sql)).await;
            this.update_in(cx, move |this, window, cx| {
                this.profiling = false;
                if let Err(error) = &result {
                    Self::mark_sql_error(&query, 0..query.sql.len(), error, cx);
                }
                query.results.update(cx, |results, cx| {
                    results.set_profile(result, window, cx);
                });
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
        TabBar::new("query-tabs")
            .small()
            .selected_index(self.active)
            .on_click(cx.listener(|this, ix, window, cx| {
                this.activate(*ix, window, cx);
            }))
            .children(self.tabs.iter().enumerate().map(|(index, tab)| {
                let tab_id = tab.id();
                let title = tab.title().clone();
                let editor = renaming
                    .as_ref()
                    .filter(|(id, _)| *id == tab_id)
                    .map(|(_, input)| input.clone());
                // Same-titled tabs say which folder they came from, muted,
                // so the label still reads as the title first.
                let hint = duplicates
                    .contains(&title.as_ref())
                    .then(|| tab.disambiguator())
                    .flatten();
                // The glyph and the label share the tab's padded content.
                // `prefix` would sit outside that padding — flush against the
                // previous tab's close button, and a gap away from its own
                // label — so the glyph reads as the wrong tab's.
                let glyph = tab.kind().glyph();
                // A dashboard shows a dot while its source buffer holds edits
                // the file does not.
                let dirty = tab.is_dirty(cx);
                // An agent at work on a dashboard in another tab shows on
                // that tab, so the person knows where to look.
                let agent_here = tab
                    .as_dashboard()
                    .is_some_and(|dashboard| dashboard.host.read(cx).has_presence());
                let dragged = DraggedTab {
                    id: tab_id,
                    title: title.clone(),
                    glyph,
                };
                Tab::new()
                    .aria_label(title.clone())
                    // Drag a tab along the strip to move it. The drop lands
                    // it where the tab it is dropped on was.
                    .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                    .drag_over::<DraggedTab>(|style, _, _, cx| style.bg(cx.theme().drop_target))
                    .on_drop(cx.listener(move |this, dragged: &DraggedTab, _, cx| {
                        this.move_tab(dragged.id, index, cx);
                    }))
                    // A middle click closes the tab, as in a browser; it asks
                    // first about unsaved edits, like the × does.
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
                                // The editor takes the label's place, sized
                                // like it, so the strip does not jump.
                                Some(input) => this.child(
                                    div()
                                        .w(crate::workspace::ui::scale::design(rename_width(
                                            &input, cx,
                                        )))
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
                                        .tooltip(|window, cx| {
                                            gpui_kit::component::tooltip::Tooltip::new(tr(
                                                "workspace.rename.tooltip",
                                            ))
                                            .build(window, cx)
                                        })
                                        .on_click(cx.listener(
                                            move |this, event: &ClickEvent, window, cx| {
                                                if event.click_count() == 2 {
                                                    this.start_rename(index, window, cx);
                                                }
                                            },
                                        )),
                                ),
                            })
                            .when_some(hint, |this, hint| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(hint),
                                )
                            })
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
                                    this.child(
                                        div()
                                            .size_1p5()
                                            .rounded_full()
                                            .bg(crate::workspace::ui::palette::presence(cx)),
                                    )
                                })
                                .when(dirty, |this| {
                                    this.child(
                                        div().size_1p5().rounded_full().bg(cx.theme().warning),
                                    )
                                })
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
                    .dropdown_menu(move |menu, _window, _cx| {
                        let new_query = view.clone();
                        let new_notebook = view.clone();
                        let new_dashboard = view.clone();
                        // Only what is new: opening a file is the title bar's
                        // Open menu. Each entry wears the glyph its tab will
                        // wear.
                        menu.item(
                            PopupMenuItem::new(tr("workspace.new_query"))
                                .icon(TabKind::Query.glyph())
                                .on_click(move |_, window, cx| {
                                    if let Some(view) = new_query.upgrade() {
                                        view.update(cx, |this, cx| this.add_query_tab(window, cx));
                                    }
                                }),
                        )
                        .item(
                            PopupMenuItem::new(tr("workspace.new_notebook"))
                                .icon(TabKind::Notebook.glyph())
                                .on_click(move |_, window, cx| {
                                    if let Some(view) = new_notebook.upgrade() {
                                        view.update(cx, |this, cx| this.new_notebook(window, cx));
                                    }
                                }),
                        )
                        .item(
                            PopupMenuItem::new(tr("workspace.new_dashboard"))
                                .icon(TabKind::Dashboard.glyph())
                                .on_click(move |_, window, cx| {
                                    if let Some(view) = new_dashboard.upgrade() {
                                        view.update(cx, |this, cx| this.new_dashboard(window, cx));
                                    }
                                }),
                        )
                    })
            })
    }

    fn render_toolbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        match self.active_tab() {
            Some(WorkspaceTab::Dashboard(_)) => {
                self.render_dashboard_toolbar(cx).into_any_element()
            }
            Some(WorkspaceTab::Notebook(_)) => self.render_notebook_toolbar(cx).into_any_element(),
            _ => self.render_query_toolbar(cx).into_any_element(),
        }
    }

    /// A notebook's toolbar: run the selected cell or every cell, stop, add
    /// cells, and save — with the file it is, or "not saved yet".
    fn render_notebook_toolbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(tab) = self.active_tab().and_then(WorkspaceTab::as_notebook) else {
            return div().into_any_element();
        };
        let host = tab.host.clone();
        let notebook = host.read(cx);
        let running = notebook.is_running();
        let broken = notebook.has_load_error();
        let dirty = notebook.is_dirty(cx);
        let untitled = tab.path.is_none();
        let path = tab
            .path
            .as_ref()
            .map(|path| path.to_string_lossy().to_string())
            .unwrap_or_else(|| tr("notebook.not_saved").to_string());
        let tab_id = tab.id;
        let on_host = |f: fn(&mut Notebook, &mut Window, &mut Context<Notebook>)| {
            let host = host.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                host.update(cx, |notebook, cx| f(notebook, window, cx));
            }
        };

        h_flex()
            .w_full()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("notebook-run")
                    .primary()
                    .small()
                    .icon(IconName::Play)
                    .label(tr("workspace.run"))
                    .disabled(broken)
                    .tooltip_with_action(
                        tr("notebook.run.tooltip"),
                        &RunQuery,
                        Some(WORKSPACE_KEY_CONTEXT),
                    )
                    .on_click(on_host(|notebook, window, cx| {
                        notebook.run_selected(window, cx)
                    })),
            )
            .child(
                Button::new("notebook-run-all")
                    .outline()
                    .small()
                    .icon(AssetIcon::FastForward)
                    .label(tr("notebook.run_all"))
                    .loading(running)
                    .disabled(broken || running)
                    .tooltip(tr("notebook.run_all.tooltip"))
                    .on_click(on_host(|notebook, window, cx| notebook.run_all(window, cx))),
            )
            .when(running, |this| {
                this.child(
                    Button::new("notebook-stop")
                        .outline()
                        .small()
                        .icon(AssetIcon::CircleStop)
                        .label(tr("workspace.stop"))
                        .tooltip(tr("notebook.stop.tooltip"))
                        .on_click(on_host(|notebook, _, cx| notebook.stop(cx))),
                )
            })
            .child({
                let notebook = host.downgrade();
                Button::new("notebook-add")
                    .ghost()
                    .small()
                    .icon(IconName::Plus)
                    .tooltip(tr("notebook.add.tooltip"))
                    .disabled(broken)
                    .dropdown_menu(move |menu, _, _| {
                        crate::workspace::ui::notebook::add_cell_menu(menu, notebook.clone(), None)
                    })
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(path),
            )
            .child({
                let host = host.downgrade();
                let at = tab.path.clone();
                Button::new("notebook-export")
                    .ghost()
                    .small()
                    .icon(gpui_kit::assets::IconName::Share)
                    .label(tr("notebook.export"))
                    .dropdown_caret(true)
                    .disabled(broken)
                    .dropdown_menu(move |menu, _, _| {
                        use crate::workspace::notebook::export::Format;
                        [
                            (Format::Html, "notebook.export.html"),
                            (Format::Report, "notebook.export.report"),
                            (Format::Ipynb, "notebook.export.ipynb"),
                            (Format::Markdown, "notebook.export.markdown"),
                        ]
                        .into_iter()
                        .fold(menu, |menu, (format, label)| {
                            let host = host.clone();
                            let at = at.clone();
                            menu.item(PopupMenuItem::new(tr(label)).on_click(
                                move |_, window, cx| {
                                    if let Some(host) = host.upgrade() {
                                        export_notebook(&host, at.as_deref(), format, window, cx);
                                    }
                                },
                            ))
                        })
                    })
            })
            .child(
                Button::new("notebook-save")
                    .outline()
                    .small()
                    .icon(AssetIcon::Save)
                    .tooltip_with_action(
                        tr("notebook.save.tooltip"),
                        &SaveSpec,
                        Some(WORKSPACE_KEY_CONTEXT),
                    )
                    .disabled(broken || !(dirty || untitled))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.save_tab(tab_id, false, window, cx);
                    })),
            )
            .into_any_element()
    }

    /// The Open menu's "Connect Athena…": ask for a workgroup, then keep
    /// it and pick it, which puts the target button beside Run.
    fn connect_athena(
        &mut self,
        _: &crate::workspace::ui::ConnectAthena,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !crate::compute::execution::Place::remote_offered() {
            return;
        }
        let view = cx.entity().downgrade();
        crate::workspace::ui::run_target::open_add_dialog(
            move |place, _, cx| {
                view.update(cx, |this, cx| {
                    this.run_targets.add(place);
                    cx.notify();
                })
                .ok();
            },
            window,
            cx,
        );
    }

    /// The button beside Run that says, and picks, where the query runs.
    fn render_run_target(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::workspace::ui::run_target;
        let targets = self.run_targets.clone();
        let view = cx.entity().downgrade();
        Button::new("run-target")
            .outline()
            .small()
            .label(run_target::label(&targets.current))
            .dropdown_caret(true)
            .tooltip(tr("workspace.target.tooltip"))
            .dropdown_menu(move |menu, _, _| {
                let pick = {
                    let view = view.clone();
                    move |place, _: &mut Window, cx: &mut App| {
                        view.update(cx, |this, cx| {
                            this.run_targets.pick(place);
                            cx.notify();
                        })
                        .ok();
                    }
                };
                let forget = {
                    let view = view.clone();
                    move |place, _: &mut Window, cx: &mut App| {
                        view.update(cx, |this, cx| {
                            this.run_targets.forget(&place);
                            cx.notify();
                        })
                        .ok();
                    }
                };
                run_target::menu_items(&targets, pick, forget)
                    .into_iter()
                    .fold(menu, |menu, item| menu.item(item))
            })
    }

    fn render_query_toolbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            // In the capture phase, so it runs before a button takes the
            // press and the focus.
            .capture_any_mouse_down(cx.listener(|this, _, _, cx| this.note_toolbar_press(cx)))
            .w_full()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .relative()
                    .child(
                        Button::new("run-query")
                            .primary()
                            .small()
                            .icon(IconName::Play)
                            .label(tr("workspace.run"))
                            .loading(self.running)
                            // The shortcut lives in the tooltip, where the
                            // other buttons keep theirs.
                            .tooltip_with_action(
                                tr("workspace.run.tooltip"),
                                &RunQuery,
                                Some(WORKSPACE_KEY_CONTEXT),
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.run_active(window, cx);
                            })),
                    )
                    .child(crate::workspace::ui::tour::anchor(
                        crate::workspace::ui::tour::Target::Run,
                    )),
            )
            // Only once a remote target is connected: until then every query
            // runs here and there is nothing to choose.
            .when(!self.run_targets.known.is_empty(), |this| {
                this.child(self.render_run_target(cx))
            })
            // An accidental cross join can run for minutes; this ends it
            // rather than leaving the only way out to quit the app. It stops
            // the window's connection, which a remote run is not on.
            .when(
                (self.running || self.profiling) && self.stop_offered && !self.running_remote,
                |this| {
                    this.child(
                        Button::new("stop-query")
                            .outline()
                            .small()
                            .icon(AssetIcon::CircleStop)
                            .label(tr("workspace.stop"))
                            .tooltip_with_action(tr("workspace.stop.tooltip"), &StopQuery, None)
                            .on_click(|_, _, _| crate::compute::db::interrupt()),
                    )
                },
            )
            .child(
                Button::new("format-sql")
                    .ghost()
                    .small()
                    .icon(AssetIcon::WandSparkles)
                    .tooltip(tr("workspace.format.tooltip"))
                    .on_click(cx.listener(Self::format_active)),
            )
            .child(
                Button::new("explain-sql")
                    .ghost()
                    .small()
                    .icon(AssetIcon::ListTree)
                    .loading(self.explaining)
                    // Explain and Profile ask the window's own connection,
                    // which would describe a plan the remote target does not
                    // run.
                    .disabled(!self.run_targets.current.is_local())
                    .tooltip(if self.run_targets.current.is_local() {
                        tr("workspace.explain.tooltip")
                    } else {
                        tr("workspace.target.local_only")
                    })
                    .on_click(cx.listener(Self::explain_active)),
            )
            .child(
                Button::new("profile-sql")
                    .ghost()
                    .small()
                    .icon(AssetIcon::Gauge)
                    .loading(self.profiling)
                    .disabled(!self.run_targets.current.is_local())
                    .tooltip(if self.run_targets.current.is_local() {
                        tr("workspace.profile.tooltip")
                    } else {
                        tr("workspace.target.local_only")
                    })
                    .on_click(cx.listener(Self::profile_active)),
            )
            .child(
                Button::new("save-sql")
                    .ghost()
                    .small()
                    .icon(AssetIcon::Save)
                    .tooltip_with_action(
                        tr("workspace.save_sql.tooltip"),
                        &SaveSpec,
                        Some(WORKSPACE_KEY_CONTEXT),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.save_query_as_sql(window, cx);
                    })),
            )
    }

    /// What a dashboard tab's toolbar says instead: which spec this is, a
    /// toggle between the rendered dashboard and the spec's source, and a
    /// reload that re-reads it and re-runs its queries.
    fn render_dashboard_toolbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let (path, host, running, showing_source, dirty) = match self.active_tab() {
            Some(WorkspaceTab::Dashboard(tab)) => (
                Some(tab.path.clone()),
                Some(tab.host.clone()),
                tab.host.read(cx).is_running(),
                tab.host.read(cx).is_showing_source(),
                tab.host.read(cx).is_dirty(cx),
            ),
            _ => (None, None, false, false, false),
        };
        let fetched_at = host.as_ref().and_then(|host| host.read(cx).fetched_at());
        let (host_for_share, path_for_share) = (host.clone(), path.clone());

        h_flex()
            .w_full()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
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
                    .children(path.as_ref().map(|path| path.to_string_lossy().to_string())),
            )
            // How old the numbers are, beside the button that renews them;
            // the source view shows the text, not the data.
            .when_some(fetched_at.filter(|_| !showing_source), |this, at| {
                let clock = chrono::DateTime::<chrono::Local>::from(at)
                    .format("%H:%M:%S")
                    .to_string();
                this.child(
                    div()
                        .id("dashboard-updated")
                        .flex_none()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(updated_text(at))
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(trf(
                                "dashboard.updated.tooltip",
                                &[&clock],
                            ))
                            .build(window, cx)
                        }),
                )
            })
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
                        if let Some(tab_id) = this
                            .tabs
                            .get(this.active)
                            .and_then(WorkspaceTab::as_dashboard)
                            .map(|tab| tab.id)
                        {
                            this.save_dashboard(tab_id, window, cx);
                        }
                    })),
            )
            .child(
                Button::new("dashboard-source")
                    .outline()
                    .small()
                    .icon(if showing_source {
                        AssetIcon::ChartNoAxesColumn
                    } else {
                        AssetIcon::Code
                    })
                    // The icon is the button's only word: the tooltip says
                    // which way it goes.
                    .tooltip(if showing_source {
                        tr("dashboard.source.back")
                    } else {
                        tr("dashboard.source.tooltip")
                    })
                    .when_some(host.clone(), |this, host| {
                        this.on_click(cx.listener(move |_, _, _, cx| {
                            host.update(cx, |dashboard, cx| dashboard.toggle_source(cx));
                        }))
                    }),
            )
            .child(
                // Icon-only like its neighbours; the formats are in its menu,
                // HTML first and the room for more below it.
                Button::new("dashboard-share")
                    .outline()
                    .small()
                    .icon(AssetIcon::Share)
                    .tooltip(tr("dashboard.share.tooltip"))
                    .disabled(running || showing_source)
                    .dropdown_menu(move |menu, _, _| {
                        let (host, path) = (host_for_share.clone(), path_for_share.clone());
                        menu.item(
                            PopupMenuItem::new(tr("dashboard.share.html"))
                                .icon(AssetIcon::FileCode)
                                .on_click(move |_, window, cx| {
                                    if let Some((host, path)) = host.as_ref().zip(path.as_ref()) {
                                        export_dashboard_html(host, path, window, cx);
                                    }
                                }),
                        )
                    }),
            )
            .child(
                Button::new("dashboard-reload")
                    .outline()
                    .small()
                    .icon(IconName::RotateCw)
                    .loading(running)
                    .tooltip(tr("dashboard.reload.tooltip"))
                    .when_some(host, |this, host| {
                        this.on_click(cx.listener(move |_, _, _, cx| {
                            host.update(cx, |dashboard, cx| dashboard.reload(cx));
                        }))
                    }),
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
            .on_action(cx.listener(Self::connect_athena))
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

impl Workspace {
    /// The tab's own region: a query is an editor over its results, and a
    /// dashboard is the view itself, with nothing split off below it.
    fn render_region(&mut self) -> AnyElement {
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
                            .child(resizable_panel().child(div().size_full().when_some(
                                editor,
                                |this, editor| {
                                    crate::workspace::ui::editor_keys::tab_accepts_completion(
                                        this, &editor,
                                    )
                                    .child(Editor::new(&editor).h(relative(1.)).bordered(false))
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

/// The in-place title editor's width: the title's, give or take, so the tab
/// barely changes size when it turns editable.
fn rename_width(input: &Entity<InputState>, cx: &App) -> f32 {
    let chars = input.read(cx).value().chars().count() as f32;
    (chars * 8. + 24.).clamp(64., 240.)
}

/// Ask where, beside the spec by default, and write the dashboard there as
/// one HTML page. The page is rendered before the panel opens, so what is
/// saved is what was on screen when the button was pressed.
/// The toolbar's "updated" line: how long ago the dashboard's data was read,
/// in the coarse steps a glance wants.
fn updated_text(at: std::time::SystemTime) -> String {
    let minutes = at.elapsed().map(|d| d.as_secs() / 60).unwrap_or(0);
    match minutes {
        0 => tr("dashboard.updated.just_now").to_string(),
        1..=59 => trf("dashboard.updated.minutes", &[&minutes.to_string()]),
        _ => trf("dashboard.updated.hours", &[&(minutes / 60).to_string()]),
    }
}

fn export_dashboard_html(
    host: &Entity<crate::workspace::spec::view::Dashboard>,
    spec_path: &std::path::Path,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(page) = host.read(cx).export_html() else {
        window.push_notification(
            Notification::warning(tr("dashboard.export_html.not_ready")),
            cx,
        );
        return;
    };
    let directory = spec_path
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let name = spec_path
        .file_stem()
        .map(|stem| format!("{}.html", stem.to_string_lossy()))
        .unwrap_or_else(|| "dashboard.html".to_string());
    save_export(page, directory, name, window, cx);
}

/// The notebook toolbar's Export: the notebook as `format`, to a file the
/// system picker names, beside the notebook by default.
fn export_notebook(
    host: &Entity<Notebook>,
    notebook_path: Option<&std::path::Path>,
    format: crate::workspace::notebook::export::Format,
    window: &mut Window,
    cx: &mut App,
) {
    let contents = host.read(cx).export(format, cx);
    let directory = notebook_path
        .and_then(std::path::Path::parent)
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(crate::workspace::ui::save_database::start_directory);
    let stem = notebook_path
        .and_then(std::path::Path::file_stem)
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "notebook".to_string());
    let suffix = match format {
        crate::workspace::notebook::export::Format::Report => "-report",
        _ => "",
    };
    let name = format!("{stem}{suffix}.{}", format.extension());
    save_export(contents, directory, name, window, cx);
}

/// Write `contents` where the system picker says, starting in `directory`
/// with `name`, and say how it went.
fn save_export(
    contents: String,
    directory: std::path::PathBuf,
    name: String,
    window: &mut Window,
    cx: &mut App,
) {
    let page = contents;
    let rx = cx.prompt_for_new_path(&directory, Some(&name));
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(path))) = rx.await else {
                return;
            };
            let written = {
                let path = path.clone();
                smol::unblock(move || std::fs::write(&path, page)).await
            };
            cx.update(move |window, cx| {
                let shown = crate::storage::files::compact_home(&path.to_string_lossy());
                match written {
                    Ok(()) => window.push_notification(
                        Notification::info(trf("dashboard.export_html.done", &[&shown])),
                        cx,
                    ),
                    Err(e) => window.push_notification(
                        Notification::error(trf("dashboard.export_html.failed", &[&e.to_string()])),
                        cx,
                    ),
                }
            })
            .ok();
        })
        .detach();
}

/// The part of the editor's `text` that Run, Explain and Profile act on:
/// the selection when it holds more than blanks, so one statement of a
/// longer script runs by itself, and the whole text otherwise.
fn run_range(text: &str, selected: std::ops::Range<usize>) -> std::ops::Range<usize> {
    match text.get(selected.clone()) {
        Some(part) if !part.trim().is_empty() => selected,
        _ => 0..text.len(),
    }
}

/// The save panel's starting name for a query tab titled `title`: the title
/// with what Windows refuses in a file name replaced, and `.sql` added.
fn sql_file_name(title: &str) -> String {
    let stem: String = title
        .trim()
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let stem = stem.trim_end_matches(['.', ' ']);
    let stem = if stem.is_empty() { "query" } else { stem };
    if stem.to_ascii_lowercase().ends_with(".sql") {
        stem.to_string()
    } else {
        format!("{stem}.sql")
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::Opened as _;
    // Deliberately not `use super::*`: that pulls in `gpui_kit::*`, whose
    // `test` macro shadows the built-in `#[test]`.
    use super::{
        active_after_close, default_title_number, duplicate_titles, editor_target, parent_name,
        run_range, sql_file_name, starter_dashboard, EditorTarget, TabKind,
    };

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
    fn a_selection_runs_by_itself_and_blanks_run_everything() {
        let text = "SELECT 1;\nSELECT 2;\n";
        assert_eq!(run_range(text, 10..19), 10..19);
        assert_eq!(&text[run_range(text, 10..19)], "SELECT 2;");
        // A caret, or a selection of nothing but blanks, is not a choice.
        assert_eq!(run_range(text, 4..4), 0..text.len());
        assert_eq!(run_range(text, 9..10), 0..text.len());
        // A range off the end of the text falls back too.
        assert_eq!(run_range(text, 5..99), 0..text.len());
    }
    use std::path::Path;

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
                            sql: String::new(),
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
    /// its place in the text, and everything once the selection is gone.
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
                workspace.update(cx, |workspace, cx| workspace.active_sql(cx).unwrap())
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
            assert_eq!(query.sql, text);
            assert_eq!(query.offset, 0);
        })
        .unwrap();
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
