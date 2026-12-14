//! Title bar: app name + current database path, server status, theme toggle,
//! and the "打开数据库…" dialog.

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
use crate::workspace::state::AppState;

/// Dialog width at the default interface size; see [`crate::workspace::ui::scale::design`].
const DIALOG_WIDTH: f32 = 440.;

pub struct TitleBarView {
    state: Entity<AppState>,
    db_path_input: Option<Entity<InputState>>,
    s3_inputs: Option<S3Inputs>,
    _subscriptions: Vec<Subscription>,
}

struct S3Inputs {
    endpoint: Entity<InputState>,
    region: Entity<InputState>,
    key_id: Entity<InputState>,
    secret: Entity<InputState>,
}

impl TitleBarView {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.subscribe(
                &state,
                |_, _, _: &crate::workspace::state::ConnectionChanged, cx| {
                    cx.notify();
                },
            ),
            cx.subscribe(
                &state,
                |_, _, _: &crate::workspace::state::OpenStateChanged, cx| {
                    cx.notify();
                },
            ),
            cx.subscribe(
                &state,
                |_, _, _: &crate::workspace::state::SidebarToggled, cx| {
                    cx.notify();
                },
            ),
        ];
        Self {
            state,
            db_path_input: None,
            s3_inputs: None,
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
        // Theme::change resets the base size to stock; put the user's back.
        crate::workspace::ui::scale::apply(cx);
    }

    fn toggle_language(_: &ClickEvent, _: &mut Window, cx: &mut App) {
        let next = match crate::i18n::current() {
            Language::Zh => Language::En,
            Language::En => Language::Zh,
        };
        crate::storage::history::save_language(next);
        crate::workspace::ui::set_menus(cx);
        cx.refresh_windows();
    }

    /// The S3 dialog: reached from the Open menu and from the Open data
    /// dialog, since an S3 bucket is one more place data opens from.
    pub fn open_s3(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let inputs = S3Inputs {
            endpoint: cx.new(|cx| InputState::new(window, cx).default_value("s3.amazonaws.com")),
            region: cx.new(|cx| InputState::new(window, cx).default_value("us-east-1")),
            key_id: cx.new(|cx| InputState::new(window, cx).placeholder("AKIA…")),
            secret: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("Secret Access Key")
            }),
        };
        let endpoint = inputs.endpoint.clone();
        let region = inputs.region.clone();
        let key_id = inputs.key_id.clone();
        let secret = inputs.secret.clone();
        self.s3_inputs = Some(inputs);
        let view = cx.entity().downgrade();

        window.open_dialog(cx, move |dialog, _, cx| {
            let confirm_view = view.clone();
            let endpoint = endpoint.clone();
            let region = region.clone();
            let key_id = key_id.clone();
            let secret = secret.clone();
            dialog
                .title(tr("dialog.s3.title"))
                .w(crate::workspace::ui::scale::design(DIALOG_WIDTH))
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
                                    tr("dialog.s3.field.endpoint"),
                                    Input::new(&endpoint).into_any_element(),
                                    cx,
                                ))
                                .child(labeled_field(
                                    tr("dialog.s3.field.region"),
                                    Input::new(&region).into_any_element(),
                                    cx,
                                ))
                                .child(labeled_field(
                                    tr("dialog.s3.field.access_key_id"),
                                    Input::new(&key_id).into_any_element(),
                                    cx,
                                ))
                                .child(labeled_field(
                                    tr("dialog.s3.field.secret_access_key"),
                                    Input::new(&secret)
                                        .content_type(InputContentType::Password)
                                        .mask_toggle()
                                        .into_any_element(),
                                    cx,
                                )),
                        ),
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
                            Button::new("save-s3")
                                .primary()
                                .label(tr("dialog.s3.confirm"))
                                .on_click(
                                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                        let endpoint = endpoint.read(cx).value().trim().to_string();
                                        let region = region.read(cx).value().trim().to_string();
                                        let key_id = key_id.read(cx).value().trim().to_string();
                                        let secret = secret.read(cx).value().to_string();
                                        if key_id.is_empty() || secret.is_empty() {
                                            window.push_notification(
                                                Notification::error(tr("notify.s3.missing_keys")),
                                                cx,
                                            );
                                            return;
                                        }
                                        window.close_dialog(cx);
                                        if let Some(view) = confirm_view.upgrade() {
                                            view.update(cx, |this, cx| {
                                                this.configure_s3(
                                                    endpoint, region, key_id, secret, window, cx,
                                                );
                                            });
                                        }
                                    },
                                ),
                        ),
                )
        });
    }

    /// Create the session-scoped S3 secret in the current connection.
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
        let config = crate::storage::s3::S3Config {
            endpoint: endpoint.clone(),
            region: region.clone(),
            key_id: key_id.clone(),
            secret: secret.clone(),
        };
        cx.spawn_in(window, async move |this, cx| {
            let secret = config.clone();
            let result = smol::unblock(move || crate::compute::db::set_s3_secret(&secret)).await;

            this.update_in(cx, move |_, window, cx| match result {
                Ok(()) => {
                    state.update(cx, |s, cx| {
                        s.set_s3_configured(Some(config.clone()), cx);
                    });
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

    /// The "Open data…" dialog: the title bar's button, ⌘O and the File menu.
    pub fn open_data(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("~/data/*.parquet"));
        self.db_path_input = Some(input.clone());
        let state = self.state.clone();
        let view = cx.entity().downgrade();

        window.open_dialog(cx, move |dialog, _, cx| {
            let memory_state = state.clone();
            let open_state = state.clone();
            let s3_view = view.clone();
            dialog
                .title(tr("dialog.open_source.title"))
                .w(crate::workspace::ui::scale::design(DIALOG_WIDTH))
                .child(
                    v_flex()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr("dialog.open_source.description")),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_center()
                                .child(div().flex_1().min_w_0().child(Input::new(&input)))
                                .child(
                                    Button::new("browse")
                                        .outline()
                                        .label(tr("dialog.open_source.browse"))
                                        .on_click({
                                            let input = input.clone();
                                            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                                let rx = cx.prompt_for_paths(PathPromptOptions {
                                                    files: true,
                                                    directories: true,
                                                    multiple: false,
                                                    prompt: Some(tr("dialog.open_source.picker_prompt").into()),
                                                });
                                                let input = input.clone();
                                                window
                                                    .spawn(cx, async move |cx| {
                                                        if let Ok(Ok(Some(paths))) = rx.await {
                                                            if let Some(path) = paths.first() {
                                                                let value = path.to_string_lossy().to_string();
                                                                input
                                                                    .update_in(cx, |state, window, cx| {
                                                                        state.set_value(value, window, cx);
                                                                    })
                                                                    .ok();
                                                            }
                                                        }
                                                    })
                                                    .detach();
                                            }
                                        }),
                                ),
                        ),
                )
                .footer(
                    DialogFooter::new()
                        .gap_2()
                        // Other sources sit apart from the dialog's own
                        // actions, on the left.
                        .child(
                            Button::new("open-s3")
                                .ghost()
                                .icon(IconName::Globe)
                                .label(tr("dialog.open_source.s3"))
                                .tooltip(tr("title_bar.configure_s3"))
                                .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                    window.close_dialog(cx);
                                    if let Some(view) = s3_view.upgrade() {
                                        view.update(cx, |this, cx| this.open_s3(window, cx));
                                    }
                                }),
                        )
                        .child(div().flex_1())
                        .child(
                            Button::new("cancel")
                                .outline()
                                .label(tr("common.cancel"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("memory")
                                .outline()
                                .label(tr("dialog.open_source.memory"))
                                .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                    window.close_dialog(cx);
                                    crate::workspace::ui::open_memory(memory_state.clone(), window, cx);
                                }),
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
                                        crate::workspace::ui::open_dialog_path(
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
}

impl TitleBarView {
    /// The "附加数据库" dialog: a database file to attach beside the open one,
    /// read-only by default — a snapshot to analyse is not one to change.
    pub fn attach_database(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("~/snapshots/2026-10-05.duckdb"));
        let read_only = std::rc::Rc::new(std::cell::Cell::new(true));
        let state = self.state.clone();

        window.open_dialog(cx, move |dialog, _, cx| {
            let attach_state = state.clone();
            let toggle = read_only.clone();
            dialog
                .title(tr("dialog.attach_database.title"))
                .w(crate::workspace::ui::scale::design(DIALOG_WIDTH))
                .child(
                    v_flex()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(tr("dialog.attach_database.description")),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap_2()
                                .items_center()
                                .child(div().flex_1().min_w_0().child(Input::new(&input)))
                                .child(
                                    Button::new("attach-browse")
                                        .outline()
                                        .label(tr("dialog.open_source.browse"))
                                        .on_click({
                                            let input = input.clone();
                                            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                                let rx = cx.prompt_for_paths(PathPromptOptions {
                                                    files: true,
                                                    directories: false,
                                                    multiple: false,
                                                    prompt: Some(
                                                        tr("dialog.attach_database.picker_prompt")
                                                            .into(),
                                                    ),
                                                });
                                                let input = input.clone();
                                                window
                                                    .spawn(cx, async move |cx| {
                                                        if let Ok(Ok(Some(paths))) = rx.await {
                                                            if let Some(path) = paths.first() {
                                                                let value =
                                                                    path.to_string_lossy().to_string();
                                                                input
                                                                    .update_in(cx, |state, window, cx| {
                                                                        state.set_value(value, window, cx);
                                                                    })
                                                                    .ok();
                                                            }
                                                        }
                                                    })
                                                    .detach();
                                            }
                                        }),
                                ),
                        )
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
                    DialogFooter::new()
                        .gap_2()
                        .child(div().flex_1())
                        .child(
                            Button::new("cancel")
                                .outline()
                                .label(tr("common.cancel"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("attach-database")
                                .primary()
                                .label(tr("dialog.attach_database.attach"))
                                .on_click({
                                    let input = input.clone();
                                    let read_only = read_only.clone();
                                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                        let path = input.read(cx).value().trim().to_string();
                                        if path.is_empty() {
                                            return;
                                        }
                                        window.close_dialog(cx);
                                        crate::workspace::ui::attach_database(
                                            attach_state.clone(),
                                            path,
                                            read_only.get(),
                                            window,
                                            cx,
                                        );
                                    }
                                }),
                        ),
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
            .dropdown_menu(move |menu, _, cx| {
                let (files_state, folder_state, memory_state, save_state) =
                    (state.clone(), state.clone(), state.clone(), state.clone());
                // Back to memory means something only from a database file:
                // in memory already, it would reopen what is open.
                let on_file = matches!(
                    state.read(cx).target,
                    Some(crate::compute::db::DatabaseTarget::File(_))
                );
                let (path_view, s3_view, attach_view) = (view.clone(), view.clone(), view.clone());
                menu.item(
                    PopupMenuItem::new(tr("title_bar.open.files"))
                        .icon(IconName::File)
                        .on_click(move |_, window, cx| {
                            crate::workspace::ui::pick_paths(
                                files_state.clone(),
                                crate::workspace::ui::PickerTarget::Files,
                                tr("workspace.empty.files_prompt"),
                                window,
                                cx,
                            );
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("title_bar.open.folder"))
                        .icon(IconName::Folder)
                        .on_click(move |_, window, cx| {
                            crate::workspace::ui::pick_paths(
                                folder_state.clone(),
                                crate::workspace::ui::PickerTarget::Folder,
                                tr("workspace.empty.folder_prompt"),
                                window,
                                cx,
                            );
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("title_bar.open.path"))
                        .icon(IconName::Search)
                        .on_click(move |_, window, cx| {
                            if let Some(view) = path_view.upgrade() {
                                view.update(cx, |this, cx| this.open_data(window, cx));
                            }
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("title_bar.open.attach_database"))
                        .icon(gpui_kit::assets::IconName::DatabasePlus)
                        .on_click(move |_, window, cx| {
                            if let Some(view) = attach_view.upgrade() {
                                view.update(cx, |this, cx| this.attach_database(window, cx));
                            }
                        }),
                )
                // Documents open from here too: everything that opens is in
                // this one menu, and the tab strip's + only makes new ones.
                .separator()
                .item(
                    PopupMenuItem::new(tr("workspace.open_notebook"))
                        .icon(crate::workspace::ui::workspace::TabKind::Notebook.glyph())
                        .on_click(|_, window, cx| {
                            window
                                .dispatch_action(Box::new(crate::workspace::ui::OpenNotebook), cx);
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("workspace.open_dashboard"))
                        .icon(crate::workspace::ui::workspace::TabKind::Dashboard.glyph())
                        .on_click(|_, window, cx| {
                            window
                                .dispatch_action(Box::new(crate::workspace::ui::OpenDashboard), cx);
                        }),
                )
                // The cloud, apart from what is on this machine: where data
                // can come from (S3), and where queries can run (Athena).
                .separator()
                .item(PopupMenuItem::label(tr("title_bar.open.cloud")))
                .item(
                    PopupMenuItem::new(tr("title_bar.open.s3"))
                        .icon(IconName::Inbox)
                        .on_click(move |_, window, cx| {
                            if let Some(view) = s3_view.upgrade() {
                                view.update(cx, |this, cx| this.open_s3(window, cx));
                            }
                        }),
                )
                // Offered only in a build that can run queries elsewhere.
                .when(crate::compute::execution::Place::remote_offered(), |menu| {
                    menu.item(
                        PopupMenuItem::new(tr("title_bar.open.athena"))
                            .icon(gpui_kit::assets::IconName::Cloud)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(
                                    Box::new(crate::workspace::ui::ConnectAthena),
                                    cx,
                                );
                            }),
                    )
                })
                .separator()
                .when(on_file, |menu| {
                    menu.item(
                        PopupMenuItem::new(tr("title_bar.open.memory"))
                            .icon(IconName::HardDrive)
                            .on_click(move |_, window, cx| {
                                crate::workspace::ui::open_memory(memory_state.clone(), window, cx);
                            }),
                    )
                })
                .item(
                    PopupMenuItem::new(tr("menu.save_database"))
                        .icon(gpui_kit::assets::IconName::Download)
                        .on_click(move |_, window, cx| {
                            crate::workspace::ui::save_database::save(
                                save_state.clone(),
                                crate::workspace::ui::save_database::After::Stay,
                                window,
                                cx,
                            );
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

        // The bar keeps room for the macOS window buttons, which full screen
        // hides; its own inset is left once they are gone.
        let title_bar = TitleBar::new().when(window.is_fullscreen(), |this| this.pl_0());
        title_bar.child(
            // One toolbar across the whole bar: it owns roving arrow-key
            // focus and the compact ghost look of every hosted button.
            Toolbar::new("title-bar-toolbar")
                .w_full()
                .xsmall()
                .child(
                    ToolbarGroup::new("title-bar-sources")
                        .gap_1()
                        // The sidebar toggle stays in one place whether the
                        // sidebar is shown or not, so neither it nor the Open
                        // menu beside it moves when it is clicked.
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
                                    &crate::workspace::ui::ToggleSidebar,
                                    None,
                                )
                                // The TitleBar marks its whole content
                                // strip as a native drag area; on Windows
                                // that answers HTCAPTION for every child
                                // and swallows its clicks. Occluding keeps
                                // this button out of the caption hit-test.
                                .occlude()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.update(cx, |state, cx| state.toggle_sidebar(cx));
                                })),
                        )
                        // Every way data comes in, behind one short label: a
                        // long "Open data…" read as cut off in the compact
                        // bar, and S3 is a source like the others.
                        // `dropdown_menu` wraps the Button in a popover that
                        // is not `Sizable`, so this trigger goes in as content
                        // and carries the toolbar's ghost/compact look by hand.
                        .content(
                            div()
                                .relative()
                                .child(caption_exempt(self.render_open_menu(opening, cx)))
                                .child(crate::workspace::ui::tour::anchor(
                                    crate::workspace::ui::tour::Target::Open,
                                )),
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
                        // Content rather than a child: the guide's anchor
                        // rides beside it, so the toolbar's look is set by
                        // hand, as for "ui-size".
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
                                        // Out of the Windows caption
                                        // hit-test, like "toggle-sidebar".
                                        .occlude()
                                        .on_click(|_, window, cx| {
                                            crate::workspace::ui::setup_dialog::open(window, cx)
                                        }),
                                )
                                .child(crate::workspace::ui::tour::anchor(
                                    crate::workspace::ui::tour::Target::Ai,
                                )),
                        )
                        .child(
                            Button::new("toggle-language")
                                .label(match crate::i18n::current() {
                                    Language::Zh => "EN",
                                    Language::En => "中",
                                })
                                // One width for both labels: "EN" runs wider
                                // than "中", and a button that resized on
                                // every switch nudged its neighbours over.
                                .w_6()
                                .tooltip(tr("title_bar.toggle_language"))
                                // Windows turns the title bar into an
                                // HTCAPTION region; a mouse-down that GPUI
                                // leaves unhandled falls through to
                                // DefWindowProc, which starts a window move
                                // and swallows the mouse-up, so the click
                                // never fires. Consume the press, the same
                                // way gpui-kit's own AppMenuBar does.
                                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    gpui_kit::component::GlobalState::suppress_text_selection(cx);
                                })
                                .on_click(Self::toggle_language),
                        )
                        // `dropdown_menu` wraps the Button in a popover that is
                        // not `Sizable`, so this trigger goes in as content and
                        // carries the toolbar's ghost/compact look by hand.
                        .content(caption_exempt(
                            Button::new("ui-size")
                                .ghost()
                                .compact()
                                .xsmall()
                                .icon(IconName::ALargeSmall)
                                .tooltip(tr("title_bar.ui_size"))
                                .dropdown_menu(|menu, _, _| {
                                    let current = crate::workspace::ui::scale::current();
                                    crate::workspace::ui::scale::UiSize::ALL.into_iter().fold(
                                        menu,
                                        |menu, size| {
                                            menu.item(
                                                PopupMenuItem::new(tr(size.label_key()))
                                                    .checked(size == current)
                                                    .on_click(move |_, _, cx| {
                                                        crate::workspace::ui::scale::set(size, cx)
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
                                // Out of the Windows caption hit-test, like
                                // "toggle-sidebar".
                                .occlude()
                                .on_click(Self::toggle_theme),
                        ),
                ),
        )
    }
}

/// Keeps a dropdown trigger out of the Windows caption hit-test (see
/// "toggle-sidebar") without breaking it. The occluding hitbox goes on a
/// wrapper rather than on the trigger button: on the button it hides the
/// popover's own trigger area, which sits behind the button and opens the
/// menu on mouse-down, so the menu never opened.
fn caption_exempt(dropdown: impl IntoElement) -> impl IntoElement {
    div().occlude().child(dropdown)
}

/// Form row: a muted label above the control.
fn labeled_field(label: &'static str, control: AnyElement, cx: &App) -> impl IntoElement {
    v_flex()
        .gap_1()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(control)
}
