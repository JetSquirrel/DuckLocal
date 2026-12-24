//! UI layer: title bar, sidebar, workspace, results, chart, status bar.

pub mod agent_avatar;
pub mod cell_copy;
pub mod cell_range;
pub mod cell_stats;
pub mod chart;
pub mod column_overview;
pub mod completion;
pub mod editor_keys;
pub mod encoding;
pub mod geo;
#[cfg(test)]
mod language_toggle_tests;
pub mod notebook;
pub mod palette;
pub mod past_runs;
pub mod result_filter;
pub mod results;
pub mod run;
pub mod run_target;
pub mod save_database;
pub mod scale;
#[cfg(feature = "scroll-bench")]
pub mod scroll_bench;
pub mod setup_dialog;
pub mod sidebar;
#[cfg(test)]
mod sidebar_builder_tests;
#[cfg(test)]
mod sidebar_metrics_tests;
#[cfg(test)]
mod sidebar_select_tests;
pub mod sql_format;
pub mod sql_highlight;
pub mod status_bar;
pub mod theme;
pub mod tiles;
pub mod title_bar;
pub mod tour;
pub mod unsigned_extensions;
pub mod update;
pub mod workspace;
pub mod workspaces;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Sizable, WindowExt};
use gpui_kit::{
    Action, App, Entity, KeyBinding, KeyBindingContextPredicate, PathPromptOptions, Window,
};
use serde::Deserialize;

use crate::i18n::{tr, trf};
use crate::storage::sources::MAX_FILES;
use crate::workspace::state::{
    self, AppState, AttachOutcome, OpenOutcome, OpenRequest, RequestReport,
};

gpui_kit::actions!(
    ducklocal,
    [
        RunQuery,
        RunAll,
        StopQuery,
        ToggleLivePreview,
        SaveSpec,
        SaveDatabase,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        ToggleSidebar,
        NewQuery,
        CloseTab,
        NextTab,
        PreviousTab,
        OpenData,
        OpenNotebook,
        OpenDashboard,
        ConnectAthena,
        OpenSetup,
        ToggleBaseMap,
        CheckForUpdates,
        ToggleUpdateCheck,
        OpenLogs,
        ShowTour,
        Quit
    ]
);

/// ⌘1–⌘8 bring that tab to the front, ⌘9 the last one, the way a browser
/// or an editor does. `index` past the end is the last tab.
#[derive(Clone, Action, PartialEq, Eq, Deserialize)]
#[action(namespace = ducklocal, no_json)]
pub struct ActivateTab {
    pub index: usize,
}

/// Key context that makes ⌘↵ reachable while the SQL editor is focused.
pub const WORKSPACE_KEY_CONTEXT: &str = "DuckLocal";

// `secondary` is ⌘ on macOS and Ctrl on Windows and Linux. `cmd` would be
// the Windows key there, which left every shortcut unreachable.
pub const RUN_QUERY_KEYSTROKE: &str = "secondary-enter";
const RUN_ALL_KEYSTROKE: &str = "secondary-shift-enter";
pub const SAVE_SPEC_KEYSTROKE: &str = "secondary-s";
const SAVE_DATABASE_KEYSTROKE: &str = "secondary-shift-s";
pub const TOGGLE_SIDEBAR_KEYSTROKE: &str = "secondary-b";

/// A binding whose `secondary-` resolves for this host. Only `KeyBinding::load`
/// knows the host; `KeyBinding::new` takes explicit modifiers and panics on
/// `secondary-`.
fn bind(keystrokes: &str, action: impl Action, context: Option<&str>, cx: &App) -> KeyBinding {
    let context = context.map(|context| KeyBindingContextPredicate::parse(context).unwrap().into());
    KeyBinding::load(keystrokes, Box::new(action), context, false, None, cx)
        .unwrap_or_else(|err| panic!("{keystrokes}: {err}"))
}

