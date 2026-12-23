//! Root view: composes title bar, sidebar, workspace, and status bar, and owns
//! the shared `AppState` entity. Dialog, sheet and notification layers are
//! mounted by the window's Root itself, not rendered here.

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::{v_flex, ActiveTheme, Sizable, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// Documents Finder asks the app to open — "Open With", a double-clicked
/// `.dash`, a drop on the Dock icon — while it runs or as it launches. The
/// platform's openURLs callback gets no App context, so it queues the paths
/// here and the root view drains them once a frame is up.
static FINDER_OPENS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Queue one URL from the platform's openURLs callback. Only `file://` URLs
/// are documents; anything else was not meant for us.
pub(crate) fn queue_finder_open(url: &str) {
    if let Some(path) = file_url_path(url) {
        FINDER_OPENS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(path);
        crate::workspace::remote::wake();
    }
}

/// The path a `file://` URL points at. Percent-escapes are UTF-8; the
/// authority is empty or `localhost` for a local file.
fn file_url_path(url: &str) -> Option<String> {
    fn hex(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    let authority_and_path = url.strip_prefix("file://")?;
    let path_start = authority_and_path.find('/')?;
    let authority = &authority_and_path[..path_start];
    if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
        return None;
    }
    let encoded = &authority_and_path[path_start..];
    let mut decoded = Vec::with_capacity(encoded.len());
    let mut bytes = encoded.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let hi = hex(bytes.next()?)?;
            let lo = hex(bytes.next()?)?;
            decoded.push(hi << 4 | lo);
        } else {
            decoded.push(byte);
        }
    }
    if decoded.contains(&0) {
        return None;
    }
    #[cfg(windows)]
    if matches!(&decoded[..], [b'/', drive, b':', b'/', ..] if drive.is_ascii_alphabetic()) {
        decoded.remove(0);
    }
    String::from_utf8(decoded).ok()
}

use crate::i18n::{tr, trf};
use crate::workspace::handoff::{Action, ActionLog, ActionStatus};
use crate::workspace::state::{self, AppState};
use crate::workspace::ui::sidebar::Sidebar;
use crate::workspace::ui::status_bar::StatusBarView;
use crate::workspace::ui::title_bar::TitleBarView;
use crate::workspace::ui::tour::{NeedsEditor, Tour};
use crate::workspace::ui::workspace::Workspace;
use crate::workspace::ui::{
    apply_open_outcome, open_paths, ActivateTab, CloseTab, ConnectAthena, NewQuery, NextTab,
    OpenDashboard, OpenData, OpenNotebook, OpenSetup, PreviousTab, ToggleSidebar,
};

/// The notice that the window is not showing the workspace it should be. It
/// stays until it is closed: what it says holds as long as the window is open.
fn workspace_not_opened(error: &anyhow::Error) -> Notification {
    use crate::storage::workspaces;
    let current = workspaces::current();
    let name = workspaces::list()
        .into_iter()
        .find(|workspace| workspace.id == current)
        .map_or(current, |workspace| workspace.name);
    let message = if crate::storage::duckdb_file::is_in_use(error) {
        tr("workspaces.not_opened.in_use").to_string()
    } else {
        trf("workspaces.not_opened.body", &[&error.to_string()])
    };
    Notification::error(message)
        .title(trf("workspaces.not_opened.title", &[&name]))
        .autohide(false)
}

pub struct DuckLocalApp {
    state: Entity<AppState>,
    title_bar: Entity<TitleBarView>,
    sidebar: Entity<Sidebar>,
    workspace: Entity<Workspace>,
    status_bar: Entity<StatusBarView>,
    tour: Entity<Tour>,
    /// Startup's own open request has landed, or failed. Until then, Finder
    /// opens and `ducklocal open` requests wait in their queues: run beside
    /// it, the one that finished last decided what the window said it was on.
    started: bool,
    /// What became of each `ducklocal open`, for the state to report.
    actions: ActionLog,
}

impl DuckLocalApp {
    pub fn workspace(&self) -> &Entity<Workspace> {
        &self.workspace
    }

