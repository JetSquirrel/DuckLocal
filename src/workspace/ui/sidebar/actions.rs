//! The sidebar's row and toolbar actions: reload the schema, remove a
//! registered file, drop a table or view, and edit a column's type through
//! a dialog.

use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_kit::component::dialog::{DialogButtonProps, DialogFooter};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{v_flex, WindowExt};
use gpui_kit::*;

use super::model::{ColumnRef, FileRef, TableRef};
use super::sql::{alter_column_type_sql, drop_relation_sql};
use super::Sidebar;
use crate::i18n::{tr, trf};

impl Sidebar {
    /// Ask before dropping `table`, naming the statement that will run: in
    /// an attached database that may be a server's, not a scratch table.
    pub(super) fn confirm_drop_relation(
        &mut self,
        table: TableRef,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let title_key = if table.is_view {
            "dialog.drop_view.title"
        } else {
            "dialog.drop_table.title"
        };
        let title = trf(title_key, &[&table.name]);
        let sql = drop_relation_sql(&table);
        let description = trf("dialog.drop_relation.description", &[&table.database, &sql]);
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            let sql = sql.clone();
            alert
                .title(title.clone())
                .description(description.clone())
                .button_props(
                    DialogButtonProps::default()
                        .ok_text(tr("dialog.drop_relation.confirm"))
                        .ok_variant(ButtonVariant::Danger)
                        .show_cancel(true)
                        .cancel_text(tr("common.cancel"))
                        .on_ok(move |_, window, cx| {
                            if let Some(view) = view.upgrade() {
                                view.update(cx, |this, cx| {
                                    this.drop_relation(sql.clone(), window, cx);
                                });
                            }
                            true
                        }),
                )
        });
    }

    fn drop_relation(&mut self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.state.clone();
        cx.spawn_in(window, async move |_, cx| {
            let (result, catalog) = smol::unblock(move || {
                let result =
                    crate::compute::db::with_connection(|conn| Ok(conn.execute_batch(&sql)?));
                let catalog = result
                    .is_ok()
                    .then(|| crate::context::catalog::schema::load_catalog().unwrap_or_default());
                (result, catalog)
            })
            .await;
            cx.update(|window, cx| match result {
                Ok(()) => {
                    if let Some(catalog) = catalog {
                        state.update(cx, |s, cx| s.set_catalog(catalog, cx));
                    }
                }
                Err(e) => window.push_notification(
                    Notification::error(trf("notify.drop_relation.failed", &[&e.to_string()])),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn refresh_schema(
        &mut self,
        _: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refresh_catalog(cx);
    }

    /// Reload the catalog and the registered files from the database.
    pub(super) fn refresh_catalog(&mut self, cx: &mut Context<Self>) {
        if self.refreshing_schema {
            return;
        }
        self.refreshing_schema = true;
        cx.notify();
        let state = self.state.clone();
        cx.spawn(async move |this, cx| {
            let (catalog, attached) = smol::unblock(|| {
                (
                    crate::context::catalog::schema::load_catalog().unwrap_or_default(),
                    crate::workspace::state::load_attached_files(),
                )
            })
            .await;
            state.update(cx, |s, cx| {
                s.set_catalog(catalog, cx);
                s.set_attached_files(attached, cx);
            });
            this.update(cx, |this, cx| {
                this.refreshing_schema = false;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Make `name` the database unqualified names resolve in, as `USE` does.
    pub(super) fn use_database(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.state.clone();
        cx.spawn_in(window, async move |_, cx| {
            let result = smol::unblock(move || {
                crate::compute::db::with_connection(|conn| {
                    conn.execute_batch(&format!("USE {}", crate::sql::ident(&name)))?;
                    Ok(crate::compute::script::search_path_of(conn))
                })
            })
            .await;
            cx.update(|window, cx| match result {
                Ok(search_path) => {
                    state.update(cx, |state, cx| state.set_search_path(search_path, cx));
                }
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
            let on_ok_view = view.clone();
            let on_ok_files = files.clone();
            alert
                .title(title.clone())
                .description(tr("dialog.remove_file.description"))
                .button_props(
                    DialogButtonProps::default()
                        .ok_text(tr("dialog.remove_file.confirm"))
                        .ok_variant(ButtonVariant::Danger)
                        .show_cancel(true)
                        .cancel_text(tr("common.cancel"))
                        .on_ok(move |_, window, cx| {
                            if let Some(view) = on_ok_view.upgrade() {
                                view.update(cx, |this, cx| {
                                    this.remove_files(on_ok_files.clone(), window, cx);
                                });
                            }
                            true
                        }),
                )
        });
    }

    /// Remove each file from the registry and DROP its view, then refresh
    /// both lists. One that fails does not keep the rest.
    fn remove_files(&mut self, files: Vec<FileRef>, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.state.clone();
        cx.spawn_in(window, async move |_, cx| {
            let (removed, failed) = smol::unblock(move || {
                let mut failed = Vec::new();
                for file in &files {
                    let result = crate::compute::db::with_connection(|conn| {
                        crate::compute::db::drop_registered_relation(conn, &file.view_name)?;
                        crate::workspace::history::remove_attached_file(file.id)
                    });
                    if let Err(error) = result {
                        failed.push((file.view_name.clone(), error.to_string()));
                    }
                }
                (files.len() - failed.len(), failed)
            })
            .await;
            // A file still in the list after "Remove" needs its reason said.
            if let Some((name, error)) = failed.first() {
                let message = match failed.len() {
                    1 => trf("notify.remove_file.failed", &[name, error]),
                    many => trf(
                        "notify.remove_file.failed_many",
                        &[&many.to_string(), name, error],
                    ),
                };
                cx.update(|window, cx| {
                    window.push_notification(Notification::error(message), cx);
                })
                .ok();
            }
            // A removal that failed halfway may still have dropped its view,
            // so the lists are read again whenever anything was tried.
            if removed > 0 || !failed.is_empty() {
                let (catalog, attached) = smol::unblock(|| {
                    (
                        crate::context::catalog::schema::load_catalog().unwrap_or_default(),
                        crate::workspace::state::load_attached_files(),
                    )
                })
                .await;
                state.update(cx, |s, cx| {
                    s.set_catalog(catalog, cx);
                    s.set_attached_files(attached, cx);
                });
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
            dialog
                .title(trf("dialog.alter_type.title", &[&column.name]))
                .w(crate::workspace::ui::scale::design(360.))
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
                    DialogFooter::new()
                        .gap_2()
                        .child(
                            Button::new("cancel")
                                .outline()
                                .label(tr("common.cancel"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("confirm-alter-type")
                                .primary()
                                .label(tr("dialog.alter_type.confirm"))
                                .on_click({
                                    let input = input.clone();
                                    let view = view.clone();
                                    let column = column.clone();
                                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                        let new_type = input.read(cx).value().trim().to_string();
                                        window.close_dialog(cx);
                                        if new_type.is_empty() {
                                            return;
                                        }
                                        if let Some(view) = view.upgrade() {
                                            view.update(cx, |this, cx| {
                                                this.alter_column_type(
                                                    column.clone(),
                                                    new_type,
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }
                                    }
                                }),
                        ),
                )
        });
    }

    /// Run `ALTER TABLE ... SET DATA TYPE`, then reload the catalog so the
    /// sidebar shows the new type.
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
            let result = smol::unblock(move || -> anyhow::Result<()> {
                crate::compute::db::with_connection(|conn| {
                    conn.execute_batch(&sql)?;
                    Ok(())
                })
            })
            .await;
            let outcome = match result {
                Ok(()) => {
                    let catalog = smol::unblock(|| {
                        crate::context::catalog::schema::load_catalog().unwrap_or_default()
                    })
                    .await;
                    Ok(catalog)
                }
                Err(e) => Err(e),
            };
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
                Err(e) => {
                    window.push_notification(
                        Notification::error(trf("notify.alter_type.failed", &[&e.to_string()])),
                        cx,
                    );
                }
            })
            .ok();
        })
        .detach();
    }
}
