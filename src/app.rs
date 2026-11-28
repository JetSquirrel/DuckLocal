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
    String::from_utf8(decoded).ok()
}

use crate::i18n::{tr, trf};
use crate::state::{self, AppState};
use crate::ui::sidebar::Sidebar;
use crate::ui::status_bar::StatusBarView;
use crate::ui::title_bar::TitleBarView;
use crate::ui::tour::{NeedsEditor, Tour};
use crate::ui::workspace::Workspace;
use crate::ui::{
    apply_open_outcome, open_paths, ActivateTab, CloseTab, NewQuery, NextTab, OpenData, OpenSetup,
    PreviousTab, ToggleSidebar,
};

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
}

impl DuckLocalApp {
    /// `paths` are the command-line arguments: data files, folders, patterns,
    /// a database file to open instead of the in-memory connection, or a
    /// `.dash` spec to open as a tab.
    pub fn new(paths: Vec<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.new(AppState::new);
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
            let (tabs, crashed, show_tour, result) = smol::unblock(move || {
                crate::history::init().ok();
                // Read whatever the open below does: a launch whose data fails
                // to open still gets its tabs back, and still hears about a
                // crash. Read here rather than in the workspace: this is the
                // one place in the app already off the UI thread with the
                // history store open.
                let query_tabs = crate::query_tabs::restore();
                let remembered_dashboards = crate::spec::tabs::restore();
                // A `.dash` file is a dashboard, not data: it opens as a tab,
                // and the rest of the command line keeps the behaviour it had.
                let (dashboards, data) = crate::spec::tabs::split(paths);
                let crashed = crate::crash::take_pending();
                let show_tour = crate::ui::tour::offer_at_launch();
                let result = (|| {
                    let outcome = state::open_request(&data, true)?;
                    // One invitation at a time: with the guide open, the setup
                    // offer waits for the next launch, still unspent.
                    let offer_setup = !show_tour && crate::setup::offer_once();
                    Ok::<_, anyhow::Error>((outcome, offer_setup))
                })();
                (
                    (query_tabs, remembered_dashboards, dashboards),
                    crashed,
                    show_tour,
                    result,
                )
            })
            .await;
            let (query_tabs, remembered_dashboards, dashboards) = tabs;

            this.update_in(cx, |this, window, cx| {
                this.started = true;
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
                // The dashboards come back whether or not the data opened: a
                // launch that failed to open a file must not lose them, and
                // the next tab closed would have written them off for good.
                let named_dashboards = !dashboards.is_empty();
                this.workspace.update(cx, |ws, cx| {
                    // The remembered ones first, so a dashboard named on the
                    // command line opens last: in front, which is what asking
                    // for it means.
                    for spec in &remembered_dashboards.specs {
                        ws.open_dashboard(std::path::PathBuf::from(&spec.path), window, cx);
                    }
                    for path in dashboards {
                        ws.open_dashboard(path, window, cx);
                    }
                    // Written once, whole, now that they are all back.
                    ws.dashboards_restored(cx);
                    // The query tab that was in front last time is again,
                    // unless a dashboard was just asked for.
                    match query_in_front.filter(|_| !named_dashboards) {
                        Some(index) => ws.activate_tab(index, window, cx),
                        None => ws.focus_active_editor(window, cx),
                    }
                });
                // A remembered dashboard that is gone, or is no longer one, is
                // named rather than silently dropped.
                for problem in remembered_dashboards.problems {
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
                                                crate::ui::setup_dialog::open(window, cx);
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
        // on a slow poll, once startup's own open has landed, and open them
        // like a drop on the window. The task ends with
        // the window: `update_in` fails once the view is gone.
        cx.spawn_in(window, async move |this, cx| {
            loop {
                smol::Timer::after(Duration::from_millis(200)).await;
                match this.read_with(cx, |this, _| this.started) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(_) => break,
                }
                let paths: Vec<String> = std::mem::take(
                    &mut *FINDER_OPENS.lock().unwrap_or_else(PoisonError::into_inner),
                );
                let requests = crate::remote::take_pending();
                let state_wanted = crate::remote::state_wanted();
                let presence = crate::remote::take_presence();
                if paths.is_empty() && requests.is_empty() && !state_wanted && presence.is_empty() {
                    continue;
                }
                if this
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
                            crate::remote::answer_state(this.snapshot(cx));
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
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
        let (dashboards, data) = crate::spec::tabs::split(requested);
        for path in dashboards {
            self.workspace
                .update(cx, |ws, cx| ws.open_dashboard(path, window, cx));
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
        request: crate::remote::Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.activate_window();
        self.open_external(request.paths, window, cx);
        let Some(sql) = request.sql else {
            return;
        };
        let tab_id = self.workspace.update(cx, |ws, cx| {
            ws.open_query_tab(sql, request.title, window, cx)
        });
        if !request.run {
            return;
        }
        // The SQL may name what the paths attach, and attaching is off the
        // UI thread: run once no open request or earlier query is in flight,
        // targeting the exact tab this request opened.
        let state = self.state.clone();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let status = this.read_with(cx, |this, cx| {
                    let ws = this.workspace.read(cx);
                    if !ws.has_tab(tab_id) {
                        return None;
                    }
                    Some(state.read(cx).is_opening() || ws.is_busy())
                });
                match status {
                    Ok(Some(true)) => {
                        smol::Timer::after(Duration::from_millis(50)).await;
                    }
                    Ok(Some(false)) => break,
                    Ok(None) | Err(_) => return,
                }
            }
            this.update_in(cx, |this, window, cx| {
                this.workspace
                    .update(cx, |ws, cx| ws.run_tab(tab_id, window, cx));
            })
            .ok();
        })
        .detach();
    }

    /// What the window shows, for `ducklocal open --state`: the database, the files
    /// attached to it, and the workspace's tabs.
    fn snapshot(&self, cx: &App) -> serde_json::Value {
        use serde_json::json;
        let state = self.state.read(cx);
        let mut snapshot = self.workspace.read(cx).snapshot(cx);
        snapshot["database"] = match &state.target {
            Some(crate::db::DatabaseTarget::File(path)) => json!(path),
            Some(crate::db::DatabaseTarget::Memory) => json!(":memory:"),
            None => serde_json::Value::Null,
        };
        snapshot["attached"] = json!(state
            .attached_files
            .iter()
            .map(|file| json!({
                "path": file.path,
                "name": file.view_name,
                "rows": file.row_count,
            }))
            .collect::<Vec<_>>());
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
                crate::ui::setup_dialog::open(window, cx);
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
                                    .size(crate::ui::scale::design(280.))
                                    .size_range(
                                        crate::ui::scale::design(220.)
                                            ..crate::ui::scale::design(420.),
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
                                            .child(crate::ui::tour::anchor(
                                                crate::ui::tour::Target::Sidebar,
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
    }
}