    /// `paths` are the command-line arguments: data files, folders, patterns,
    /// a database file to open instead of the in-memory connection, or a
    /// `.dash` spec to open as a tab.
    pub fn new(paths: Vec<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.new(AppState::new);
        crate::workspace::ui::save_database::register_state(state.clone(), cx);
        // The close button leaves the way Quit does: not without asking, when
        // tables or views would go with the window.
        let closing = state.clone();
        window.on_window_should_close(cx, move |window, cx| {
            crate::workspace::ui::save_database::may_close(closing.clone(), window, cx)
        });
        let workspace = cx.new(|cx| Workspace::new(state.clone(), window, cx));
        let sidebar = cx.new(|cx| Sidebar::new(state.clone(), workspace.clone(), window, cx));
        let title_bar = cx.new(|cx| TitleBarView::new(state.clone(), cx));
        let status_bar = cx.new(|cx| StatusBarView::new(state.clone(), cx));
        let tour = cx.new(Tour::new);
        cx.subscribe(&state, |_, _, _: &state::SidebarToggled, cx| cx.notify())
            .detach();
        // The guide's editor and results steps need an editor on screen.
        cx.subscribe_in(&tour, window, |this, _, _: &NeedsEditor, window, cx| {
            this.workspace
                .update(cx, |workspace, cx| workspace.show_editor(window, cx));
        })
        .detach();

        let open_state = state.clone();
        cx.spawn_in(window, async move |this, cx| {
            let not_opened =
                crate::storage::epoch::unblock(|| crate::storage::history::init().err()).await;
            let (tabs, crashed, show_tour, result) = crate::storage::epoch::unblock(move || {
                crate::storage::settings::init().ok();
                // Read whatever the open below does: a launch whose data fails
                // to open still gets its tabs back, and still hears about a
                // crash. Read here rather than in the workspace: this is the
                // one place in the app already off the UI thread with the
                // history store open.
                let query_tabs = crate::workspace::query_tabs::restore();
                let remembered_dashboards = crate::workspace::spec::tabs::restore();
                // A `.dash` file is a dashboard, not data: it opens as a tab,
                // and the rest of the command line keeps the behaviour it had.
                let (dashboards, data) = crate::workspace::spec::tabs::split(paths);
                // A `.sql` file is a notebook, the same way.
                let remembered_notebooks = crate::workspace::notebook::restore();
                let (notebooks, data) = crate::workspace::notebook::split(data);
                let crashed = crate::workspace::crash::take_pending();
                let show_tour = crate::workspace::ui::tour::offer_at_launch();
                let result = (|| {
                    let outcome = state::open_at_launch(&data)?;
                    // One invitation at a time: with the guide open, the setup
                    // offer waits for the next launch, still unspent.
                    let offer_setup = !show_tour && crate::workspace::setup::offer_once();
                    Ok::<_, anyhow::Error>((outcome, offer_setup))
                })();
                (
                    (
                        query_tabs,
                        remembered_dashboards,
                        dashboards,
                        remembered_notebooks,
                        notebooks,
                    ),
                    crashed,
                    show_tour,
                    result,
                )
            })
            .await;
            let (query_tabs, remembered_dashboards, dashboards, remembered_notebooks, notebooks) =
                tabs;

            this.update_in(cx, |this, window, cx| {
                this.started = true;
                // Wake the drain loop in case Finder opens or `ducklocal open`
                // requests arrived while startup was still running.
                crate::workspace::remote::wake();
                // Before the dashboards, so a dashboard named on the command
                // line still comes up in front.
                let query_in_front = this
                    .workspace
                    .update(cx, |ws, cx| ws.restore_query_tabs(query_tabs, window, cx));
                if show_tour {
                    this.tour.update(cx, |tour, cx| tour.start(cx));
                }
                // The last run ended in a panic: say so once, and where its
                // report is.
                if let Some(report) = crashed {
                    let path = report.path.clone();
                    window.push_notification(
                        Notification::error(trf("crash.notice", &[&report.summary]))
                            .title(tr("crash.title"))
                            .action(move |_, _, cx| {
                                let path = path.clone();
                                Button::new("show-crash-report")
                                    .small()
                                    .label(tr("crash.show_report"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.reveal_path(&path);
                                        this.dismiss(window, cx);
                                    }))
                            }),
                        cx,
                    );
                }
                // An empty window looks like lost work, and nothing done in it
                // will be there next time.
                if let Some(error) = not_opened {
                    tracing::warn!("The workspace was not opened: {error:#}");
                    window.push_notification(workspace_not_opened(&error), cx);
                }
                // The dashboards come back whether or not the data opened: a
                // launch that failed to open a file must not lose them, and
                // the next tab closed would have written them off for good.
                let named_dashboards = !dashboards.is_empty() || !notebooks.is_empty();
                this.workspace.update(cx, |ws, cx| {
                    // The remembered ones first, so a dashboard named on the
                    // command line opens last: in front, which is what asking
                    // for it means.
                    for notebook in &remembered_notebooks.notebooks {
                        ws.open_notebook(std::path::PathBuf::from(&notebook.path), window, cx);
                    }
                    for spec in &remembered_dashboards.specs {
                        ws.restore_dashboard(
                            std::path::PathBuf::from(&spec.path),
                            Some(&spec.title),
                            window,
                            cx,
                        );
                    }
                    for path in notebooks {
                        ws.open_notebook(path, window, cx);
                    }
                    for path in dashboards {
                        ws.open_dashboard(path, window, cx);
                    }
                    // Written once, whole, now that they are all back.
                    ws.dashboards_restored();
                    ws.notebooks_restored();
                    // The query tab that was in front last time is again,
                    // unless a dashboard was just asked for.
                    match query_in_front.filter(|_| !named_dashboards) {
                        Some(index) => ws.activate_tab(index, window, cx),
                        None => ws.focus_active_editor(window, cx),
                    }
                });
                // A remembered dashboard that is gone, or is no longer one, is
                // named rather than silently dropped.
                for problem in remembered_dashboards
                    .problems
                    .into_iter()
                    .chain(remembered_notebooks.problems)
                {
                    window.push_notification(Notification::error(problem), cx);
                }
                match result {
                    Ok((outcome, offer_setup)) => {
                        apply_open_outcome(open_state, outcome, window, cx);
                        // Installing the app does not put `ducklocal` on the PATH;
                        // say once where that is done.
                        if offer_setup {
                            window.push_notification(
                                Notification::info(tr("setup.offer"))
                                    .title(tr("setup.title"))
                                    .action(|_, _, cx| {
                                        Button::new("offer-setup")
                                            .primary()
                                            .small()
                                            .label(tr("setup.offer.action"))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.dismiss(window, cx);
                                                crate::workspace::ui::setup_dialog::open(
                                                    window, cx,
                                                );
                                            }))
                                    }),
                                cx,
                            );
                        }
                    }
                    Err(e) => {
                        window.push_notification(
                            trf("notify.init_memory.failed", &[&e.to_string()]),
                            cx,
                        );
                    }
                }
            })
            .ok();
        })
        .detach();

        // Finder opens queue from the moment the platform callback is
        // registered — possibly before this view exists — and `ducklocal
        // open` requests from the moment the listener starts, so drain both
        // once on startup (if already started) and whenever `remote::wake()`
        // signals new work, opening them like a drop on the window. The task
        // ends with the window: `read_with`/`update_in` fail once the view is
        // gone.
        let epoch = crate::storage::epoch::Epoch::now();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                // The window is in another workspace, with a view and a loop
                // of its own: the requests are that one's to take.
                if epoch.has_passed() {
                    break;
                }
                match this.read_with(cx, |this, _| this.started) {
                    Ok(true) => {
                        let paths: Vec<String> = std::mem::take(
                            &mut *FINDER_OPENS.lock().unwrap_or_else(PoisonError::into_inner),
                        );
                        let requests = crate::workspace::remote::take_pending();
                        let state_wanted = crate::workspace::remote::state_wanted();
                        let presence = crate::workspace::remote::take_presence();
                        if (!paths.is_empty()
                            || !requests.is_empty()
                            || state_wanted
                            || !presence.is_empty())
                            && this
                                .update_in(cx, |this, window, cx| {
                                    if !paths.is_empty() {
                                        this.open_external(paths, window, cx);
                                    }
                                    for request in requests {
                                        this.open_remote(request, window, cx);
                                    }
                                    if !presence.is_empty() {
                                        this.workspace.update(cx, |workspace, cx| {
                                            for update in &presence {
                                                workspace.apply_presence(update, cx);
                                            }
                                        });
                                    }
                                    // After the opens, so an `open` then a `state` sees
                                    // the tab the open made.
                                    if state_wanted {
                                        crate::workspace::remote::answer_state(this.snapshot(cx));
                                    }
                                })
                                .is_err()
                        {
                            break;
                        }
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
                crate::workspace::remote::next_wakeup().await;
            }
            // The wakeup that ended this loop may have been meant for the
            // next one.
            crate::workspace::remote::wake();
        })
        .detach();

        Self {
            state,
            title_bar,
            sidebar,
            workspace,
            status_bar,
            tour,
            started: false,
            actions: ActionLog::default(),
        }
    }

    /// Paths from outside the app — a drop on the window, or a document
    /// Finder opens with it: a `.dash` file opens a dashboard tab, and
    /// everything else is the same request the command line and the pickers
    /// make.
    fn open_external(
        &mut self,
        requested: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (dashboards, data) = crate::workspace::spec::tabs::split(requested);
        let (notebooks, data) = crate::workspace::notebook::split(data);
        for path in dashboards {
            self.workspace
                .update(cx, |ws, cx| ws.open_dashboard(path, window, cx));
        }
        for path in notebooks {
            self.workspace
                .update(cx, |ws, cx| ws.open_notebook(path, window, cx));
        }
        if !data.is_empty() {
            open_paths(self.state.clone(), data, window, cx);
        }
    }

    /// A request from `ducklocal open`: its paths open like a drop, then its
    /// SQL gets a tab of its own, in front, in a window brought forward — the
    /// command's caller wants someone to see it.
    fn open_remote(
        &mut self,
        request: crate::workspace::remote::Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Refused before anything moves: the agent decided this from a window
        // that is no longer what the person sees.
        if let Some(based_on) = &request.based_on_revision {
            let current = crate::workspace::handoff::revision(&self.snapshot_body(cx));
            if *based_on != current {
                if let Some(id) = request.request_id {
                    let mut action = Action::new(id, ActionStatus::Stale);
                    action.based_on_revision = Some(based_on.clone());
                    action.current_revision = Some(current);
                    action.error = Some("the window changed since that revision".into());
                    self.actions.record(action);
                }
                return;
            }
        }
        window.activate_window();
        let failures_before = self.state.read(cx).open_failures();
        self.open_external(request.paths, window, cx);
        let tab = request.sql.map(|sql| {
            self.workspace.update(cx, |ws, cx| {
                ws.open_query_tab(sql, request.title, window, cx)
            })
        });
        let run_tab = tab.filter(|_| request.run);
        let opening = self.state.read(cx).is_opening();
        if let Some(id) = &request.request_id {
            let status = if opening || run_tab.is_some() {
                ActionStatus::Queued
            } else {
                ActionStatus::Opened
            };
            let mut action = Action::new(id.clone(), status);
            action.tab_id = tab;
            self.actions.record(action);
        }
        if !opening && run_tab.is_none() {
            return;
        }
        let id = request.request_id;
        // The SQL may name what the paths attach, and attaching is off the
        // UI thread; a run already going would turn this one away. Wait out
        // both, then see the run through, so the action says how it ended.
        cx.spawn_in(window, async move |this, cx| {
            let for_run = run_tab.is_some();
            while this
                .read_with(cx, |this, cx| this.waits_to_run(for_run, cx))
                .unwrap_or(false)
            {
                smol::Timer::after(Duration::from_millis(50)).await;
            }
            let open_error = this
                .read_with(cx, |this, cx| {
                    let state = this.state.read(cx);
                    (state.open_failures() != failures_before)
                        .then(|| state.last_open_failure().map(str::to_string))
                        .flatten()
                })
                .unwrap_or(None);
            let Some(tab) = run_tab else {
                this.update(cx, |this, _| {
                    this.settle(&id, open_error, |action| {
                        action.status = ActionStatus::Opened;
                    });
                })
                .ok();
                return;
            };
            let started = loop {
                let attempt = this.update_in(cx, |this, window, cx| {
                    let started = this
                        .workspace
                        .update(cx, |ws, cx| ws.run_query_tab(tab, window, cx));
                    if started {
                        if let Some(id) = &id {
                            this.actions
                                .update(id, |action| action.status = ActionStatus::Running);
                        }
                    }
                    (started, this.workspace.read(cx).busy())
                });
                match attempt {
                    // The person started a run just before this one: wait again.
                    Ok((false, true)) => {
                        smol::Timer::after(Duration::from_millis(50)).await;
                    }
                    Ok((started, _)) => break started,
                    Err(_) => return,
                }
            };
            if !started {
                this.update(cx, |this, _| {
                    this.settle(&id, open_error, |action| {
                        action.status = ActionStatus::Failed;
                        action.error = Some("the tab was closed before its SQL could run".into());
                    });
                })
                .ok();
                return;
            }
            while this
                .read_with(cx, |this, cx| this.waits_to_run(true, cx))
                .unwrap_or(false)
            {
                smol::Timer::after(Duration::from_millis(50)).await;
            }
            this.update(cx, |this, cx| {
                let result = this.workspace.read(cx).query_tab_result(tab, cx);
                this.settle(&id, open_error, |action| match result {
                    None => {
                        action.status = ActionStatus::Failed;
                        action.error = Some("the tab was closed while its SQL ran".into());
                    }
                    Some(result) => {
                        let status = result["status"].as_str().unwrap_or("empty").to_string();
                        if status == "failed" {
                            action.status = ActionStatus::Failed;
                            action.error = result["error"].as_str().map(str::to_string);
                        } else {
                            action.status = ActionStatus::Succeeded;
                        }
                        action.result_status = Some(status);
                    }
                });
            })
            .ok();
        })
        .detach();
    }

    /// Whether an agent's request must keep waiting: for what it attaches,
    /// and, when it runs SQL, for the run already going.
    fn waits_to_run(&self, for_run: bool, cx: &App) -> bool {
        self.state.read(cx).is_opening() || (for_run && self.workspace.read(cx).busy())
    }

    /// Finish request `id`'s action. An attach that failed fails the request
    /// when nothing else did, even if its SQL could run without it: the agent
    /// asked for that data and did not get it.
    fn settle(
        &mut self,
        id: &Option<String>,
        open_error: Option<String>,
        change: impl FnOnce(&mut Action),
    ) {
        let Some(id) = id else { return };
        self.actions.update(id, |action| {
            change(action);
            if let (None, Some(open_error)) = (&action.error, open_error) {
                action.status = ActionStatus::Failed;
                action.error = Some(open_error);
            }
        });
    }

    /// What the window shows, for `ducklocal open --state`: the database, the files
    /// attached to it, and the workspace's tabs.
    fn snapshot(&self, cx: &App) -> serde_json::Value {
        let mut snapshot =
            crate::workspace::handoff::publish(self.snapshot_body(cx), &self.actions);
        self.add_connections(&mut snapshot, cx);
        snapshot
    }

    /// What the connection reaches, and how far each result went. Outside the
    /// revision, like `limits`: a query holding the connection leaves the list
    /// unknown, and that does not change what the window shows.
    fn add_connections(&self, snapshot: &mut serde_json::Value, cx: &App) {
        use crate::context::catalog::connections;
        let state = self.state.read(cx);
        let databases = crate::compute::catalog::databases_now();
        snapshot["connections"] =
            connections::describe(state.s3_config.as_ref(), databases.as_deref());
        // Where each result's data is. Where it was computed is the result's
        // own `execution`, set when it ran.
        let tabs = snapshot["tabs"].as_array_mut().into_iter().flatten();
        for tab in tabs {
            let Some(sql) = tab["result"]["sql"].as_str().map(str::to_string) else {
                continue;
            };
            tab["result"]["reach"] = state.reach(&sql, databases.as_deref());
        }
    }

    /// What the window shows, which is what its revision covers.
    fn snapshot_body(&self, cx: &App) -> serde_json::Value {
        use serde_json::json;
        let state = self.state.read(cx);
        let mut snapshot = self.workspace.read(cx).snapshot(cx);
        snapshot["database"] = match &state.target {
            Some(crate::compute::db::DatabaseTarget::File(path)) => json!(path),
            Some(crate::compute::db::DatabaseTarget::Memory) => json!(":memory:"),
            None => serde_json::Value::Null,
        };
        snapshot["attached"] = json!(state
            .attached_files
            .iter()
            .map(|file| json!({
                "path": if file.path.contains("://") {
                    crate::context::catalog::lineage::safe_address(&file.path)
                } else {
                    file.path.clone()
                },
                "name": file.view_name,
                "rows": file.row_count,
            }))
            .collect::<Vec<_>>());
        crate::workspace::handoff::withhold_credentials(&mut snapshot);
        snapshot
    }

    fn drop_paths(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        let requested: Vec<String> = paths
            .paths()
            .iter()
            .map(|path| path.to_string_lossy().to_string())
            .collect();
        self.open_external(requested, window, cx);
    }
}

