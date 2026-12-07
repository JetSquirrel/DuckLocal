//! UI layer: title bar, sidebar, workspace, results, chart, status bar.

pub mod agent_avatar;
pub mod chart;
pub mod completion;
pub mod encoding;
pub mod geo;
#[cfg(test)]
mod language_toggle_tests;
pub mod palette;
pub mod results;
pub mod scale;
#[cfg(feature = "scroll-bench")]
pub mod scroll_bench;
pub mod setup_dialog;
pub mod sidebar;
#[cfg(test)]
mod sidebar_select_tests;
pub mod status_bar;
pub mod theme;
pub mod tiles;
pub mod title_bar;
pub mod tour;
pub mod update;
pub mod workspace;

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::button::Button;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{v_flex, ActiveTheme, Icon, Sizable, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use serde::Deserialize;

use crate::i18n::{tr, trf};
use crate::sources::MAX_FILES;
use crate::state::{self, AppState, AttachOutcome, OpenOutcome, RequestReport};

gpui_kit::actions!(
    ducklocal,
    [
        RunQuery,
        FindResult,
        StopQuery,
        SaveSpec,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        ToggleSidebar,
        NewQuery,
        CloseTab,
        NextTab,
        PreviousTab,
        OpenData,
        OpenSetup,
        ToggleBaseMap,
        CheckForUpdates,
        ToggleUpdateCheck,
        OpenLogs,
        ShowTour,
        Quit
    ]
);

/// ⌘1–⌘8 bring that tab to the front, ⌘9 the last one (`usize::MAX`).
#[derive(Clone, Action, PartialEq, Eq, Deserialize)]
#[action(namespace = ducklocal, no_json)]
pub struct ActivateTab {
    pub index: usize,
}

pub const WORKSPACE_KEY_CONTEXT: &str = "DuckLocal";
pub const RUN_QUERY_KEYSTROKE: &str = "secondary-enter";
pub const SAVE_SPEC_KEYSTROKE: &str = "secondary-s";
pub const TOGGLE_SIDEBAR_KEYSTROKE: &str = "secondary-b";

/// `KeyBinding::load` resolves `secondary-` for the host OS (`KeyBinding::new` panics on it).
fn bind(keystrokes: &str, action: impl Action, context: Option<&str>, cx: &App) -> KeyBinding {
    let context = context.map(|c| KeyBindingContextPredicate::parse(c).unwrap().into());
    KeyBinding::load(keystrokes, Box::new(action), context, false, None, cx)
        .unwrap_or_else(|err| panic!("{keystrokes}: {err}"))
}

pub fn init(cx: &mut App) {
    let ws = Some(WORKSPACE_KEY_CONTEXT);
    cx.bind_keys([
        bind("secondary-f", FindResult, Some("ResultGrid"), cx),
        bind(RUN_QUERY_KEYSTROKE, RunQuery, ws, cx),
        bind(SAVE_SPEC_KEYSTROKE, SaveSpec, ws, cx),
        bind("secondary-=", ZoomIn, None, cx),
        bind("secondary-+", ZoomIn, None, cx),
        bind("secondary--", ZoomOut, None, cx),
        bind("secondary-0", ZoomReset, None, cx),
        bind(TOGGLE_SIDEBAR_KEYSTROKE, ToggleSidebar, None, cx),
        bind("secondary-t", NewQuery, None, cx),
        bind("secondary-w", CloseTab, None, cx),
        bind("ctrl-tab", NextTab, None, cx),
        bind("ctrl-shift-tab", PreviousTab, None, cx),
        bind("secondary-o", OpenData, None, cx),
        bind("secondary-.", StopQuery, None, cx),
        bind("secondary-q", Quit, None, cx),
    ]);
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
    cx.on_action(|_: &StopQuery, _| crate::db::interrupt());
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &ToggleBaseMap, cx| {
        tiles::toggle(cx);
        set_menus(cx);
    });
    cx.on_action(|_: &ShowTour, cx| tour::Tour::start_global(cx));
    cx.on_action(|_: &OpenLogs, cx| {
        if let Some(dir) = crate::crash::logs_dir() {
            std::fs::create_dir_all(&dir).ok();
            cx.open_with_system(&dir);
        }
    });
    cx.on_action(|_: &CheckForUpdates, cx| update::check(cx));
    cx.on_action(|_: &ToggleUpdateCheck, cx| {
        update::toggle_at_launch(cx);
        set_menus(cx);
    });
    set_menus(cx);
    update::on_launch(cx);
}

