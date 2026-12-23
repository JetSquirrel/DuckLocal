//! Query, dashboard, and notebook toolbars and toolbar action helpers.

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{
    h_flex, ActiveTheme, Disableable, Icon, IconName, Selectable as _, Sizable, WindowExt as _,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::documents::{export_dashboard_html, export_notebook};
use super::{Workspace, WorkspaceTab};
use crate::i18n::{tr, trf};
use crate::workspace::ui::notebook::Notebook;
use crate::workspace::ui::{
    RunAll, RunQuery, SaveSpec, StopQuery, ToggleLivePreview, WORKSPACE_KEY_CONTEXT,
};

impl Workspace {
    /// Keep the active query tab's selection as the pointer goes down on
    /// the toolbar, before the press moves focus to a button.
    pub(super) fn note_toolbar_press(&mut self, cx: &App) {
        self.toolbar_press = self
            .tabs
            .get(self.active)
            .and_then(WorkspaceTab::as_query)
            .map(|tab| (tab.id, tab.editor.read(cx).selected_range()));
    }

    /// Whether the active query tab holds more than one statement.
    fn holds_a_script(&self, cx: &App) -> bool {
        self.tabs
            .get(self.active)
            .and_then(WorkspaceTab::as_query)
            .is_some_and(|tab| {
                let text = tab.editor.read(cx).value();
                // Most tabs hold one statement with no `;`, or one at its end.
                text.contains([';', '.']) && crate::compute::script::split(&text).len() > 1
            })
    }

    fn format_active(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active).and_then(WorkspaceTab::as_query) else {
            return;
        };
        let sql = tab.editor.read(cx).value().to_string();
        if sql.trim().is_empty() {
            return;
        }
        match crate::workspace::ui::sql_format::format(&sql) {
            Some(formatted) => tab.editor.update(cx, |editor, cx| {
                editor.replace_all(formatted, window, cx);
            }),
            None => window.push_notification(Notification::info(tr("notify.format.kept")), cx),
        }
    }

    fn explain_active(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let Some(query) = self.active_sql(super::Scope::AtCursor, cx) else {
            return;
        };
        self.live_preview.stop();
        self.explaining = true;
        query.squiggles.clear(cx);
        query.fill.clear(cx);
        query
            .results
            .update(cx, |results, cx| results.set_running(cx));
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let explain_sql = query.sql.clone();
            let result = crate::storage::epoch::unblock(move || {
                crate::compute::query::explain(&explain_sql)
            })
            .await;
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

    fn profile_active(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let Some(query) = self.active_sql(super::Scope::AtCursor, cx) else {
            return;
        };
        self.live_preview.stop();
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
            let result = crate::storage::epoch::unblock(move || {
                crate::compute::query::profile(&profile_sql)
            })
            .await;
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

    /// The Open menu's "Connect Athena…": ask for a workgroup, then keep
    /// it and pick it, which puts the target button beside Run.
    ///
    /// The window's root handles the action, not this view: the menu is in
    /// the title bar, and an action only reaches what holds the focus.
    pub(crate) fn connect_athena(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !crate::compute::execution::Place::remote_offered() {
            return;
        }
        let view = cx.entity().downgrade();
        crate::workspace::ui::run_target::open_add_dialog(
            move |place, window, cx| {
                view.update(cx, |this, cx| this.use_target(place, window, cx))
                    .ok();
            },
            window,
            cx,
        );
    }

    /// Keep a target just connected, pick it, and show it: the button that
    /// names it is beside a query tab's Run, which the first-run page and
    /// the other documents do not have.
    pub(crate) fn use_target(
        &mut self,
        place: crate::compute::execution::Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_targets.add(place, cx);
        if self
            .active_tab()
            .is_some_and(|tab| tab.as_query().is_some())
        {
            self.editor_shown = true;
            self.focus_active_editor(window, cx);
        } else {
            self.add_query_tab(window, cx);
        }
        cx.notify();
    }

    pub(super) fn render_toolbar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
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
        let stale = if running { 0 } else { notebook.stale_count() };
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
                    .tooltip_with_action(
                        tr("notebook.run_all.tooltip"),
                        &RunAll,
                        Some(WORKSPACE_KEY_CONTEXT),
                    )
                    .on_click(on_host(|notebook, window, cx| notebook.run_all(window, cx))),
            )
            // Only when there are some: a notebook whose results all hold has
            // nothing for it to do.
            .when(stale > 0, |this| {
                this.child(
                    Button::new("notebook-run-stale")
                        .outline()
                        .small()
                        .icon(IconName::RotateCw)
                        .label(trf("notebook.run_stale", &[&stale.to_string()]))
                        .tooltip(tr("notebook.run_stale.tooltip"))
                        .on_click(on_host(|notebook, window, cx| {
                            notebook.run_stale(window, cx)
                        })),
                )
            })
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
                    .icon(AssetIcon::Share)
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
                            this.run_targets.pick(place, cx);
                            cx.notify();
                        })
                        .ok();
                    }
                };
                let forget = {
                    let view = view.clone();
                    move |place, _: &mut Window, cx: &mut App| {
                        view.update(cx, |this, cx| {
                            this.run_targets.forget(&place, cx);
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
                                this.run_at_cursor(window, cx);
                            })),
                    )
                    .child(crate::workspace::ui::tour::anchor(
                        crate::workspace::ui::tour::Target::Run,
                    )),
            )
            // Only for a script: with one statement Run is already all of it.
            .when(self.holds_a_script(cx), |this| {
                this.child(
                    Button::new("run-all")
                        .outline()
                        .small()
                        .icon(AssetIcon::FastForward)
                        .label(tr("workspace.run_all"))
                        .disabled(self.running)
                        .tooltip_with_action(
                            tr("workspace.run_all.tooltip"),
                            &RunAll,
                            Some(WORKSPACE_KEY_CONTEXT),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toolbar_press = None;
                            this.run_active(window, cx);
                        })),
                )
            })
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
                Button::new("live-preview")
                    .ghost()
                    .small()
                    .icon(AssetIcon::Eye)
                    .selected(self.live_preview.is_on())
                    // It reads on the window's connection, as Explain does.
                    .disabled(!self.run_targets.current.is_local())
                    .map(|button| {
                        if self.run_targets.current.is_local() {
                            button.tooltip_with_action(
                                tr("workspace.live_preview.tooltip"),
                                &ToggleLivePreview,
                                Some(WORKSPACE_KEY_CONTEXT),
                            )
                        } else {
                            button.tooltip(tr("workspace.target.local_only"))
                        }
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_live_preview(&ToggleLivePreview, window, cx);
                    })),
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