impl Render for DuckLocalApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            // The whole window accepts data files, so a drop lands wherever
            // the pointer happens to be. The border is always present — only
            // its color changes while an external drag is over the window —
            // so highlighting does not shift the layout.
            .on_drop(cx.listener(Self::drop_paths))
            .border_2()
            .border_color(cx.theme().background)
            .drag_over::<ExternalPaths>(|style, _, _, cx| style.border_color(cx.theme().primary))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.state.update(cx, |state, cx| state.toggle_sidebar(cx));
            }))
            .on_action(cx.listener(|this, _: &NewQuery, window, cx| {
                this.workspace
                    .update(cx, |workspace, cx| workspace.add_query_tab(window, cx));
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                this.workspace
                    .update(cx, |workspace, cx| workspace.close_active_tab(window, cx));
            }))
            .on_action(cx.listener(|this, action: &ActivateTab, window, cx| {
                let index = action.index;
                this.workspace.update(cx, |workspace, cx| {
                    workspace.activate_tab(index, window, cx)
                });
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                this.workspace
                    .update(cx, |workspace, cx| workspace.cycle_tab(true, window, cx));
            }))
            .on_action(cx.listener(|this, _: &PreviousTab, window, cx| {
                this.workspace
                    .update(cx, |workspace, cx| workspace.cycle_tab(false, window, cx));
            }))
            .on_action(cx.listener(|_, _: &OpenSetup, window, cx| {
                crate::workspace::ui::setup_dialog::open(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenNotebook, window, cx| {
                this.workspace
                    .update(cx, |ws, cx| ws.pick_notebook_file(window, cx));
            }))
            .on_action(cx.listener(|this, _: &OpenDashboard, window, cx| {
                this.workspace
                    .update(cx, |ws, cx| ws.pick_dashboard_file(window, cx));
            }))
            .on_action(cx.listener(|this, _: &ConnectAthena, window, cx| {
                this.workspace
                    .update(cx, |ws, cx| ws.connect_athena(window, cx));
            }))
            .on_action(cx.listener(|this, _: &OpenData, window, cx| {
                this.title_bar
                    .update(cx, |title_bar, cx| title_bar.open_data(window, cx));
            }))
            .child(self.title_bar.clone())
            .child(div().flex_1().min_h_0().map(|this| {
                if self.state.read(cx).is_sidebar_collapsed() {
                    this.child(self.workspace.clone())
                } else {
                    this.child(
                        h_resizable("main-split")
                            .child(
                                resizable_panel()
                                    // Scaled with the interface size: at a
                                    // larger size a fixed 220px is narrower
                                    // than the sidebar's own tab row, and the
                                    // whole sidebar lays out wider than its
                                    // panel and is clipped at the edge.
                                    .size(crate::workspace::ui::scale::design(280.))
                                    .size_range(
                                        crate::workspace::ui::scale::design(220.)
                                            ..crate::workspace::ui::scale::design(420.),
                                    )
                                    // Cached: the sidebar re-renders when it
                                    // is notified (its state events, hover,
                                    // clicks) or the window refreshes (theme,
                                    // language, size) — not with every frame
                                    // of the editor's blinking cursor, which
                                    // would rebuild the history list and the
                                    // tree twice a second while idle.
                                    // The guide's anchor sits outside the
                                    // cached view, whose prepaint is replayed
                                    // rather than run.
                                    .child(
                                        div()
                                            .relative()
                                            .size_full()
                                            .child(
                                                self.sidebar
                                                    .clone()
                                                    .cached(StyleRefinement::default().size_full()),
                                            )
                                            .child(crate::workspace::ui::tour::anchor(
                                                crate::workspace::ui::tour::Target::Sidebar,
                                            )),
                                    ),
                            )
                            .child(resizable_panel().child(self.workspace.clone())),
                    )
                }
            }))
            .child(self.status_bar.clone())
            .child(self.tour.clone())
    }
}