pub fn set_menus(cx: &mut App) {
    use gpui_kit::component::input;
    fn menu(name: impl Into<SharedString>, items: Vec<MenuItem>) -> Menu {
        Menu {
            name: name.into(),
            items,
            disabled: false,
        }
    }
    fn item(key: &'static str, action: impl Action) -> MenuItem {
        MenuItem::action(tr(key), action)
    }
    let sep = || MenuItem::Separator;
    let at_launch = update::at_launch(cx);
    let base_map = tiles::enabled(cx);
    cx.set_menus(vec![
        menu(
            "DuckLocal",
            vec![
                item("setup.open", OpenSetup),
                sep(),
                item("menu.check_updates", CheckForUpdates),
                item("menu.check_updates_at_launch", ToggleUpdateCheck).checked(at_launch),
                sep(),
                item("menu.show_tour", ShowTour),
                item("menu.open_logs", OpenLogs),
                sep(),
                item("menu.quit", Quit),
            ],
        ),
        menu(
            tr("menu.file"),
            vec![
                item("workspace.new_query", NewQuery),
                item("title_bar.open_data", OpenData),
                sep(),
                item("dashboard.save", SaveSpec),
                item("menu.close_tab", CloseTab),
                item("menu.next_tab", NextTab),
                item("menu.previous_tab", PreviousTab),
            ],
        ),
        menu(
            tr("menu.edit"),
            vec![
                item("menu.undo", input::Undo),
                item("menu.redo", input::Redo),
                sep(),
                item("menu.cut", input::Cut),
                item("menu.copy", input::Copy),
                item("menu.paste", input::Paste),
                item("menu.select_all", input::SelectAll),
            ],
        ),
        menu(
            tr("menu.query"),
            vec![
                item("workspace.run", RunQuery),
                item("workspace.stop", StopQuery),
            ],
        ),
        menu(
            tr("menu.view"),
            vec![
                item("menu.toggle_sidebar", ToggleSidebar),
                sep(),
                item("menu.zoom_in", ZoomIn),
                item("menu.zoom_out", ZoomOut),
                item("menu.zoom_reset", ZoomReset),
                sep(),
                item("menu.base_map", ToggleBaseMap).checked(base_map),
            ],
        ),
    ]);
}

fn spawn_open<T: Send + 'static>(
    state: Entity<AppState>,
    work: impl FnOnce() -> T + Send + 'static,
    apply: impl FnOnce(Entity<AppState>, T, &mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    state.update(cx, |state, cx| state.begin_open(cx));
    window
        .spawn(cx, async move |cx| {
            let output = smol::unblock(work).await;
            cx.update(move |window, cx| {
                state.update(cx, |state, cx| state.end_open(cx));
                apply(state, output, window, cx);
            })
            .ok();
        })
        .detach();
}

pub fn open_paths(state: Entity<AppState>, paths: Vec<String>, window: &mut Window, cx: &mut App) {
    if !paths.is_empty() {
        run_open_request(
            state,
            move || state::open_request(&paths, false),
            window,
            cx,
        );
    }
}

pub fn open_dialog_path(state: Entity<AppState>, path: String, window: &mut Window, cx: &mut App) {
    run_open_request(state, move || state::open_dialog_path(&path), window, cx);
}

pub fn open_memory(state: Entity<AppState>, window: &mut Window, cx: &mut App) {
    run_open_request(state, || state::open_request(&[], true), window, cx);
}

pub fn attach_database(
    state: Entity<AppState>,
    path: String,
    read_only: bool,
    window: &mut Window,
    cx: &mut App,
) {
    change_databases(
        state,
        move || state::attach_database(&path, read_only),
        "notify.database.attached",
        "notify.database.attach_failed",
        window,
        cx,
    );
}

pub fn detach_database(state: Entity<AppState>, alias: String, window: &mut Window, cx: &mut App) {
    change_databases(
        state,
        move || state::detach_database(&alias).map(|()| alias),
        "notify.database.detached",
        "notify.database.detach_failed",
        window,
        cx,
    );
}

fn change_databases(
    state: Entity<AppState>,
    change: impl FnOnce() -> anyhow::Result<String> + Send + 'static,
    done: &'static str,
    failed: &'static str,
    window: &mut Window,
    cx: &mut App,
) {
    spawn_open(
        state,
        move || {
            let result = change();
            let catalog = crate::schema::load_catalog().unwrap_or_default();
            let search_path =
                crate::db::with_connection(|conn| Ok(crate::script::search_path_of(conn)))
                    .unwrap_or(None);
            (result, catalog, search_path)
        },
        move |state, (result, catalog, search_path), window, cx| {
            state.update(cx, |state, cx| {
                state.set_catalog(catalog, cx);
                state.set_search_path(search_path, cx);
            });
            match result {
                Ok(alias) => window.push_notification(trf(done, &[&alias]), cx),
                Err(e) => window
                    .push_notification(Notification::error(trf(failed, &[&e.to_string()])), cx),
            }
        },
        window,
        cx,
    );
}

fn run_open_request(
    state: Entity<AppState>,
    request: impl FnOnce() -> anyhow::Result<OpenOutcome> + Send + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    spawn_open(
        state,
        request,
        |state, result, window, cx| match result {
            Ok(outcome) => apply_open_outcome(state, outcome, window, cx),
            Err(e) => window.push_notification(
                Notification::error(trf("notify.open.failed", &[&e.to_string()])),
                cx,
            ),
        },
        window,
        cx,
    );
}

#[derive(Clone, Copy)]
pub enum PickerTarget {
    Files,
    Folder,
}

