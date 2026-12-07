//! Root view composing title bar, sidebar, workspace, status bar, and tour overlay.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::{v_flex, ActiveTheme, Sizable, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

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

static FINDER_OPENS: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub(crate) fn queue_finder_open(url: &str) {
    if let Some(path) = file_url_path(url) {
        FINDER_OPENS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(path);
    }
}

fn file_url_path(url: &str) -> Option<String> {
    let rest = url.strip_prefix("file://")?;
    let encoded = &rest[rest.find('/')?..];
    let mut decoded = Vec::with_capacity(encoded.len());
    let mut bytes = encoded.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let hi = (bytes.next()? as char).to_digit(16)? as u8;
            let lo = (bytes.next()? as char).to_digit(16)? as u8;
            decoded.push(hi << 4 | lo);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).ok()
}

pub struct DuckLocalApp {
    state: Entity<AppState>,
    title_bar: Entity<TitleBarView>,
    sidebar: Entity<Sidebar>,
    workspace: Entity<Workspace>,
    status_bar: Entity<StatusBarView>,
    tour: Entity<Tour>,
    started: bool,
}

impl DuckLocalApp {
    pub fn new(paths: Vec<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.new(AppState::new);
        let workspace = cx.new(|cx| Workspace::new(state.clone(), window, cx));
        let sidebar = cx.new(|cx| Sidebar::new(state.clone(), workspace.clone(), window, cx));
        let title_bar = cx.new(|cx| TitleBarView::new(state.clone(), cx));
        let status_bar = cx.new(|cx| StatusBarView::new(state.clone(), cx));
        let tour = cx.new(Tour::new);
        cx.subscribe(&state, |_, _, _: &state::SidebarToggled, cx| cx.notify())
            .detach();
        cx.subscribe_in(&tour, window, |this, _, _: &NeedsEditor, window, cx| {
            this.workspace
                .update(cx, |ws, cx| ws.show_editor(window, cx));
        })
        .detach();

        let open_state = state.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (tabs, crashed, show_tour, result) = smol::unblock(move || {
                crate::history::init().ok();
                let query_tabs = crate::query_tabs::restore();
                let remembered_dashboards = crate::spec::tabs::restore();
                let (dashboards, data) = crate::spec::tabs::split(paths);
                let crashed = crate::crash::take_pending();
                let show_tour = crate::ui::tour::offer_at_launch();
                let result = (|| {
                    let outcome = state::open_request(&data, true)?;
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
                let query_in_front = this
                    .workspace
                    .update(cx, |ws, cx| ws.restore_query_tabs(query_tabs, window, cx));
                if show_tour {
                    this.tour.update(cx, |tour, cx| tour.start(cx));
                }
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
                let named_dashboards = !dashboards.is_empty();
                this.workspace.update(cx, |ws, cx| {
                    for spec in &remembered_dashboards.specs {
                        ws.open_dashboard(std::path::PathBuf::from(&spec.path), window, cx);
                    }
                    for path in dashboards {
                        ws.open_dashboard(path, window, cx);
                    }
                    ws.dashboards_restored(cx);
                    match query_in_front.filter(|_| !named_dashboards) {
                        Some(index) => ws.activate_tab(index, window, cx),
                        None => ws.focus_active_editor(window, cx),
                    }
                });
                for problem in remembered_dashboards.problems {
                    window.push_notification(Notification::error(problem), cx);
                }
                match result {
                    Ok((outcome, offer_setup)) => {
                        apply_open_outcome(open_state, outcome, window, cx);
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

        cx.spawn_in(window, async move |this, cx| loop {
            smol::Timer::after(Duration::from_millis(200)).await;
            match this.read_with(cx, |this, _| this.started) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(_) => break,
            }
            let paths: Vec<String> =
                std::mem::take(&mut *FINDER_OPENS.lock().unwrap_or_else(PoisonError::into_inner));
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
                        this.workspace.update(cx, |ws, cx| {
                            for update in &presence {
                                ws.apply_presence(update, cx);
                            }
                        });
                    }
                    if state_wanted {
                        crate::remote::answer_state(this.snapshot(cx));
                    }
                })
                .is_err()
            {
                break;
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

    fn open_remote(
        &mut self,
        request: crate::remote::Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.activate_window();
        self.open_external(request.paths, window, cx);
        let Some(sql) = request.sql else { return };
        let tab_id = self.workspace.update(cx, |ws, cx| {
            ws.open_query_tab(sql, request.title, window, cx)
        });
        if !request.run {
            return;
        }
        let state = self.state.clone();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let status = this.read_with(cx, |this, cx| {
                    let ws = this.workspace.read(cx);
                    ws.has_tab(tab_id)
                        .then(|| state.read(cx).is_opening() || ws.is_busy())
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
            .map(|f| json!({"path": f.path, "name": f.view_name, "rows": f.row_count}))
            .collect::<Vec<_>>());
        snapshot
    }

    fn drop_paths(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        let requested = paths
            .paths()
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        self.open_external(requested, window, cx);
    }
}

impl Render for DuckLocalApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        macro_rules! ws_actions {
            ($el:expr, $( ($act:ty, |$a:pat_param, $ws:ident, $w:ident, $c:ident| $body:expr) ),* $(,)?) => {
                $el $( .on_action(cx.listener(|this, $a: &$act, $w, $c| {
                    this.workspace.update($c, |$ws, $c| $body);
                })) )*
            };
        }

        let root = v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_drop(cx.listener(Self::drop_paths))
            .border_2()
            .border_color(cx.theme().background)
            .drag_over::<ExternalPaths>(|style, _, _, cx| style.border_color(cx.theme().primary))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.state.update(cx, |s, cx| s.toggle_sidebar(cx));
            }))
            .on_action(cx.listener(|_, _: &OpenSetup, window, cx| {
                crate::ui::setup_dialog::open(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenData, window, cx| {
                this.title_bar.update(cx, |tb, cx| tb.open_data(window, cx));
            }));

        ws_actions!(
            root,
            (NewQuery, |_, ws, w, cx| ws.add_query_tab(w, cx)),
            (CloseTab, |_, ws, w, cx| ws.close_active_tab(w, cx)),
            (ActivateTab, |a, ws, w, cx| ws.activate_tab(a.index, w, cx)),
            (NextTab, |_, ws, w, cx| ws.cycle_tab(true, w, cx)),
            (PreviousTab, |_, ws, w, cx| ws.cycle_tab(false, w, cx)),
        )
        .child(self.title_bar.clone())
        .child(div().flex_1().min_h_0().map(|this| {
            if self.state.read(cx).is_sidebar_collapsed() {
                this.child(self.workspace.clone())
            } else {
                this.child(
                    h_resizable("main-split")
                        .child(
                            resizable_panel()
                                .size(crate::ui::scale::design(280.))
                                .size_range(
                                    crate::ui::scale::design(220.)..crate::ui::scale::design(420.),
                                )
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