pub fn init(cx: &mut App) {
    let bindings = [
        bind(
            RUN_QUERY_KEYSTROKE,
            RunQuery,
            Some(WORKSPACE_KEY_CONTEXT),
            cx,
        ),
        bind(RUN_ALL_KEYSTROKE, RunAll, Some(WORKSPACE_KEY_CONTEXT), cx),
        bind(
            SAVE_SPEC_KEYSTROKE,
            SaveSpec,
            Some(WORKSPACE_KEY_CONTEXT),
            cx,
        ),
        bind(
            "secondary-shift-l",
            ToggleLivePreview,
            Some(WORKSPACE_KEY_CONTEXT),
            cx,
        ),
        // Interface size, with the keys every Mac app uses for it. Bound with
        // no context so they work wherever focus is, the editor included;
        // `secondary-+` is what a keyboard without a separate plus key sends
        // as shift-equals.
        bind("secondary-=", ZoomIn, None, cx),
        bind("secondary-+", ZoomIn, None, cx),
        bind("secondary--", ZoomOut, None, cx),
        bind("secondary-0", ZoomReset, None, cx),
        // Handled by the root view, which owns the layout, the tabs and the
        // title bar these commands act on.
        bind(TOGGLE_SIDEBAR_KEYSTROKE, ToggleSidebar, None, cx),
        bind("secondary-t", NewQuery, None, cx),
        bind("secondary-w", CloseTab, None, cx),
        bind("ctrl-tab", NextTab, None, cx),
        bind("ctrl-shift-tab", PreviousTab, None, cx),
        bind("secondary-o", OpenData, None, cx),
        bind(SAVE_DATABASE_KEYSTROKE, SaveDatabase, None, cx),
        bind("secondary-.", StopQuery, None, cx),
        bind("secondary-q", Quit, None, cx),
        // A notebook's Jupyter keys. ⌥↵ runs the cell and opens a new one
        // under it; Esc leaves the cell's editor for the notebook, where
        // A and B (handled by the notebook itself) add a cell above or below.
        bind(
            "alt-enter",
            notebook::RunAndInsertBelow,
            Some(notebook::NOTEBOOK_KEY_CONTEXT),
            cx,
        ),
        bind(
            "escape",
            notebook::EnterCommandMode,
            Some(notebook::NOTEBOOK_KEY_CONTEXT),
            cx,
        ),
    ];
    cx.bind_keys(bindings);
    cx.bind_keys(editor_keys::bindings(cx));
    cx.bind_keys(results::bindings(cx));
    let tabs: Vec<_> = (1..=9)
        .map(|n| {
            let index = if n == 9 { usize::MAX } else { n - 1 };
            bind(&format!("secondary-{n}"), ActivateTab { index }, None, cx)
        })
        .collect();
    cx.bind_keys(tabs);
    cx.on_action(|_: &ZoomIn, cx| scale::set(scale::current().larger(), cx));
    cx.on_action(|_: &ZoomOut, cx| scale::set(scale::current().smaller(), cx));
    cx.on_action(|_: &ZoomReset, cx| scale::set(scale::UiSize::Default, cx));
    cx.on_action(|_: &StopQuery, _| crate::compute::db::interrupt());
    // Quit asks first when it would lose tables or views held only in memory.
    cx.on_action(|_: &Quit, cx| save_database::quit(cx));
    cx.on_action(|_: &SaveDatabase, cx| save_database::save_from_menu(cx));
    cx.on_action(|_: &ToggleBaseMap, cx| {
        tiles::toggle(cx);
        if tiles::enabled(cx) {
            let server = tiles::server(cx);
            notify_network(trf("notify.network.tiles_on", &[&server]), cx);
        }
        // The item's check mark is part of the menu, built once.
        set_menus(cx);
    });
    cx.on_action(|_: &ShowTour, cx| tour::Tour::start_global(cx));
    cx.on_action(|_: &OpenLogs, cx| {
        if let Some(dir) = crate::workspace::crash::logs_dir() {
            std::fs::create_dir_all(&dir).ok();
            cx.open_with_system(&dir);
        }
    });
    cx.on_action(|_: &CheckForUpdates, cx| update::check(cx));
    cx.on_action(|_: &ToggleUpdateCheck, cx| {
        update::toggle_at_launch(cx);
        if update::at_launch(cx) {
            notify_network(tr("notify.network.update_check_on").to_string(), cx);
        }
        set_menus(cx);
    });
    // After the bindings: the menu bar reads each item's shortcut from the
    // keymap at the moment it is built.
    set_menus(cx);
    update::on_launch(cx);
}

/// Run `f` against the active window — or the first open one when the app is
/// in the background — once any current window borrow ends. No-op when no
/// window is open (for example in headless tests).
fn with_window(cx: &mut App, f: impl FnOnce(&mut Window, &mut App) + 'static) {
    cx.defer(move |cx| {
        let Some(window) = cx.active_window().or_else(|| cx.windows().first().copied()) else {
            return;
        };
        window.update(cx, move |_, window, cx| f(window, cx)).ok();
    });
}

