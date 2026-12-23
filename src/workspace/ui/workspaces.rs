//! The title bar's workspace menu, and moving the window from one workspace
//! to another.
//!
//! A move puts away everything the window shows and builds it again from the
//! other workspace's store, the way a launch does: a new root view, so no
//! dialog, notification or half-done request of the old one is left over.

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_kit::component::dialog::{DialogButtonProps, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{v_flex, ActiveTheme, Disableable, IconName, Sizable, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::i18n::{tr, trf};
use crate::storage::workspaces::{self, DEFAULT};
use crate::workspace::app::DuckLocalApp;
use crate::workspace::state::AppState;
use crate::workspace::ui::save_database::{self, After};
use crate::workspace::ui::workspace::Workspace;

const DIALOG_WIDTH: f32 = 440.;

/// Where leaving this workspace goes.
#[derive(Clone, Debug)]
pub struct Move {
    to: String,
    /// Delete the workspace left behind, once out of it.
    delete_left: bool,
}

/// The title bar's button. It names the workspace only when there is another
/// one to tell it from.
pub(super) fn button(state: Entity<AppState>, opening: bool) -> impl IntoElement {
    let all = workspaces::list();
    let current = workspaces::current();
    let name = (all.len() > 1)
        .then(|| all.iter().find(|workspace| workspace.id == current))
        .flatten()
        .map(|workspace| workspace.name.clone());
    Button::new("workspaces")
        .ghost()
        .compact()
        .xsmall()
        .icon(gpui_kit::assets::IconName::Layers)
        .when_some(name, |this, name| this.label(name).dropdown_caret(true))
        .tooltip(tr("workspaces.tooltip"))
        .disabled(opening)
        .dropdown_menu(move |menu, _, _| {
            // Read as the menu opens: another window may have added one.
            let current = workspaces::current();
            let all = workspaces::list();
            let here = all
                .iter()
                .find(|workspace| workspace.id == current)
                .cloned();
            let menu = all.into_iter().fold(menu, |menu, workspace| {
                let state = state.clone();
                let id = workspace.id;
                menu.item(
                    PopupMenuItem::new(workspace.name)
                        .checked(id == current)
                        .on_click(move |_, window, cx| {
                            switch(state.clone(), id.clone(), false, window, cx)
                        }),
                )
            });
            let create_state = state.clone();
            let menu = menu.separator().item(
                PopupMenuItem::new(tr("workspaces.new"))
                    .icon(IconName::Plus)
                    .on_click(move |_, window, cx| {
                        ask_new(create_state.clone(), window, cx);
                    }),
            );
            let Some(here) = here else {
                return menu;
            };
            let renaming = here.clone();
            let menu = menu.item(
                PopupMenuItem::new(trf("workspaces.rename", &[&here.name])).on_click(
                    move |_, window, cx| {
                        ask_rename(renaming.id.clone(), renaming.name.clone(), window, cx)
                    },
                ),
            );
            let delete_state = state.clone();
            menu.when(here.id != DEFAULT, |menu| {
                menu.item(
                    PopupMenuItem::new(trf("workspaces.delete", &[&here.name])).on_click(
                        move |_, window, cx| {
                            ask_delete(delete_state.clone(), here.name.clone(), window, cx)
                        },
                    ),
                )
            })
        })
}

fn ask_new(state: Entity<AppState>, window: &mut Window, cx: &mut App) {
    ask_name(
        tr("workspaces.new.title"),
        Some(tr("workspaces.new.description")),
        "",
        tr("workspaces.new.confirm"),
        move |name, window, cx| {
            let id = workspaces::create(name)?;
            window.close_dialog(cx);
            switch(state.clone(), id, false, window, cx);
            Ok(())
        },
        window,
        cx,
    );
}

fn ask_rename(id: String, name: String, window: &mut Window, cx: &mut App) {
    ask_name(
        tr("workspaces.rename.title"),
        None,
        &name,
        tr("workspaces.rename.confirm"),
        move |name, window, cx| {
            workspaces::rename(&id, name)?;
            window.close_dialog(cx);
            // The title bar shows it.
            cx.refresh_windows();
            Ok(())
        },
        window,
        cx,
    );
}

/// Ask for a name; Enter or the button hands it to `done`. A name that is
/// refused is said why, and the dialog stays for another.
fn ask_name(
    title: &'static str,
    description: Option<&'static str>,
    name: &str,
    confirm: &'static str,
    done: impl Fn(&str, &mut Window, &mut App) -> anyhow::Result<()> + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(tr("workspaces.name.placeholder"))
            .default_value(name.to_string())
    });
    let submit = std::rc::Rc::new({
        let input = input.clone();
        move |window: &mut Window, cx: &mut App| {
            let name = input.read(cx).value().to_string();
            if let Err(error) = done(&name, window, cx) {
                window.push_notification(Notification::error(error.to_string()), cx);
            }
        }
    });
    window
        .subscribe(&input, cx, {
            let submit = submit.clone();
            move |_, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    submit(window, cx);
                }
            }
        })
        .detach();
    let field = input.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let submit = submit.clone();
        dialog
            .title(title)
            .w(crate::workspace::ui::scale::design(DIALOG_WIDTH))
            .child(
                v_flex()
                    .gap_3()
                    .when_some(description, |this, description| {
                        this.child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(description),
                        )
                    })
                    .child(Input::new(&field)),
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
                        Button::new("workspace-name-ok")
                            .primary()
                            .label(confirm)
                            .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                submit(window, cx)
                            }),
                    ),
            )
    });
    input.update(cx, |input, cx| input.focus(window, cx));
}