pub fn pick_paths(
    state: Entity<AppState>,
    target: PickerTarget,
    prompt: &'static str,
    window: &mut Window,
    cx: &mut App,
) {
    let is_files = matches!(target, PickerTarget::Files);
    let rx = cx.prompt_for_paths(PathPromptOptions {
        files: is_files,
        directories: !is_files,
        multiple: is_files,
        prompt: Some(prompt.into()),
    });
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let paths = paths
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            cx.update(move |window, cx| open_paths(state, paths, window, cx))
                .ok();
        })
        .detach();
}

pub fn apply_open_outcome(
    state: Entity<AppState>,
    outcome: OpenOutcome,
    window: &mut Window,
    cx: &mut App,
) {
    let (
        connected,
        AttachOutcome {
            report,
            catalog,
            history,
            attached,
        },
    ) = match outcome {
        OpenOutcome::Connected(c) => (
            Some((c.target, c.server, c.database_error, c.search_path)),
            c.attach,
        ),
        OpenOutcome::Attached(attach) => (None, attach),
    };
    let database_error = connected.as_ref().and_then(|(_, _, err, _)| err.clone());
    state.update(cx, |state, cx| {
        if let Some((target, server, _, search_path)) = connected {
            state.set_connection(target, server, catalog, cx);
            state.set_search_path(search_path, cx);
        } else {
            state.set_catalog(catalog, cx);
        }
        state.set_history(history, cx);
        state.set_attached_files(attached, cx);
    });
    if let Some(error) = database_error {
        window.push_notification(
            Notification::error(trf("notify.connect.failed", &[&error])),
            cx,
        );
    }
    notify_request_report(&report, window, cx);
}

pub fn notify_request_report(report: &RequestReport, window: &mut Window, cx: &mut App) {
    for problem in &report.problems {
        window.push_notification(Notification::error(problem.clone()), cx);
    }
    match report.created.len() {
        0 => {}
        1 => window.push_notification(trf("notify.attach.success", &[&report.created[0]]), cx),
        n => window.push_notification(trf("notify.attach.count", &[&n.to_string()]), cx),
    }
    if let Some(first) = report.failed.first() {
        window.push_notification(Notification::error(first.clone()), cx);
        if report.failed.len() > 1 {
            let more = (report.failed.len() - 1).to_string();
            window.push_notification(
                Notification::error(trf("notify.attach.more_failed", &[&more])),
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

// --- Shared GPUI chrome helpers ---

pub(crate) fn empty_state(text: impl Into<SharedString>, cx: &App) -> AnyElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .p_4()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .text_center()
                .child(text.into()),
        )
        .into_any_element()
}

pub(crate) fn loading_state(label: impl Into<SharedString>, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .child(Spinner::new().large().color(muted))
        .child(div().text_sm().text_color(muted).child(label.into()))
        .into_any_element()
}

pub(crate) fn centered_notice(
    icon: impl Into<Icon>,
    icon_color: Hsla,
    title: impl Into<SharedString>,
    detail: Option<(SharedString, Hsla)>,
    muted_title: bool,
    cx: &App,
) -> AnyElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .gap_3()
        .p_6()
        .child(icon.into().large().text_color(icon_color))
        .child(
            div()
                .text_center()
                .when(muted_title, |d| {
                    d.text_sm().text_color(cx.theme().muted_foreground)
                })
                .when(!muted_title, |d| d.font_weight(FontWeight::MEDIUM))
                .child(title.into()),
        )
        .when_some(detail, |this, (text, color)| {
            this.child(
                div()
                    .text_xs()
                    .text_color(color)
                    .max_w_96()
                    .text_center()
                    .child(text),
            )
        })
        .into_any_element()
}

pub(crate) fn banner(
    bg: Hsla,
    title: impl Into<SharedString>,
    body: impl Into<SharedString>,
    cx: &App,
) -> Div {
    v_flex()
        .flex_none()
        .gap_1()
        .px_3()
        .py_2()
        .border_b_1()
        .border_color(cx.theme().border)
        .bg(bg)
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .child(title.into()),
        )
        .child(muted_xs(body, cx))
}

pub(crate) fn muted_xs(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

pub(crate) fn bounds_probe(cell: Rc<Cell<Option<Bounds<Pixels>>>>) -> AnyElement {
    canvas(move |b, _, _| cell.set(Some(b)), |_, _, _, _| {})
        .absolute()
        .inset_0()
        .into_any_element()
}

pub(crate) fn tooltip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView {
    let text = text.into();
    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
}

pub(crate) fn dialog_cancel_button() -> Button {
    Button::new("cancel")
        .outline()
        .label(tr("common.cancel"))
        .on_click(|_, window, cx| window.close_dialog(cx))
}

pub(crate) fn dialog_footer(primary: impl IntoElement) -> DialogFooter {
    DialogFooter::new()
        .child(dialog_cancel_button())
        .child(primary)
}

pub(crate) fn panel_frame(boxed: bool, radius: f32, cx: &App) -> Div {
    div()
        .size_full()
        .relative()
        .overflow_hidden()
        .when(boxed, |this| {
            this.bg(palette::panel(cx))
                .border_1()
                .border_color(cx.theme().border)
                .rounded(px(radius))
        })
}