/// Someone just turned on something that reaches the network: say where it
/// goes, once, as they do it. See docs/network-and-privacy.md.
fn notify_network(message: String, cx: &mut App) {
    with_window(cx, move |window, cx| {
        window.push_notification(Notification::info(message), cx);
    });
}

/// Tell the user an update has finished downloading and offer a one-click
/// restart to install it.
pub(crate) fn notify_update_ready(tag: String, cx: &mut App) {
    with_window(cx, move |window, cx| {
        window.push_notification(
            Notification::info(trf("notify.update.ready", &[&tag]))
                .title(tr("notify.update.ready.title"))
                .action(|_, _, cx| {
                    Button::new("restart-for-update")
                        .primary()
                        .small()
                        .label(tr("notify.update.restart_now"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.dismiss(window, cx);
                            update::restart(cx);
                        }))
                }),
            cx,
        );
    });
}

/// Surface an update error as a toast so a failed download or restart is not
/// buried in the status bar tooltip.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn notify_update_failed(error: String, cx: &mut App) {
    with_window(cx, move |window, cx| {
        window.push_notification(
            Notification::error(trf("notify.update.failed", &[&error]))
                .title(tr("notify.update.failed.title")),
            cx,
        );
    });
}

/// The menu bar: every command the window has, with its shortcut, where a
/// Mac user looks for it. Rebuilt when the language changes.
pub fn set_menus(cx: &mut App) {
    use gpui_kit::component::input;
    use gpui_kit::{Menu, MenuItem};
    let menu = |name: &'static str, items: Vec<MenuItem>| Menu {
        name: tr(name).into(),
        items,
        disabled: false,
    };
    let base_map = tiles::enabled(cx);
    let update_at_launch = update::at_launch(cx);
    cx.set_menus(vec![
        Menu {
            name: "DuckLocal".into(),
            items: vec![
                MenuItem::action(tr("setup.open"), OpenSetup),
                MenuItem::Separator,
                MenuItem::action(tr("menu.check_updates"), CheckForUpdates),
                MenuItem::action(tr("menu.check_updates_at_launch"), ToggleUpdateCheck)
                    .checked(update_at_launch),
                MenuItem::Separator,
                MenuItem::action(tr("menu.show_tour"), ShowTour),
                MenuItem::action(tr("menu.open_logs"), OpenLogs),
                MenuItem::Separator,
                MenuItem::action(tr("menu.quit"), Quit),
            ],
            disabled: false,
        },
        menu(
            "menu.file",
            vec![
                MenuItem::action(tr("workspace.new_query"), NewQuery),
                MenuItem::action(tr("title_bar.open_data"), OpenData),
                MenuItem::Separator,
                MenuItem::action(tr("dashboard.save"), SaveSpec),
                MenuItem::action(tr("menu.save_database"), SaveDatabase),
                MenuItem::action(tr("menu.close_tab"), CloseTab),
                MenuItem::action(tr("menu.next_tab"), NextTab),
                MenuItem::action(tr("menu.previous_tab"), PreviousTab),
            ],
        ),
        menu(
            "menu.edit",
            vec![
                MenuItem::action(tr("menu.undo"), input::Undo),
                MenuItem::action(tr("menu.redo"), input::Redo),
                MenuItem::Separator,
                MenuItem::action(tr("menu.cut"), input::Cut),
                MenuItem::action(tr("menu.copy"), input::Copy),
                MenuItem::action(tr("menu.paste"), input::Paste),
                MenuItem::action(tr("menu.select_all"), input::SelectAll),
            ],
        ),
        menu(
            "menu.query",
            vec![
                MenuItem::action(tr("workspace.run"), RunQuery),
                MenuItem::action(tr("workspace.run_all"), RunAll),
                MenuItem::action(tr("workspace.stop"), StopQuery),
                MenuItem::Separator,
                MenuItem::action(tr("menu.live_preview"), ToggleLivePreview),
            ],
        ),
        menu(
            "menu.view",
            vec![
                MenuItem::action(tr("menu.toggle_sidebar"), ToggleSidebar),
                MenuItem::Separator,
                MenuItem::action(tr("menu.zoom_in"), ZoomIn),
                MenuItem::action(tr("menu.zoom_out"), ZoomOut),
                MenuItem::action(tr("menu.zoom_reset"), ZoomReset),
                MenuItem::Separator,
                MenuItem::action(tr("menu.base_map"), ToggleBaseMap).checked(base_map),
            ],
        ),
    ]);
}

