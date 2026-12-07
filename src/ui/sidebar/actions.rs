//! Sidebar row and toolbar actions: reload schema, remove files, alter column type.

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{v_flex, WindowExt};
use gpui_kit::*;

use super::model::{ColumnRef, FileRef};
use super::sql::alter_column_type_sql;
use super::{with_sidebar, Sidebar};
use crate::i18n::{tr, trf};
use crate::state::AppState;

async fn reload_catalog_and_files(state: &Entity<AppState>, cx: &mut AsyncApp) {
    let (catalog, attached) = smol::unblock(|| {
        (
            crate::schema::load_catalog().unwrap_or_default(),
            crate::state::load_attached_files(),
        )
    })
    .await;
    state.update(cx, |s, cx| {
        s.set_catalog(catalog, cx);
        s.set_attached_files(attached, cx);
    });
}

impl Sidebar {
    pub(super) fn refresh_catalog(&mut self, cx: &mut Context<Self>) {
        if self.refreshing_schema {
            return;
        }
        self.refreshing_schema = true;
        cx.notify();
        let state = self.state.clone();
        cx.spawn(async move |this, cx| {
            reload_catalog_and_files(&state, cx).await;
            this.update(cx, |this, cx| {
                this.refreshing_schema = false;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn use_database(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.state.clone();
        cx.spawn_in(window, async move |_, cx| {
            let result = smol::unblock(move || {
                crate::db::with_connection(|conn| {
                    conn.execute_batch(&format!("USE \"{}\"", name.replace('"', "\"\"")))?;
                    Ok(crate::script::search_path_of(conn))
                })
            })
            .await;
            cx.update(|window, cx| match result {
                Ok(search_path) => state.update(cx, |s, cx| s.set_search_path(search_path, cx)),
                Err(e) => window.push_notification(Notification::error(e.to_string()), cx),
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn confirm_remove_files(
        &mut self,
        files: Vec<FileRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let title = match files.as_slice() {
            [file] => trf("dialog.remove_file.title", &[&file.view_name]),
            _ => trf("dialog.remove_files.title", &[&files.len().to_string()]),
        };
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (on_ok_view, on_ok_files) = (view.clone(), files.clone());
            alert
                .title(title.clone())
                .description(tr("dialog.remove_file.description"))
                .button_props(
                    DialogButtonProps::default()
                        .ok_text(tr("dialog.remove_file.confirm"))
                        .ok_variant(ButtonVariant::Danger)
                        .show_cancel(true)
                        .cancel_text(tr("common.cancel"))
                        .on_ok(move |_, _, cx| {
                            with_sidebar(&on_ok_view, cx, |this, cx| {
                                this.remove_files(on_ok_files.clone(), cx);
                            });
                            true
                        }),
                )
        });
    }

    fn remove_files(&mut self, files: Vec<FileRef>, cx: &mut Context<Self>) {
        let state = self.state.clone();
        cx.spawn(async move |_, cx| {
            let removed = smol::unblock(move || {
                files
                    .iter()
                    .filter(|file| {
                        let removed = crate::db::with_connection(|conn| {
                            crate::db::drop_registered_relation(conn, &file.view_name)
                        }).and_then(|()| crate::history::remove_attached_file(file.id));
                        if let Err(error) = &removed {
                            tracing::warn!(name = %file.view_name, %error, "Could not remove registered file");
                        }
                        removed.is_ok()
                    })
                    .count()
            })
            .await;
            if removed > 0 {
                reload_catalog_and_files(&state, cx).await;
            }
        })
        .detach();
    }

    pub(super) fn open_alter_type_dialog(
        &mut self,
        column: ColumnRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input =
            cx.new(|cx| InputState::new(window, cx).default_value(column.data_type.clone()));
        let view = cx.entity().downgrade();

        window.open_dialog(cx, move |dialog, _, _| {
            let (input, view, column) = (input.clone(), view.clone(), column.clone());
            dialog
                .title(trf("dialog.alter_type.title", &[&column.name]))
                .w(crate::ui::scale::design(360.))
                .child(
                    v_flex()
                        .gap_2()
                        .child(div().text_xs().child(trf(
                            "dialog.alter_type.current_type",
                            &[&column.table.name, &column.name, &column.data_type],
                        )))
                        .child(Input::new(&input)),
                )
                .footer(
                    crate::ui::dialog_footer(
                        Button::new("confirm-alter-type")
                            .primary()
                            .label(tr("dialog.alter_type.confirm"))
                            .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                let new_type = input.read(cx).value().trim().to_string();
                                window.close_dialog(cx);
                                if !new_type.is_empty() {
                                    with_sidebar(&view, cx, |this, cx| {
                                        this.alter_column_type(
                                            column.clone(),
                                            new_type,
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            }),
                    )
                    .gap_2(),
                )
        });
    }

    fn alter_column_type(
        &mut self,
        column: ColumnRef,
        new_type: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.state.clone();
        cx.spawn_in(window, async move |this, cx| {
            let sql = alter_column_type_sql(&column, &new_type);
            let outcome = smol::unblock(move || -> anyhow::Result<_> {
                crate::db::with_connection(|conn| Ok(conn.execute_batch(&sql)?))?;
                Ok(crate::schema::load_catalog().unwrap_or_default())
            })
            .await;
            this.update_in(cx, move |_, window, cx| match outcome {
                Ok(catalog) => {
                    state.update(cx, |s, cx| s.set_catalog(catalog, cx));
                    window.push_notification(
                        Notification::success(trf(
                            "notify.alter_type.success",
                            &[&column.name, &new_type],
                        )),
                        cx,
                    );
                }
                Err(e) => window.push_notification(
                    Notification::error(trf("notify.alter_type.failed", &[&e.to_string()])),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }
}
