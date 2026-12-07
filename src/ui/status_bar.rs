//! Bottom status bar: connection status, search path, last-query stats, and version/updates.

use gpui_kit::component::menu::ContextMenuExt;
use gpui_kit::component::separator::Separator;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::status_bar::StatusBar;
use gpui_kit::component::{h_flex, ActiveTheme, Icon, IconName, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::i18n::{join, tr, trf};
use crate::state::{AppState, ConnectionChanged, OpenStateChanged, QueryStatsChanged};
use crate::ui::tooltip;

pub struct StatusBarView {
    state: Entity<AppState>,
    _subscriptions: Vec<Subscription>,
}

impl StatusBarView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.subscribe(&state, |_, _, _: &ConnectionChanged, cx| cx.notify()),
            cx.subscribe(&state, |_, _, _: &QueryStatsChanged, cx| cx.notify()),
            cx.subscribe(&state, |_, _, _: &OpenStateChanged, cx| cx.notify()),
        ];
        Self {
            state,
            _subscriptions: subscriptions,
        }
    }
}

fn storage_note(server: &crate::db::ServerInfo) -> Option<String> {
    let mut note = trf("storage.tooltip", &[server.storage.as_ref()?]);
    if let Some(created_by) = &server.created_by {
        note.push('\n');
        note.push_str(&trf("storage.tooltip.created_by", &[created_by]));
    }
    Some(note)
}

fn spinner_row(label: impl Into<SharedString>) -> AnyElement {
    h_flex()
        .gap_1p5()
        .items_center()
        .child(Spinner::new().xsmall())
        .child(label.into())
        .into_any_element()
}

fn icon_row(icon: IconName, color: Hsla, label: &'static str) -> Div {
    h_flex()
        .gap_1p5()
        .items_center()
        .child(Icon::new(icon).xsmall().text_color(color))
        .child(tr(label))
}

impl Render for StatusBarView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (connected, target_label, storage, last, opening, search_path) = {
            let state = self.state.read(cx);
            (
                state.target.is_some(),
                state.target.as_ref().and_then(|t| t.file_label()),
                state.server.as_ref().and_then(storage_note),
                state.last_query.clone(),
                state.is_opening(),
                state.search_path.clone(),
            )
        };
        let mono = cx.theme().mono_font_family.clone();

        let mut bar = StatusBar::new()
            .h(crate::ui::scale::design(32.))
            .left(if opening {
                spinner_row(tr("status_bar.opening"))
            } else if connected {
                icon_row(
                    IconName::CircleCheck,
                    cx.theme().success,
                    "status_bar.connected",
                )
                .children(target_label.map(|label| {
                    div()
                        .id("database-file")
                        .child(label)
                        .when_some(storage, |this, note| this.tooltip(tooltip(note)))
                }))
                .into_any_element()
            } else {
                icon_row(
                    IconName::CircleX,
                    cx.theme().danger,
                    "status_bar.disconnected",
                )
                .into_any_element()
            });

        if let Some(path) = search_path {
            bar = bar.right(Separator::vertical()).right(
                div()
                    .id("search-path")
                    .font_family(mono.clone())
                    .child(format!("{}.{}", path.database, path.schema))
                    .tooltip(tooltip(tr("status_bar.search_path"))),
            );
        }
        if let Some(stats) = last {
            bar = bar
                .right(Separator::vertical())
                .right(div().font_family(mono.clone()).child(trf(
                    "status_bar.last_query",
                    &[
                        &crate::state::format_duration(stats.elapsed_ms as i64),
                        &stats.rows.to_string(),
                        &stats.cols.to_string(),
                    ],
                )));
        }
        bar.right(Separator::vertical()).right(update_status(cx))
    }
}

fn update_status(cx: &App) -> AnyElement {
    use crate::ui::update::{self, Status, CURRENT};
    let version = format!("DuckLocal {CURRENT}");
    match update::status(cx) {
        Status::Checking => spinner_row(tr("status_bar.update.checking")),
        Status::Downloading(tag) => spinner_row(trf("status_bar.update.downloading", &[&tag])),
        Status::Ready(tag) => div()
            .id("update-ready")
            .cursor_pointer()
            .text_color(cx.theme().primary)
            .font_weight(FontWeight::MEDIUM)
            .child(trf("status_bar.update.restart", &[&tag]))
            .tooltip(tooltip(tr("status_bar.update.restart_hint")))
            .on_click(|_, _, cx| update::restart(cx))
            .into_any_element(),
        Status::Available { tag, url } => div()
            .id("update-available")
            .text_color(cx.theme().primary)
            .font_weight(FontWeight::MEDIUM)
            .child(trf("status_bar.update.available", &[&tag]))
            .when_some(url, |this, url| {
                this.cursor_pointer()
                    .tooltip(tooltip(url.clone()))
                    .on_click(move |_, _, cx| cx.open_url(&url))
            })
            .into_any_element(),
        status => {
            let (label, hint) = match status {
                Status::UpToDate => (
                    join(&version, tr("status_bar.update.latest")),
                    tr("status_bar.update.check").to_string(),
                ),
                Status::Failed(error) => (join(&version, tr("status_bar.update.failed")), error),
                _ => (version, tr("status_bar.update.check").to_string()),
            };
            div()
                .id("update-check")
                .cursor_pointer()
                .child(label)
                .tooltip(tooltip(hint))
                .on_click(|_, _, cx| update::check(cx))
                .context_menu(|menu, _, _| {
                    menu.menu(tr("menu.show_tour"), Box::new(crate::ui::ShowTour))
                        .menu(tr("menu.open_logs"), Box::new(crate::ui::OpenLogs))
                })
                .into_any_element()
        }
    }
}