/// Run an "open these paths" request off the UI thread and apply the result.
///
/// This is the one path request shared by dropped files and the pickers, so a
/// drop and a chosen file cannot behave differently.
pub fn open_paths(state: Entity<AppState>, paths: Vec<String>, window: &mut Window, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    run_open_request(state, OpenRequest::Paths(paths), false, window, cx);
}

pub fn open_dialog_path(state: Entity<AppState>, path: String, window: &mut Window, cx: &mut App) {
    run_open_request(state, OpenRequest::DialogPath(path), false, window, cx);
}

/// Attach the database at `path` beside the open one, then reload the catalog.
pub fn attach_database(
    state: Entity<AppState>,
    path: String,
    read_only: bool,
    window: &mut Window,
    cx: &mut App,
) {
    change_databases(
        state,
        move || crate::compute::databases::attach_database(&path, read_only),
        "notify.database.attached",
        "notify.database.attach_failed",
        window,
        cx,
    );
}

/// Detach a database and forget it, then reload the catalog.
pub fn detach_database(state: Entity<AppState>, alias: String, window: &mut Window, cx: &mut App) {
    change_databases(
        state,
        move || crate::compute::databases::detach_database(&alias).map(|()| alias),
        "notify.database.detached",
        "notify.database.detach_failed",
        window,
        cx,
    );
}

/// Run an attach or detach off the UI thread and show what it did. `change`
/// answers the alias it acted on, for the notification.
fn change_databases(
    state: Entity<AppState>,
    change: impl FnOnce() -> anyhow::Result<String> + Send + 'static,
    done: &'static str,
    failed: &'static str,
    window: &mut Window,
    cx: &mut App,
) {
    state.update(cx, |state, cx| state.begin_open(cx));
    window
        .spawn(cx, async move |cx| {
            let (result, catalog, search_path) = crate::storage::epoch::unblock(move || {
                let result = change();
                let catalog = crate::compute::catalog::load_catalog().unwrap_or_default();
                // A detach can move the session off the database it used.
                let search_path = crate::compute::script::search_path();
                (result, catalog, search_path)
            })
            .await;
            cx.update(move |window, cx| {
                state.update(cx, |state, cx| {
                    state.end_open(cx);
                    state.set_catalog(catalog, cx);
                    state.set_search_path(search_path, cx);
                });
                match result {
                    Ok(alias) => window.push_notification(trf(done, &[&alias]), cx),
                    Err(e) => window
                        .push_notification(Notification::error(trf(failed, &[&e.to_string()])), cx),
                }
            })
            .ok();
        })
        .detach();
}

/// Open the in-memory connection, re-attaching the registered files: the way
/// back from a database connection that is no longer wanted. The next launch
/// starts in memory too.
pub fn open_memory(state: Entity<AppState>, window: &mut Window, cx: &mut App) {
    run_open_request(state, OpenRequest::Memory, false, window, cx);
}

/// Carry out `request` off the UI thread and apply what it produced. One
/// that would leave tables or views behind in the in-memory database is not
/// carried out: the window asks, and the answer runs it again, with
/// `discard_unsaved` when the answer was to let them go.
pub(crate) fn run_open_request(
    state: Entity<AppState>,
    request: OpenRequest,
    discard_unsaved: bool,
    window: &mut Window,
    cx: &mut App,
) {
    state.update(cx, |state, cx| state.begin_open(cx));
    window
        .spawn(cx, async move |cx| {
            let asked = request.clone();
            let result =
                crate::storage::epoch::unblock(move || state::open(&asked, discard_unsaved)).await;
            cx.update(move |window, cx| {
                state.update(cx, |state, cx| state.end_open(cx));
                match result {
                    Ok(outcome) => {
                        apply_open_outcome(state, outcome, window, cx);
                        if matches!(request, OpenRequest::AllowUnsigned) {
                            window.push_notification(tr("notify.extensions.unsigned_allowed"), cx);
                        }
                    }
                    Err(e) => {
                        // Whoever sent the request (an agent's `ducklocal
                        // open`, say) reads it as not done, which it is not.
                        state.update(cx, |state, _| state.note_open_failure(e.to_string()));
                        if let Some(unsaved) = e.downcast_ref::<state::UnsavedWork>() {
                            return save_database::confirm_open(
                                state,
                                unsaved.count,
                                request,
                                window,
                                cx,
                            );
                        }
                        window.push_notification(
                            Notification::error(trf("notify.open.failed", &[&e.to_string()])),
                            cx,
                        )
                    }
                }
            })
            .ok();
        })
        .detach();
}