#[cfg(test)]
mod tests {
    // Deliberately not `use super::*`: that pulls in `gpui_kit::*`, whose
    // `test` macro shadows the built-in `#[test]`.
    use super::file_url_path;

    /// What `ducklocal open` does to the window, end to end from the request:
    /// the app is built without its startup, which reads the person's own
    /// remembered tabs and crash reports, on the in-memory stores.
    mod requests {
        use super::super::DuckLocalApp;
        use crate::test_support::Opened as _;
        use crate::workspace::handoff::{contract::schema_violations, ActionLog};
        use crate::workspace::remote::Request;
        use crate::workspace::state::AppState;
        use crate::workspace::ui::sidebar::Sidebar;
        use crate::workspace::ui::status_bar::StatusBarView;
        use crate::workspace::ui::title_bar::TitleBarView;
        use crate::workspace::ui::tour::Tour;
        use crate::workspace::ui::workspace::Workspace;
        use gpui_kit::component::{Theme, ThemeMode};
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{
            px, size, AnyWindowHandle, AppContext, Bounds, Entity, Point, TestAppContext,
            WindowBounds, WindowOptions,
        };
        use serde_json::Value;

        fn open_app(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<DuckLocalApp>) {
            cx.update(|cx| {
                gpui_kit::init(cx);
                crate::workspace::ui::init(cx);
                Theme::change(ThemeMode::Light, None, cx);
            });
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
                    |window, cx| {
                        let state = cx.new(AppState::new);
                        let workspace = cx.new(|cx| Workspace::new(state.clone(), window, cx));
                        let sidebar =
                            cx.new(|cx| Sidebar::new(state.clone(), workspace.clone(), window, cx));
                        let title_bar = cx.new(|cx| TitleBarView::new(state.clone(), cx));
                        let status_bar = cx.new(|cx| StatusBarView::new(state.clone(), cx));
                        let tour = cx.new(Tour::new);
                        cx.new(|_| DuckLocalApp {
                            state,
                            title_bar,
                            sidebar,
                            workspace,
                            status_bar,
                            tour,
                            started: true,
                            actions: ActionLog::default(),
                        })
                    },
                )
            })
            .opened(cx)
            .expect("open test window")
        }

        fn send(
            cx: &mut TestAppContext,
            (window, app): &(AnyWindowHandle, Entity<DuckLocalApp>),
            request: Request,
        ) {
            cx.update_window(*window, |_, window, cx| {
                app.update(cx, |app, cx| app.open_remote(request, window, cx));
            })
            .unwrap();
        }

        fn state(cx: &mut TestAppContext, app: &Entity<DuckLocalApp>) -> Value {
            cx.read(|cx| app.read(cx).snapshot(cx))
        }

        /// The state once request `id` has finished; the run happens on real
        /// threads, so this lets them work between turns of the executor.
        fn finished(cx: &mut TestAppContext, app: &Entity<DuckLocalApp>, id: &str) -> Value {
            for _ in 0..1000 {
                cx.run_until_parked();
                let state = state(cx, app);
                let actions = state["actions"].as_array().unwrap();
                let action = actions.iter().find(|a| a["request_id"] == id);
                let status = action.and_then(|a| a["status"].as_str());
                if !matches!(status, None | Some("queued" | "running")) {
                    return action.unwrap().clone();
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("request {id} never finished: {}", state(cx, app)["actions"]);
        }

        fn sql(id: &str, sql: &str) -> Request {
            Request {
                sql: Some(sql.into()),
                run: true,
                request_id: Some(id.into()),
                ..Request::default()
            }
        }

        /// Press and release the left button over the element `id` names, then
        /// let what it started finish.
        fn click(
            cx: &mut TestAppContext,
            window: AnyWindowHandle,
            id: impl Into<gpui_kit::ElementId>,
        ) {
            let id = id.into();
            click_at(cx, window, |window| window.find(id).bounds().center());
        }

        /// [`click`], on an item of the open menu, by its place in it.
        fn click_menu_item(cx: &mut TestAppContext, window: AnyWindowHandle, place: usize) {
            click_at(cx, window, |window| {
                window.within("popup-menu").find(place).bounds().center()
            });
        }

        fn click_at(
            cx: &mut TestAppContext,
            window: AnyWindowHandle,
            position: impl FnOnce(&mut gpui_kit::Window) -> Point<gpui_kit::Pixels>,
        ) {
            // gpui's platform-event trait, for `to_platform_input`.
            use gpui_kit::{InputEvent as _, Modifiers, MouseButton};
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let position = position(window);
                let (button, modifiers) = (MouseButton::Left, Modifiers::default());
                let down = gpui_kit::MouseDownEvent {
                    button,
                    position,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                };
                let up = gpui_kit::MouseUpEvent {
                    button,
                    position,
                    modifiers,
                    click_count: 1,
                };
                window.dispatch_event(down.to_platform_input(), cx);
                window.dispatch_event(up.to_platform_input(), cx);
            })
            .unwrap();
            cx.run_until_parked();
        }

        /// Clicked as a person does it. While its item is clicked the menu
        /// holds the focus, and the menu is in the title bar: an action only
        /// the workspace handled did nothing at all.
        #[gpui_kit::test]
        fn the_open_menu_connects_an_athena_workgroup(cx: &mut TestAppContext) {
            cx.executor().allow_parking();
            let _guard = crate::compute::db::connection_guard();
            crate::storage::history::with_test_history(|| {
                crate::compute::db::open_memory().unwrap();
                let (window, _app) = open_app(cx);
                click(cx, window, "open-data");
                // Its place in the menu, separators and the label counted.
                click(cx, window, 10usize);
                let asked = cx
                    .update_window(window, |_, window, cx| {
                        window.render_frame(cx);
                        window.try_find("run-target-add").is_some()
                    })
                    .unwrap();
                assert!(asked, "the dialog that asks for the workgroup did not open");
            });
        }

        /// With no data open the window is the first-run page, which has no
        /// toolbar. Connecting leaves it, so the target just connected shows
        /// beside Run; and a second connection adds no second tab.
        #[gpui_kit::test]
        fn a_connected_target_shows_beside_run(cx: &mut TestAppContext) {
            cx.executor().allow_parking();
            let _guard = crate::compute::db::connection_guard();
            crate::storage::history::with_test_history(|| {
                crate::compute::db::open_memory().unwrap();
                let (window, app) = open_app(cx);
                let shown = |cx: &mut TestAppContext| {
                    cx.run_until_parked();
                    cx.update_window(window, |_, window, cx| {
                        window.render_frame(cx);
                        window.try_find("run-target").is_some()
                    })
                    .unwrap()
                };
                assert!(!shown(cx), "no target is connected yet");

                let tabs =
                    |cx: &mut TestAppContext| state(cx, &app)["tabs"].as_array().map(Vec::len);
                let before = tabs(cx);
                for _ in 0..2 {
                    cx.update_window(window, |_, window, cx| {
                        let workspace = app.read(cx).workspace.clone();
                        workspace.update(cx, |workspace, cx| {
                            workspace.use_target(crate::compute::execution::Place::Mock, window, cx)
                        });
                    })
                    .unwrap();
                    assert!(shown(cx), "the target button is not in the window");
                }
                assert_eq!(tabs(cx), before);
            });
        }

        /// The app in the window now, once its startup has put its tabs back.
        fn settled(cx: &mut TestAppContext, window: AnyWindowHandle) -> Entity<DuckLocalApp> {
            for _ in 0..1000 {
                cx.run_until_parked();
                let app = cx
                    .update_window(window, |root, _, cx| {
                        let root = root.downcast::<gpui_kit::base::Root>().ok()?;
                        let app = root.read(cx).view().clone();
                        app.downcast::<DuckLocalApp>().ok()
                    })
                    .unwrap()
                    .expect("the window shows the app");
                let ready = cx.read(|cx| {
                    let app = app.read(cx);
                    app.workspace.read(cx).is_restored() && !app.state.read(cx).is_opening()
                });
                if ready {
                    return app;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("the window never settled");
        }

        fn move_to(
            cx: &mut TestAppContext,
            window: AnyWindowHandle,
            app: &Entity<DuckLocalApp>,
            id: &str,
        ) -> Entity<DuckLocalApp> {
            let state = cx.read(|cx| app.read(cx).state.clone());
            cx.update_window(window, |_, window, cx| {
                crate::workspace::ui::workspaces::switch(state, id.into(), false, window, cx);
            })
            .unwrap();
            for _ in 0..1000 {
                cx.run_until_parked();
                if crate::storage::workspaces::current() == id {
                    return settled(cx, window);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("the window never moved to {id}");
        }

        /// Startup, for an app built without one: nothing was open last time.
        fn restore_nothing(
            cx: &mut TestAppContext,
            window: AnyWindowHandle,
            app: &Entity<DuckLocalApp>,
        ) {
            crate::storage::settings::set("guide_done", "1").unwrap();
            let workspace = cx.read(|cx| app.read(cx).workspace.clone());
            cx.update_window(window, |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.restore_query_tabs(Default::default(), window, cx);
                    workspace.dashboards_restored();
                    workspace.notebooks_restored();
                });
            })
            .unwrap();
        }

        /// The menu as a person uses it: a new workspace, named and entered.
        #[gpui_kit::test]
        fn the_workspace_menu_makes_one_and_moves_into_it(cx: &mut TestAppContext) {
            use crate::storage::{history, workspaces};
            cx.executor().allow_parking();
            let _guard = crate::compute::db::connection_guard();
            history::with_test_data_dir(|_| {
                crate::compute::db::open_memory().unwrap();
                let (window, app) = open_app(cx);
                restore_nothing(cx, window, &app);
                click(cx, window, "workspaces");
                // After the one workspace there is, and a separator.
                click_menu_item(cx, window, 2);
                cx.simulate_input(window, "Audit");
                cx.simulate_keystrokes(window, "enter");
                for _ in 0..500 {
                    cx.run_until_parked();
                    if workspaces::current() != workspaces::DEFAULT {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                let names: Vec<String> = workspaces::list().into_iter().map(|w| w.name).collect();
                assert_eq!(names.last().unwrap(), "Audit");
                assert_ne!(workspaces::current(), workspaces::DEFAULT);
                assert_ne!(settled(cx, window), app);
                crate::compute::db::close().unwrap();
            });
        }

        /// A launch whose workspace will not open says so, and leaves the
        /// file as it was.
        #[gpui_kit::test]
        fn a_workspace_that_will_not_open_is_said_so(cx: &mut TestAppContext) {
            use crate::storage::history;
            use gpui_kit::component::WindowExt as _;
            cx.executor().allow_parking();
            let _guard = crate::compute::db::connection_guard();
            history::with_test_data_dir(|_| {
                crate::compute::db::open_memory().unwrap();
                let (window, _app) = open_app(cx);
                crate::storage::settings::set("guide_done", "1").unwrap();
                crate::storage::settings::set("setup_offered", "1").unwrap();
                let launch = |cx: &mut TestAppContext| {
                    cx.update_window(window, |_, window, cx| {
                        window.clear_notifications(cx);
                        window.replace_root(cx, |window, cx| {
                            let app = cx.new(|cx| DuckLocalApp::new(Vec::new(), window, cx));
                            gpui_kit::base::Root::new(app, window, cx)
                        });
                    })
                    .unwrap();
                    settled(cx, window);
                    cx.update_window(window, |_, window, cx| window.notifications(cx).len())
                        .unwrap()
                };
                assert_eq!(launch(cx), 0);
                history::close().unwrap();
                let file = history::data_dir().unwrap().join("history.duckdb");
                std::fs::write(&file, "not a database").unwrap();
                // That, and nothing about what could not be read because of it.
                assert_eq!(launch(cx), 1);
                assert_eq!(std::fs::read(&file).unwrap(), b"not a database");
                crate::compute::db::close().unwrap();
            });
        }

        fn tab_sql(cx: &mut TestAppContext, app: &Entity<DuckLocalApp>) -> Vec<String> {
            state(cx, app)["tabs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|tab| tab["sql"].as_str().unwrap().to_string())
                .collect()
        }

        /// There and back: each workspace has its own tabs, history and
        /// connection, and a query left running is stopped and is neither's
        /// but its own.
        #[gpui_kit::test]
        fn a_workspace_keeps_its_tabs_and_history_to_itself(cx: &mut TestAppContext) {
            use crate::storage::{history, workspaces};
            cx.executor().allow_parking();
            let _guard = crate::compute::db::connection_guard();
            history::with_test_data_dir(|_| {
                crate::compute::db::open_memory().unwrap();
                let (window, app) = open_app(cx);
                restore_nothing(cx, window, &app);
                let endless = "SELECT count(*) FROM range(1000000000) a, range(1000000000) b";
                send(cx, &(window, app.clone()), sql("endless", endless));
                // Under way, not only asked for.
                for _ in 0..200 {
                    cx.run_until_parked();
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }

                let id = workspaces::create("Audit").unwrap();
                let audit = move_to(cx, window, &app, &id);
                assert_ne!(audit, app);
                assert!(!tab_sql(cx, &audit).contains(&endless.to_string()));
                // Time enough for the stopped query to say how it went.
                std::thread::sleep(std::time::Duration::from_millis(200));
                cx.run_until_parked();
                assert!(history::recent(10).unwrap().is_empty());

                send(
                    cx,
                    &(window, audit.clone()),
                    sql("here", "SELECT 7 AS seven"),
                );
                assert_eq!(finished(cx, &audit, "here")["status"], "succeeded");

                let back = move_to(cx, window, &audit, workspaces::DEFAULT);
                let tabs = tab_sql(cx, &back);
                assert!(tabs.contains(&endless.to_string()), "{tabs:?}");
                assert!(!tabs.contains(&"SELECT 7 AS seven".to_string()), "{tabs:?}");
                let ran: Vec<String> = history::recent(10)
                    .unwrap()
                    .into_iter()
                    .map(|entry| entry.sql)
                    .collect();
                assert!(!ran.contains(&"SELECT 7 AS seven".to_string()), "{ran:?}");
                crate::compute::db::close().unwrap();
            });
        }

        /// The window as an agent reads it, S3 configured and a key in a tab:
        /// what it reaches is there, and the key is nowhere.
        #[gpui_kit::test]
        fn the_state_says_what_it_reaches_and_no_key(cx: &mut TestAppContext) {
            cx.executor().allow_parking();
            let _guard = crate::compute::db::connection_guard();
            crate::storage::history::with_test_history(|| {
                crate::compute::db::open_memory().unwrap();
                let opened = open_app(cx);
                let app = &opened.1;
                let state_entity = cx.read(|cx| app.read(cx).state.clone());
                state_entity.update(cx, |state, cx| {
                    state.set_s3_configured(
                        Some(crate::storage::s3::S3Config {
                            endpoint: "s3.example.com".into(),
                            region: "eu-west-1".into(),
                            key_id: "AKIDEXAMPLEVALUE".into(),
                            secret: "wJalrXUtnFEMIEXAMPLEVALUE".into(),
                        }),
                        cx,
                    );
                });

                send(cx, &opened, sql("local", "SELECT 1 AS n"));
                assert_eq!(finished(cx, app, "local")["status"], "succeeded");
                let typed = "CREATE SECRET s (TYPE s3, KEY_ID 'AKIDEXAMPLEVALUE', \
                             SECRET 'wJalrXUtnFEMIEXAMPLEVALUE')";
                send(
                    cx,
                    &opened,
                    Request {
                        sql: Some(typed.into()),
                        request_id: Some("typed".into()),
                        ..Request::default()
                    },
                );
                finished(cx, app, "typed");

                let shown = state(cx, app);
                assert_eq!(schema_violations(&shown), Vec::<String>::new());
                let text = shown.to_string();
                assert!(!text.contains("AKIDEXAMPLEVALUE"), "{text}");
                assert!(!text.contains("wJalrXUtnFEMI"), "{text}");
                assert_eq!(shown["connections"]["s3"]["endpoint"], "s3.example.com");
                assert_eq!(shown["connections"]["s3"]["region"], "eu-west-1");
                assert!(shown["connections"]["databases"].is_array());

                let tabs = shown["tabs"].as_array().unwrap();
                let ran = tabs
                    .iter()
                    .find(|tab| tab["sql"] == "SELECT 1 AS n")
                    .unwrap();
                assert_eq!(ran["result"]["reach"]["reach"], "local");
                assert!(ran.get("sql_withheld").is_none());
                let hidden = tabs.iter().find(|tab| tab["sql_withheld"] == true).unwrap();
                assert_eq!(hidden["sql"], crate::context::catalog::lineage::REDACTED);

                // Reading twice is the same window.
                assert_eq!(state(cx, app)["revision"], shown["revision"]);
            });
        }

        #[gpui_kit::test]
        fn a_request_reports_how_it_went(cx: &mut TestAppContext) {
            // The run is real: its query and timers wake from other threads.
            cx.executor().allow_parking();
            let _guard = crate::compute::db::connection_guard();
            crate::storage::history::with_test_history(|| {
                crate::compute::db::open_memory().unwrap();
                let opened = open_app(cx);
                let app = &opened.1;

                // Based on a window that is gone: refused, and nothing moved.
                let before = state(cx, app);
                let tabs = before["tabs"].as_array().unwrap().len();
                let mut stale = sql("stale", "SELECT 1");
                stale.based_on_revision = Some("not-this-one".into());
                send(cx, &opened, stale);
                let action = finished(cx, app, "stale");
                assert_eq!(action["status"], "stale");
                assert_eq!(action["based_on_revision"], "not-this-one");
                assert_eq!(action["current_revision"], before["revision"]);
                let after = state(cx, app);
                assert_eq!(after["tabs"].as_array().unwrap().len(), tabs);
                assert_eq!(after["revision"], before["revision"]);

                // Based on the window as it is: runs, under the tab it says.
                let mut current = sql("current", "SELECT 41 + 1 AS answer");
                current.based_on_revision = before["revision"].as_str().map(str::to_string);
                send(cx, &opened, current);
                let action = finished(cx, app, "current");
                assert_eq!(action["status"], "succeeded", "{action}");
                assert_eq!(action["result_status"], "rows");
                let after = state(cx, app);
                assert_eq!(schema_violations(&after), Vec::<String>::new());
                let tab = after["tabs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|tab| tab["id"] == action["tab_id"])
                    .expect("the tab the action names");
                assert_eq!(tab["result"]["preview"][0][0], "42");

                // A failed run is told apart from one that was delivered.
                send(cx, &opened, sql("broken", "SELECT * FROM no_such_table"));
                let action = finished(cx, app, "broken");
                assert_eq!(action["status"], "failed");
                assert_eq!(action["result_status"], "failed");
                assert!(action["error"].as_str().unwrap().contains("no_such_table"));

                // Two at once: the second used to be dropped while the first
                // ran, and would have run whichever tab was then in front.
                send(cx, &opened, sql("first", "SELECT 1 AS n"));
                send(cx, &opened, sql("second", "SELECT 2 AS n"));
                let first = finished(cx, app, "first");
                let second = finished(cx, app, "second");
                assert_eq!(first["status"], "succeeded", "{first}");
                assert_eq!(second["status"], "succeeded", "{second}");
                assert_ne!(first["tab_id"], second["tab_id"]);
                let shown = state(cx, app);
                let result_of = |action: &Value| {
                    shown["tabs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|tab| tab["id"] == action["tab_id"])
                        .unwrap()["result"]["preview"][0][0]
                        .clone()
                };
                assert_eq!(result_of(&first), "1");
                assert_eq!(result_of(&second), "2");

                // Nothing to run: opened, and no result to report.
                send(
                    cx,
                    &opened,
                    Request {
                        sql: Some("SELECT 3".into()),
                        request_id: Some("shown".into()),
                        ..Request::default()
                    },
                );
                let action = finished(cx, app, "shown");
                assert_eq!(action["status"], "opened");
                assert_eq!(action["result_status"], Value::Null);

                // Data that will not attach is a failure, not a delivery.
                send(
                    cx,
                    &opened,
                    Request {
                        paths: vec!["ducklocal_no_such_file_anywhere.csv".into()],
                        request_id: Some("missing".into()),
                        ..Request::default()
                    },
                );
                let action = finished(cx, app, "missing");
                assert_eq!(action["status"], "failed", "{action}");
                assert!(action["error"].is_string(), "{action}");

                // A request from an older command is carried out, untracked.
                let quiet = state(cx, app)["actions"].as_array().unwrap().len();
                send(
                    cx,
                    &opened,
                    Request {
                        sql: Some("SELECT 4".into()),
                        ..Request::default()
                    },
                );
                cx.run_until_parked();
                assert_eq!(state(cx, app)["actions"].as_array().unwrap().len(), quiet);
            });
        }
    }

    #[test]
    fn file_urls_decode_to_paths() {
        assert_eq!(
            file_url_path("file:///Users/admin/aiops2_overview.dash"),
            Some("/Users/admin/aiops2_overview.dash".to_string())
        );
        // Spaces and CJK arrive percent-encoded.
        assert_eq!(
            file_url_path("file:///Users/admin/My%20Reports/%E6%97%A5%E6%8A%A5.dash"),
            Some("/Users/admin/My Reports/日报.dash".to_string())
        );
        assert_eq!(
            file_url_path("file://localhost/Users/admin/x.dash"),
            Some("/Users/admin/x.dash".to_string())
        );
    }

    #[test]
    fn non_file_urls_are_not_documents() {
        assert_eq!(file_url_path("https://example.com/x.dash"), None);
        assert_eq!(file_url_path("file://"), None);
        assert_eq!(file_url_path("file:///bad%zz"), None);
        assert_eq!(file_url_path("file://other.example/reports/q.dash"), None);
        assert_eq!(file_url_path("file:///reports%00q.dash"), None);
        #[cfg(windows)]
        assert_eq!(
            file_url_path("file:///C:/reports/q.dash").as_deref(),
            Some("C:/reports/q.dash")
        );
    }
}
