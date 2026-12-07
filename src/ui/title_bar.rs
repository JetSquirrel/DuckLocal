//! Title bar: source open menu, app title + database label, setup/language/size/theme controls.

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputContentType, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::toolbar::{Toolbar, ToolbarGroup};
use gpui_kit::component::{
    h_flex, v_flex, ActiveTheme, Disableable, IconName, Sizable, Theme, ThemeMode, TitleBar,
    WindowExt,
};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::i18n::{tr, trf, Language};
use crate::state::AppState;

const DIALOG_WIDTH: f32 = 440.;

pub struct TitleBarView {
    state: Entity<AppState>,
    _subscriptions: Vec<Subscription>,
}

impl TitleBarView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.subscribe(&state, |_, _, _: &crate::state::ConnectionChanged, cx| {
                cx.notify()
            }),
            cx.subscribe(&state, |_, _, _: &crate::state::OpenStateChanged, cx| {
                cx.notify()
            }),
            cx.subscribe(&state, |_, _, _: &crate::state::SidebarToggled, cx| {
                cx.notify()
            }),
        ];
        Self {
            state,
            _subscriptions: subscriptions,
        }
    }

    fn toggle_theme(_: &ClickEvent, window: &mut Window, cx: &mut App) {
        let next = if cx.theme().mode.is_dark() {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
        Theme::change(next, Some(window), cx);
        crate::ui::scale::apply(cx);
    }

    fn toggle_language(_: &ClickEvent, _: &mut Window, cx: &mut App) {
        let next = match crate::i18n::current() {
            Language::Zh => Language::En,
            Language::En => Language::Zh,
        };
        crate::i18n::set_language(next);
        crate::ui::set_menus(cx);
        cx.refresh_windows();
    }

    pub fn open_s3(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let endpoint = cx.new(|cx| InputState::new(window, cx).default_value("s3.amazonaws.com"));
        let region = cx.new(|cx| InputState::new(window, cx).default_value("us-east-1"));
        let key_id = cx.new(|cx| InputState::new(window, cx).placeholder("AKIA…"));
        let secret = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("Secret Access Key")
        });
        let view = cx.entity().downgrade();

        window.open_dialog(cx, move |dialog, _, cx| {
            let (confirm_view, endpoint, region, key_id, secret) = (
                view.clone(),
                endpoint.clone(),
                region.clone(),
                key_id.clone(),
                secret.clone(),
            );
            dialog
                .title(tr("dialog.s3.title"))
                .w(crate::ui::scale::design(DIALOG_WIDTH))
                .child(
                    v_flex()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr("dialog.s3.description")),
                        )
                        .child(
                            v_flex()
                                .gap_2()
                                .child(labeled_field(
                                    "dialog.s3.field.endpoint",
                                    Input::new(&endpoint),
                                    cx,
                                ))
                                .child(labeled_field(
                                    "dialog.s3.field.region",
                                    Input::new(&region),
                                    cx,
                                ))
                                .child(labeled_field(
                                    "dialog.s3.field.access_key_id",
                                    Input::new(&key_id),
                                    cx,
                                ))
                                .child(labeled_field(
                                    "dialog.s3.field.secret_access_key",
                                    Input::new(&secret)
                                        .content_type(InputContentType::Password)
                                        .mask_toggle(),
                                    cx,
                                )),
                        ),
                )
                .footer(
                    crate::ui::dialog_footer(
                        Button::new("save-s3")
                            .primary()
                            .label(tr("dialog.s3.confirm"))
                            .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                let ep = endpoint.read(cx).value().trim().to_string();
                                let reg = region.read(cx).value().trim().to_string();
                                let kid = key_id.read(cx).value().trim().to_string();
                                let sec = secret.read(cx).value().to_string();
                                if kid.is_empty() || sec.is_empty() {
                                    window.push_notification(
                                        Notification::error(tr("notify.s3.missing_keys")),
                                        cx,
                                    );
                                    return;
                                }
                                window.close_dialog(cx);
                                if let Some(view) = confirm_view.upgrade() {
                                    view.update(cx, |this, cx| {
                                        this.configure_s3(ep, reg, kid, sec, window, cx);
                                    });
                                }
                            }),
                    )
                    .gap_2(),
                )
        });
    }

    fn configure_s3(
        &mut self,
        endpoint: String,
        region: String,
        key_id: String,
        secret: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.state.clone();
        let config = crate::s3::S3Config {
            endpoint: endpoint.clone(),
            region: region.clone(),
            key_id: key_id.clone(),
            secret: secret.clone(),
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = smol::unblock(move || {
                let esc = |s: &str| s.replace('\'', "''");
                crate::db::with_connection(|conn| {
                    conn.execute_batch(&format!(
                        "INSTALL httpfs; LOAD httpfs;
                         CREATE OR REPLACE SECRET ducklocal_s3 (
                             TYPE s3, PROVIDER config,
                             KEY_ID '{}', SECRET '{}', REGION '{}', ENDPOINT '{}'
                         )",
                        esc(&key_id),
                        esc(&secret),
                        esc(&region),
                        esc(&endpoint),
                    ))
                    .map_err(Into::into)
                })
            })
            .await;

            this.update_in(cx, move |_, window, cx| match result {
                Ok(()) => {
                    state.update(cx, |s, cx| s.set_s3_configured(Some(config.clone()), cx));
                    window.push_notification(tr("notify.s3.configured"), cx);
                }
                Err(e) => window.push_notification(
                    Notification::error(trf("notify.s3.failed", &[&e.to_string()])),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    pub fn open_data(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("~/data/*.parquet"));
        let state = self.state.clone();
        let view = cx.entity().downgrade();

        window.open_dialog(cx, move |dialog, _, cx| {
            let (memory_state, open_state, s3_view) = (state.clone(), state.clone(), view.clone());
            dialog
                .title(tr("dialog.open_source.title"))
                .w(crate::ui::scale::design(DIALOG_WIDTH))
                .child(
                    v_flex()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr("dialog.open_source.description")),
                        )
                        .child(path_browse_row(
                            &input,
                            "browse",
                            true,
                            "dialog.open_source.picker_prompt",
                        )),
                )
                .footer(
                    DialogFooter::new()
                        .gap_2()
                        .child(
                            Button::new("open-s3")
                                .ghost()
                                .icon(IconName::Globe)
                                .label(tr("dialog.open_source.s3"))
                                .tooltip(tr("title_bar.configure_s3"))
                                .on_click(
                                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                        window.close_dialog(cx);
                                        if let Some(view) = s3_view.upgrade() {
                                            view.update(cx, |this, cx| this.open_s3(window, cx));
                                        }
                                    },
                                ),
                        )
                        .child(div().flex_1())
                        .child(crate::ui::dialog_cancel_button())
                        .child(
                            Button::new("memory")
                                .outline()
                                .label(tr("dialog.open_source.memory"))
                                .on_click(
                                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                        window.close_dialog(cx);
                                        crate::ui::open_memory(memory_state.clone(), window, cx);
                                    },
                                ),
                        )
                        .child(
                            Button::new("open-file")
                                .primary()
                                .label(tr("dialog.open_source.open_file"))
                                .on_click({
                                    let input = input.clone();
                                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                        let path = input.read(cx).value().trim().to_string();
                                        if path.is_empty() {
                                            return;
                                        }
                                        window.close_dialog(cx);
                                        crate::ui::open_dialog_path(
                                            open_state.clone(),
                                            path,
                                            window,
                                            cx,
                                        );
                                    }
                                }),
                        ),
                )
        });
    }

    pub fn attach_database(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("~/snapshots/2026-10-05.duckdb"));
        let read_only = std::rc::Rc::new(std::cell::Cell::new(true));
        let state = self.state.clone();

        window.open_dialog(cx, move |dialog, _, cx| {
            let (attach_state, toggle) = (state.clone(), read_only.clone());
            dialog
                .title(tr("dialog.attach_database.title"))
                .w(crate::ui::scale::design(DIALOG_WIDTH))
                .child(
                    v_flex()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr("dialog.attach_database.description")),
                        )
                        .child(path_browse_row(
                            &input,
                            "attach-browse",
                            false,
                            "dialog.attach_database.picker_prompt",
                        ))
                        .child(
                            Checkbox::new("attach-read-only")
                                .label(tr("dialog.attach_database.read_only"))
                                .checked(read_only.get())
                                .on_click(move |checked, window, _| {
                                    toggle.set(*checked);
                                    window.refresh();
                                }),
                        ),
                )
                .footer(
                    crate::ui::dialog_footer(
                        Button::new("attach-database")
                            .primary()
                            .label(tr("dialog.attach_database.attach"))
                            .on_click({
                                let (input, read_only) = (input.clone(), read_only.clone());
                                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                    let path = input.read(cx).value().trim().to_string();
                                    if path.is_empty() {
                                        return;
                                    }
                                    window.close_dialog(cx);
                                    crate::ui::attach_database(
                                        attach_state.clone(),
                                        path,
                                        read_only.get(),
                                        window,
                                        cx,
                                    );
                                }
                            }),
                    )
                    .gap_2(),
                )
        });
    }

    fn render_open_menu(&self, opening: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity().downgrade();
        let state = self.state.clone();
        Button::new("open-data")
            .ghost()
            .compact()
            .xsmall()
            .icon(IconName::FolderOpen)
            .label(tr("title_bar.open"))
            .dropdown_caret(true)
            .loading(opening)
            .disabled(opening)
            .dropdown_menu(move |menu, _, _| {
                let pick = |label, icon: IconName, target, prompt| {
                    let state = state.clone();
                    PopupMenuItem::new(tr(label))
                        .icon(icon)
                        .on_click(move |_, window, cx| {
                            crate::ui::pick_paths(state.clone(), target, tr(prompt), window, cx);
                        })
                };
                let view_item =
                    |label,
                     icon: gpui_kit::assets::IconName,
                     f: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                        let view = view.clone();
                        PopupMenuItem::new(tr(label))
                            .icon(icon)
                            .on_click(move |_, window, cx| {
                                if let Some(view) = view.upgrade() {
                                    view.update(cx, |this, cx| f(this, window, cx));
                                }
                            })
                    };
                let memory_state = state.clone();
                menu.item(pick(
                    "title_bar.open.files",
                    IconName::File,
                    crate::ui::PickerTarget::Files,
                    "workspace.empty.files_prompt",
                ))
                .item(pick(
                    "title_bar.open.folder",
                    IconName::Folder,
                    crate::ui::PickerTarget::Folder,
                    "workspace.empty.folder_prompt",
                ))
                .item(view_item(
                    "title_bar.open.path",
                    IconName::Search.into(),
                    Self::open_data,
                ))
                .item(view_item(
                    "title_bar.open.attach_database",
                    gpui_kit::assets::IconName::DatabasePlus,
                    Self::attach_database,
                ))
                .separator()
                .item(view_item(
                    "title_bar.open.s3",
                    IconName::Globe.into(),
                    Self::open_s3,
                ))
                .item(
                    PopupMenuItem::new(tr("title_bar.open.memory"))
                        .icon(IconName::HardDrive)
                        .on_click(move |_, window, cx| {
                            crate::ui::open_memory(memory_state.clone(), window, cx);
                        }),
                )
            })
    }
}