/// Ask before deleting the workspace the window is in.
fn ask_delete(state: Entity<AppState>, name: String, window: &mut Window, cx: &mut App) {
    let title = trf("workspaces.delete.title", &[&name]);
    window.open_alert_dialog(cx, move |alert, _, _| {
        let state = state.clone();
        alert
            .title(title.clone())
            .description(tr("workspaces.delete.description"))
            .button_props(
                DialogButtonProps::default()
                    .ok_text(tr("workspaces.delete.confirm"))
                    .ok_variant(ButtonVariant::Danger)
                    .show_cancel(true)
                    .cancel_text(tr("common.cancel"))
                    .on_ok(move |_, window, cx| {
                        let state = state.clone();
                        // Once this dialog is gone: leaving may ask with one
                        // of its own.
                        window.defer(cx, move |window, cx| {
                            switch(state, DEFAULT.to_string(), true, window, cx)
                        });
                        true
                    }),
            )
    });
}

/// Move the window to workspace `to`, asking first about whatever leaving
/// this one would lose.
pub(crate) fn switch(
    state: Entity<AppState>,
    to: String,
    delete_left: bool,
    window: &mut Window,
    cx: &mut App,
) {
    if to == workspaces::current() {
        return;
    }
    // Startup, or a database on its way in, is still writing to this one.
    let settled =
        Workspace::of_window(window, cx).is_none_or(|workspace| workspace.read(cx).is_restored());
    if state.read(cx).is_opening() || !settled {
        window.push_notification(tr("workspaces.busy"), cx);
        return;
    }
    let to = Move { to, delete_left };
    if !save_database::ask_before_leaving(state.clone(), After::Move(to.clone()), window, cx) {
        go(state, to, window, cx);
    }
}

/// Leave this workspace for another. Nothing changes until the other one's
/// store is open, so one that will not open leaves the window as it was.
pub(super) fn go(state: Entity<AppState>, to: Move, window: &mut Window, cx: &mut App) {
    let left = workspaces::current();
    let workspace = Workspace::of_window(window, cx);
    if let Some(workspace) = &workspace {
        workspace.update(cx, |workspace, cx| workspace.leave(cx));
    }
    state.update(cx, |state, cx| state.begin_open(cx));
    window
        .spawn(cx, async move |cx| {
            let id = to.to.clone();
            let opened = crate::storage::epoch::unblock(move || {
                let opened = workspaces::open(&id)?;
                // What this workspace is running ends here. It is recorded in
                // its own history, or, if it is slower to say so than the
                // move, in none.
                crate::compute::db::stop_and_close()?;
                Ok::<_, anyhow::Error>(opened)
            })
            .await;
            cx.update(move |window, cx| {
                // The store and the views that read it change in one turn, so
                // nothing the old window does lands in the new workspace.
                match opened.and_then(workspaces::enter) {
                    Ok(()) => {
                        crate::workspace::ui::tour::put_away();
                        window.replace_root(cx, |window, cx| {
                            let app = cx.new(|cx| DuckLocalApp::new(Vec::new(), window, cx));
                            gpui_kit::base::Root::new(app, window, cx)
                        });
                        // The old window's request loop is waiting for this
                        // to find that it is over.
                        crate::workspace::remote::wake();
                        if to.delete_left {
                            delete(left, window, cx);
                        }
                    }
                    Err(error) => {
                        state.update(cx, |state, cx| state.end_open(cx));
                        if let Some(workspace) = workspace {
                            workspace.update(cx, |workspace, _| workspace.stay());
                        }
                        window.push_notification(
                            Notification::error(trf(
                                "workspaces.switch.failed",
                                &[&error.to_string()],
                            )),
                            cx,
                        );
                    }
                }
            })
            .ok();
        })
        .detach();
}

fn delete(id: String, window: &mut Window, cx: &mut App) {
    window
        .spawn(cx, async move |cx| {
            let result = crate::storage::epoch::unblock(move || workspaces::delete(&id)).await;
            cx.update(|window, cx| {
                if let Err(error) = result {
                    window.push_notification(
                        Notification::error(trf("workspaces.delete.failed", &[&error.to_string()])),
                        cx,
                    );
                }
                cx.refresh_windows();
            })
            .ok();
        })
        .detach();
}