/// Which entries the system picker accepts.
#[derive(Clone, Copy)]
pub enum PickerTarget {
    /// Data files only.
    Files,
    /// One folder, whose data files are expanded recursively.
    Folder,
}

impl PickerTarget {
    fn options(self, prompt: &'static str) -> PathPromptOptions {
        PathPromptOptions {
            files: matches!(self, PickerTarget::Files),
            directories: matches!(self, PickerTarget::Folder),
            multiple: matches!(self, PickerTarget::Files),
            prompt: Some(prompt.into()),
        }
    }
}

/// Ask the system picker for entries of `target` and open the selection.
/// Nothing happens when the user cancels.
pub fn pick_paths(
    state: Entity<AppState>,
    target: PickerTarget,
    prompt: &'static str,
    window: &mut Window,
    cx: &mut App,
) {
    let rx = cx.prompt_for_paths(target.options(prompt));
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let paths: Vec<String> = paths
                .iter()
                .map(|path| path.to_string_lossy().to_string())
                .collect();
            cx.update(move |window, cx| open_paths(state, paths, window, cx))
                .ok();
        })
        .detach();
}

/// Apply what an open request produced: the connection when a database was
/// opened, the sidebar's data either way, and one notification per outcome.
pub fn apply_open_outcome(
    state: Entity<AppState>,
    outcome: OpenOutcome,
    window: &mut Window,
    cx: &mut App,
) {
    let (connected, attach) = match outcome {
        OpenOutcome::Connected(connected) => (
            Some((
                connected.target,
                connected.server,
                connected.database_error,
                connected.search_path,
            )),
            connected.attach,
        ),
        OpenOutcome::Attached(attach) => (None, attach),
    };
    let database_error = connected
        .as_ref()
        .and_then(|(_, _, error, _)| error.clone());
    let AttachOutcome {
        report,
        catalog,
        history,
        attached,
    } = attach;

    state.update(cx, |state, cx| match connected {
        Some((target, server, _, search_path)) => {
            state.set_connection(target, server, catalog, cx);
            state.set_search_path(search_path, cx);
            state.set_history(history, cx);
            state.set_attached_files(attached, cx);
        }
        None => {
            state.set_catalog(catalog, cx);
            state.set_history(history, cx);
            state.set_attached_files(attached, cx);
        }
    });

    // The notifications are the person's; an agent's request reads this.
    let failure = database_error
        .clone()
        .or_else(|| report.problems.first().cloned())
        .or_else(|| report.failed.first().cloned());
    if let Some(failure) = failure {
        state.update(cx, |state, _| state.note_open_failure(failure));
    }
    if let Some(error) = database_error {
        window.push_notification(
            Notification::error(trf("notify.connect.failed", &[&error])),
            cx,
        );
    }
    notify_request_report(&report, window, cx);
}

/// One notification per request: what was attached, then what went wrong.
/// Failures are collapsed to the first message plus a count — a folder of
/// unreadable files should not bury the window in toasts.
pub fn notify_request_report(report: &RequestReport, window: &mut Window, cx: &mut App) {
    for problem in &report.problems {
        window.push_notification(Notification::error(problem.clone()), cx);
    }

    match report.created.len() {
        0 => {}
        1 => window.push_notification(trf("notify.attach.success", &[&report.created[0]]), cx),
        count => window.push_notification(trf("notify.attach.count", &[&count.to_string()]), cx),
    }

    if let Some(first) = report.failed.first() {
        window.push_notification(Notification::error(first.clone()), cx);
        if report.failed.len() > 1 {
            let remaining = (report.failed.len() - 1).to_string();
            window.push_notification(
                Notification::error(trf("notify.attach.more_failed", &[&remaining])),
                cx,
            );
        }
    }

    if report.truncated {
        window.push_notification(
            trf("notify.attach.truncated", &[&MAX_FILES.to_string()]),
            cx,
        );
    }
}