impl Render for TitleBarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (target_label, opening, sidebar_collapsed) = {
            let state = self.state.read(cx);
            (
                state.target.as_ref().and_then(|t| t.file_label()),
                state.is_opening(),
                state.is_sidebar_collapsed(),
            )
        };
        let dark = cx.theme().mode.is_dark();

        let title_bar = TitleBar::new().when(window.is_fullscreen(), |this| this.pl_0());
        title_bar.child(
            Toolbar::new("title-bar-toolbar")
                .w_full()
                .xsmall()
                .child(
                    ToolbarGroup::new("title-bar-sources")
                        .gap_1()
                        .child(
                            Button::new("toggle-sidebar")
                                .icon(if sidebar_collapsed {
                                    IconName::PanelLeftOpen
                                } else {
                                    IconName::PanelLeftClose
                                })
                                .tooltip_with_action(
                                    tr(if sidebar_collapsed {
                                        "sidebar.expand"
                                    } else {
                                        "sidebar.collapse"
                                    }),
                                    &crate::ui::ToggleSidebar,
                                    None,
                                )
                                .occlude()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |state, cx| state.toggle_sidebar(cx));
                                })),
                        )
                        .content(
                            div()
                                .relative()
                                .child(caption_exempt(self.render_open_menu(opening, cx)))
                                .child(crate::ui::tour::anchor(crate::ui::tour::Target::Open)),
                        ),
                )
                .content(div().flex_1())
                .content(
                    h_flex()
                        .min_w_0()
                        .gap_2()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_sm()
                                .child("DuckLocal"),
                        )
                        .when_some(target_label, |this, label| {
                            this.child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate()
                                    .child(format!("— {label}")),
                            )
                        }),
                )
                .content(div().flex_1())
                .child(
                    ToolbarGroup::new("title-bar-window")
                        .gap_1()
                        .content(
                            div()
                                .relative()
                                .child(
                                    Button::new("setup")
                                        .ghost()
                                        .compact()
                                        .xsmall()
                                        .icon(IconName::Bot)
                                        .tooltip(tr("setup.title"))
                                        .occlude()
                                        .on_click(|_, window, cx| {
                                            crate::ui::setup_dialog::open(window, cx)
                                        }),
                                )
                                .child(crate::ui::tour::anchor(crate::ui::tour::Target::Ai)),
                        )
                        .child(
                            Button::new("toggle-language")
                                .label(match crate::i18n::current() {
                                    Language::Zh => "EN",
                                    Language::En => "中",
                                })
                                .w_6()
                                .tooltip(tr("title_bar.toggle_language"))
                                // Consume mouse-down so Windows HTCAPTION doesn't turn it into a drag.
                                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    gpui_kit::component::GlobalState::suppress_text_selection(cx);
                                })
                                .on_click(Self::toggle_language),
                        )
                        .content(caption_exempt(
                            Button::new("ui-size")
                                .ghost()
                                .compact()
                                .xsmall()
                                .icon(IconName::ALargeSmall)
                                .tooltip(tr("title_bar.ui_size"))
                                .dropdown_menu(|menu, _, _| {
                                    let current = crate::ui::scale::current();
                                    crate::ui::scale::UiSize::ALL.into_iter().fold(
                                        menu,
                                        |menu, size| {
                                            menu.item(
                                                PopupMenuItem::new(tr(size.label_key()))
                                                    .checked(size == current)
                                                    .on_click(move |_, _, cx| {
                                                        crate::ui::scale::set(size, cx)
                                                    }),
                                            )
                                        },
                                    )
                                }),
                        ))
                        .child(
                            Button::new("toggle-theme")
                                .icon(if dark { IconName::Sun } else { IconName::Moon })
                                .tooltip(tr("title_bar.toggle_theme"))
                                .occlude()
                                .on_click(Self::toggle_theme),
                        ),
                ),
        )
    }
}

