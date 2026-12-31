//! Workspace tabs: query, dashboard, and notebook tab models, creation,
//! closing, switching, drag-and-drop reordering, inline renaming, and tab bar
//! rendering.

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{
    EditorState, Input, InputEvent, InputState, RangeDecorationCollection, TabSize,
    TextDecorationCollection,
};
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{h_flex, ActiveTheme, Icon, IconName, Sizable, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::Workspace;
use crate::i18n::{tr, trf};
use crate::workspace::spec::view::Dashboard;
use crate::workspace::ui::completion;
use crate::workspace::ui::notebook::Notebook;
use crate::workspace::ui::results::ResultsPanel;

pub struct QueryTab {
    pub id: u64,
    pub title: SharedString,
    /// The tab's line of runs in the history: `id` starts over at each
    /// launch, and this does not.
    pub thread: String,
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
    /// Editor events (persistence, ⌘↵); dropped with the tab.
    pub(super) _subscriptions: [Subscription; 2],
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
    pub(super) _events: Subscription,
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
    pub(super) _subscriptions: [Subscription; 2],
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
pub(super) enum EditorTarget {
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
pub(super) fn default_title_number(title: &str) -> Option<u64> {
    let (before, after) = tr("workspace.tab.default_title").split_once("{}")?;
    title
        .strip_prefix(before)?
        .strip_suffix(after)?
        .parse()
        .ok()
}

/// The tab index left active after the tab at `closed` is removed.
pub(super) fn active_after_close(active: usize, closed: usize, remaining: usize) -> usize {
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
pub(super) fn editor_target(kinds: &[TabKind], active: usize) -> EditorTarget {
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

/// Use the shortest folder suffix that distinguishes this document from
/// others with the same title. Include the filename for sibling documents.
pub(crate) fn document_hint<'a>(
    path: &Path,
    peers: impl Iterator<Item = &'a Path>,
) -> Option<String> {
    let folder = path.parent()?;
    let mut depth = 1;
    for other in peers.filter(|other| *other != path) {
        let Some(parent) = other.parent() else {
            continue;
        };
        if parent == folder {
            return path.file_name().map(|s| s.to_string_lossy().into_owned());
        }
        let shared = folder
            .components()
            .rev()
            .zip(parent.components().rev())
            .take_while(|(a, b)| a == b)
            .count();
        depth = depth.max(shared + 1);
    }
    let suffix: PathBuf = folder
        .components()
        .skip(folder.components().count().saturating_sub(depth))
        .collect();
    Some(suffix.to_string_lossy().into_owned())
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

    /// The backing file used to distinguish documents with the same title.
    fn document_path(&self) -> Option<&Path> {
        match self {
            WorkspaceTab::Query(_) => None,
            WorkspaceTab::Dashboard(tab) => Some(&tab.path),
            WorkspaceTab::Notebook(tab) => tab.path.as_deref(),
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

impl Workspace {
    pub(super) fn next_id(&mut self) -> u64 {
        loop {
            let id = self.next_tab_id;
            self.next_tab_id = id.checked_add(1).unwrap_or(1);
            if !self.tabs.iter().any(|tab| tab.id() == id) {
                return id;
            }
        }
    }

    pub(super) fn new_tab_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> QueryTab {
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
                this.preview_soon(editor, window, cx);
            }
            if matches!(
                event,
                InputEvent::PressEnter {
                    secondary: true,
                    ..
                }
            ) {
                crate::workspace::ui::run::remove_enter_newline(editor, window, cx);
                // A key press reads the editor as it is now. A selection kept
                // at an earlier press on the toolbar or the results would run
                // the statement that was selected then.
                this.toolbar_press = None;
                this.run_at_cursor(window, cx);
            }
        });
        let results = cx.new(|cx| ResultsPanel::new(window, cx).keeping_runs().offering_plan());
        let plans = cx.subscribe_in(&results, window, |this, _, request, window, cx| {
            this.plan_active(*request, window, cx)
        });
        QueryTab {
            id,
            title: trf("workspace.tab.default_title", &[&id.to_string()]).into(),
            thread: crate::storage::history::new_thread_id(),
            editor,
            error_squiggles,
            error_fill,
            results,
            _subscriptions: [subscription, plans],
        }
    }

    /// The open query tabs as the next launch should get them back.
    pub(super) fn query_tabs_state(&self, cx: &App) -> crate::workspace::query_tabs::QueryTabs {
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
                        thread: tab.thread.clone(),
                    });
            }
        }
        state
    }

    pub(super) fn next_query_save(&self) -> (std::sync::Arc<std::sync::atomic::AtomicU64>, u64) {
        let revision = self.query_save_revision.clone();
        let ticket = revision
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            .wrapping_add(1);
        (revision, ticket)
    }

    /// Write the open query tabs down a moment from now, off the UI thread.
    /// Each call replaces the last one's pending write, so a burst of typing
    /// is one write.
    pub(super) fn remember_query_tabs(&mut self, cx: &mut Context<Self>) {
        if !self.keeps_tabs() {
            return;
        }
        let (revision, ticket) = self.next_query_save();
        self._remember_query_tabs = Some(cx.spawn(async move |this, cx| {
            smol::Timer::after(std::time::Duration::from_millis(800)).await;
            let Ok(tabs) = this.update(cx, |this, cx| this.query_tabs_state(cx)) else {
                return;
            };
            crate::storage::epoch::unblock(move || {
                crate::workspace::query_tabs::remember(&tabs, &revision, ticket)
            })
            .await;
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
            if !saved_tab.thread.is_empty() {
                tab.thread = saved_tab.thread;
            }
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

    pub(super) fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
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

    /// The open tabs of `kind`, by id and title, in strip order: where a
    /// destination menu can send something.
    fn tabs_of(&self, kind: TabKind) -> Vec<(u64, SharedString)> {
        self.tabs
            .iter()
            .filter(|tab| tab.kind() == kind)
            .map(|tab| (tab.id(), tab.title().clone()))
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

    pub(super) fn close_tab_confirmed(
        &mut self,
        tab_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

    pub(super) fn render_tab_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab_count = self.tabs.len();
        let closable = tab_count > 1;
        let renaming = self.renaming.clone();
        let duplicates = duplicate_titles(self.tabs.iter().map(|tab| tab.title().as_ref()));
        // Reveal once per selection change, leaving manual scrolling alone.
        let selection = self
            .tabs
            .get(self.active)
            .map(|tab| (tab.id(), self.active));
        if self.revealed_tab != selection {
            self.revealed_tab = selection;
            self.tab_scroll.scroll_to_item(self.active);
        }
        TabBar::new("query-tabs")
            .track_scroll(&self.tab_scroll)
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
                    .then(|| {
                        let peers = self
                            .tabs
                            .iter()
                            .filter(|other| other.title() == tab.title())
                            .filter_map(WorkspaceTab::document_path);
                        document_hint(tab.document_path()?, peers)
                    })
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
}

/// The in-place title editor's width: the title's, give or take, so the tab
/// barely changes size when it turns editable.
fn rename_width(input: &Entity<InputState>, cx: &App) -> f32 {
    let chars = input.read(cx).value().chars().count() as f32;
    (chars * 8. + 24.).clamp(64., 240.)
}