/// Occlude wrapper keeping dropdown triggers out of the Windows caption hit-test.
fn caption_exempt(dropdown: impl IntoElement) -> impl IntoElement {
    div().occlude().child(dropdown)
}

fn path_browse_row(
    input: &Entity<InputState>,
    btn_id: &'static str,
    directories: bool,
    prompt: &'static str,
) -> impl IntoElement {
    let browse_input = input.clone();
    h_flex()
        .w_full()
        .gap_2()
        .items_center()
        .child(div().flex_1().min_w_0().child(Input::new(input)))
        .child(
            Button::new(btn_id)
                .outline()
                .label(tr("dialog.open_source.browse"))
                .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    let rx = cx.prompt_for_paths(PathPromptOptions {
                        files: true,
                        directories,
                        multiple: false,
                        prompt: Some(tr(prompt).into()),
                    });
                    let input = browse_input.clone();
                    window
                        .spawn(cx, async move |cx| {
                            if let Ok(Ok(Some(paths))) = rx.await {
                                if let Some(path) = paths.first() {
                                    let value = path.to_string_lossy().to_string();
                                    input
                                        .update_in(cx, |s, window, cx| {
                                            s.set_value(value, window, cx)
                                        })
                                        .ok();
                                }
                            }
                        })
                        .detach();
                }),
        )
}

fn labeled_field(label_key: &'static str, control: impl IntoElement, cx: &App) -> impl IntoElement {
    v_flex()
        .gap_1()
        .child(crate::ui::muted_xs(tr(label_key), cx))
        .child(control)
}
