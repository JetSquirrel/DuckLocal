//! Encrypted Parquet on S3 in the window: the dialog that encrypts a result
//! and uploads it, and the password asked for when such a file is clicked in
//! the sidebar. The work is `compute::encrypted`'s.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputContentType, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{v_flex, ActiveTheme, Disableable, WindowExt};
use gpui_kit::*;

use crate::compute::encrypted;
use crate::i18n::{tr, trf};
use crate::storage::encrypted_parquet::{Protection, Salt, MIN_PASSWORD_CHARS};
use crate::workspace::state::AppState;
use crate::workspace::ui::title_bar::labeled_field;
use crate::workspace::ui::workspace::Workspace;

const DIALOG_WIDTH: f32 = 440.;

/// What a dialog's button and the Enter key both do.
type Submit = Rc<dyn Fn(&mut Window, &mut App)>;

/// Enter, for a dialog that closes itself once the work is done: by default
/// it would close at once.
fn stay_after(submit: &Submit) -> impl Fn(&ClickEvent, &mut Window, &mut App) -> bool + 'static {
    let submit = submit.clone();
    move |_, window, cx| {
        submit(window, cx);
        false
    }
}

/// What is wrong with a password to encrypt with, as the key of what to say.
fn password_problem(password: &str, again: &str) -> Option<&'static str> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        Some("notify.encrypted.short_password")
    } else if password != again {
        Some("notify.encrypted.passwords_differ")
    } else {
        None
    }
}

fn password_input(window: &mut Window, cx: &mut App) -> Entity<InputState> {
    cx.new(|cx| InputState::new(window, cx).masked(true))
}

fn password_field(input: &Entity<InputState>) -> AnyElement {
    Input::new(input)
        .content_type(InputContentType::Password)
        .mask_toggle()
        .into_any_element()
}

/// "Encrypt and upload to S3…" in a result's Export menu.
pub fn open_upload_dialog(sql: String, window: &mut Window, cx: &mut App) {
    let state = crate::workspace::ui::save_database::window_state(cx);
    let Some(state) = state.filter(|state| state.read(cx).s3_config.is_some()) else {
        window.push_notification(
            Notification::warning(tr("notify.encrypted.s3_not_configured")),
            cx,
        );
        return;
    };
    let address =
        cx.new(|cx| InputState::new(window, cx).placeholder("s3://bucket/path/export.parquet"));
    let password = password_input(window, cx);
    let again = password_input(window, cx);
    address.update(cx, |input, cx| input.focus(window, cx));
    let busy = Rc::new(Cell::new(false));
    let submit: Submit = Rc::new({
        let (address, password, again, busy) = (
            address.clone(),
            password.clone(),
            again.clone(),
            busy.clone(),
        );
        move |window, cx| {
            let uri = address.read(cx).value().trim().to_string();
            let password = password.read(cx).value().to_string();
            if let Some(problem) = password_problem(&password, &again.read(cx).value()) {
                let problem = trf(problem, &[&MIN_PASSWORD_CHARS.to_string()]);
                window.push_notification(Notification::error(problem), cx);
                return;
            }
            let (state, sql, busy) = (state.clone(), sql.clone(), busy.clone());
            upload(state, sql, uri, password, busy, window, cx);
        }
    });

    window.open_dialog(cx, move |dialog, _, cx| {
        let working = busy.get();
        dialog
            .title(tr("dialog.encrypted_upload.title"))
            .w(crate::workspace::ui::scale::design(DIALOG_WIDTH))
            .close_button(!working)
            .overlay_closable(!working)
            .on_cancel({
                let busy = busy.clone();
                move |_, _, _| !busy.get()
            })
            .on_ok(stay_after(&submit))
            .child(
                v_flex()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("dialog.encrypted_upload.description")),
                    )
                    .child(labeled_field(
                        tr("dialog.encrypted_upload.address"),
                        Input::new(&address).into_any_element(),
                        cx,
                    ))
                    .child(labeled_field(
                        tr("dialog.encrypted.password"),
                        password_field(&password),
                        cx,
                    ))
                    .child(labeled_field(
                        tr("dialog.encrypted_upload.password_again"),
                        password_field(&again),
                        cx,
                    )),
            )
            .footer(
                DialogFooter::new()
                    .gap_2()
                    .child(
                        Button::new("cancel")
                            .outline()
                            .label(tr("common.cancel"))
                            .disabled(working)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("confirm-encrypted-upload")
                            .primary()
                            .label(tr("dialog.encrypted_upload.confirm"))
                            .loading(working)
                            .disabled(working)
                            .on_click({
                                let submit = submit.clone();
                                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                    submit(window, cx)
                                }
                            }),
                    ),
            )
    });
}

fn upload(
    state: Entity<AppState>,
    sql: String,
    uri: String,
    password: String,
    busy: Rc<Cell<bool>>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(config) = state.read(cx).s3_config.clone() else {
        return;
    };
    if busy.replace(true) {
        return;
    }
    window.refresh();
    window
        .spawn(cx, async move |cx| {
            let target = uri.clone();
            let result =
                smol::unblock(move || encrypted::upload(&config, &sql, &target, &password)).await;
            cx.update(|window, cx| {
                busy.set(false);
                window.refresh();
                match result {
                    Ok(()) => {
                        window.close_dialog(cx);
                        window.push_notification(
                            Notification::info(trf("notify.encrypted.uploaded", &[&uri])),
                            cx,
                        );
                        state.update(cx, |state, cx| state.s3_object_added(uri, cx));
                    }
                    // The dialog stays, with what was typed, to try again.
                    Err(e) => window.push_notification(
                        Notification::error(trf("notify.encrypted.failed", &[&e.to_string()])),
                        cx,
                    ),
                }
            })
            .ok();
        })
        .detach();
}

/// A Parquet file on S3 was clicked, and the plain query for it is in the
/// editor. If the file turns out to be encrypted, put the query that reads
/// it there instead, once its password is known.
pub fn open_if_encrypted(
    state: &Entity<AppState>,
    workspace: Entity<Workspace>,
    uri: String,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(config) = state.read(cx).s3_config.clone() else {
        return;
    };
    window
        .spawn(cx, async move |cx| {
            let target = uri.clone();
            let found = smol::unblock(move || {
                let protection = encrypted::protection(&config, &target)?;
                let unlocked = matches!(
                    protection,
                    Protection::Password(salt) if encrypted::is_unlocked(&target, &salt)
                );
                anyhow::Ok((protection, unlocked))
            })
            .await;
            cx.update(|window, cx| match found {
                Ok((Protection::Password(salt), true)) => {
                    fill(&workspace, &uri, &salt, window, cx);
                }
                Ok((Protection::Password(salt), false)) => {
                    open_password_dialog(workspace, uri, salt, window, cx);
                }
                Ok((Protection::OtherKey, _)) => window
                    .push_notification(Notification::warning(tr("notify.encrypted.other_key")), cx),
                // Not encrypted, or not readable: the query says so itself.
                Ok((Protection::None, _)) | Err(_) => {}
            })
            .ok();
        })
        .detach();
}

fn fill(workspace: &Entity<Workspace>, uri: &str, salt: &Salt, window: &mut Window, cx: &mut App) {
    workspace.update(cx, |workspace, cx| {
        workspace.fill_active_editor(encrypted::select_sql(uri, salt), window, cx);
    });
}

fn open_password_dialog(
    workspace: Entity<Workspace>,
    uri: String,
    salt: Salt,
    window: &mut Window,
    cx: &mut App,
) {
    let password = password_input(window, cx);
    password.update(cx, |input, cx| input.focus(window, cx));
    let busy = Rc::new(Cell::new(false));
    let name: SharedString = uri.clone().into();
    let submit: Submit = Rc::new({
        let (password, busy) = (password.clone(), busy.clone());
        move |window, cx| {
            let typed = password.read(cx).value().to_string();
            if typed.is_empty() || busy.replace(true) {
                return;
            }
            window.refresh();
            let (workspace, uri, busy) = (workspace.clone(), uri.clone(), busy.clone());
            let password = password.clone();
            window
                .spawn(cx, async move |cx| {
                    let target = uri.clone();
                    let result =
                        smol::unblock(move || encrypted::unlock(&target, &salt, &typed)).await;
                    cx.update(|window, cx| {
                        busy.set(false);
                        window.refresh();
                        match result {
                            Ok(()) => {
                                window.close_dialog(cx);
                                fill(&workspace, &uri, &salt, window, cx);
                            }
                            Err(e) => {
                                window.push_notification(Notification::error(e.to_string()), cx);
                                // Ready for another try.
                                password.update(cx, |input, cx| {
                                    input.set_value("", window, cx);
                                    input.focus(window, cx);
                                });
                            }
                        }
                    })
                    .ok();
                })
                .detach();
        }
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        let working = busy.get();
        dialog
            .title(tr("dialog.encrypted_open.title"))
            .w(crate::workspace::ui::scale::design(DIALOG_WIDTH))
            .close_button(!working)
            .overlay_closable(!working)
            .on_cancel({
                let busy = busy.clone();
                move |_, _, _| !busy.get()
            })
            .on_ok(stay_after(&submit))
            .child(
                v_flex()
                    .gap_3()
                    .child(div().text_sm().child(name.clone()))
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("dialog.encrypted_open.description")),
                    )
                    .child(labeled_field(
                        tr("dialog.encrypted.password"),
                        password_field(&password),
                        cx,
                    )),
            )
            .footer(
                DialogFooter::new()
                    .gap_2()
                    .child(
                        Button::new("cancel")
                            .outline()
                            .label(tr("common.cancel"))
                            .disabled(working)
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("confirm-encrypted-open")
                            .primary()
                            .label(tr("dialog.encrypted_open.confirm"))
                            .loading(working)
                            .disabled(working)
                            .on_click({
                                let submit = submit.clone();
                                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                    submit(window, cx)
                                }
                            }),
                    ),
            )
    });
}

#[cfg(test)]
mod tests {
    // No `gpui_kit::*` glob: it would shadow the built-in `#[test]`.
    use super::{open_if_encrypted, open_upload_dialog, password_problem, AppState, Workspace};
    use crate::storage::s3::S3Config;
    use crate::test_support::Opened as _;
    use gpui_kit::component::{Theme, ThemeMode, WindowExt as _};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{AnyWindowHandle, AppContext, Entity, TestAppContext};

    #[test]
    fn a_password_is_long_enough_and_typed_twice() {
        assert_eq!(
            password_problem("1234567", "1234567"),
            Some("notify.encrypted.short_password")
        );
        // Characters, not bytes.
        assert_eq!(
            password_problem("密码密码", "密码密码"),
            Some("notify.encrypted.short_password")
        );
        assert_eq!(
            password_problem("12345678", "12345679"),
            Some("notify.encrypted.passwords_differ")
        );
        assert_eq!(password_problem("12345678", "12345678"), None);
    }

    struct Opened {
        window: AnyWindowHandle,
        state: Entity<AppState>,
        workspace: Entity<Workspace>,
    }

    fn open(config: Option<S3Config>, cx: &mut TestAppContext) -> Opened {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        let (window, workspace) = cx
            .update(|cx| {
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    let state = cx.new(AppState::new);
                    crate::workspace::ui::save_database::register_state(state.clone(), cx);
                    state.update(cx, |state, cx| state.set_s3_configured(config, cx));
                    cx.new(|cx| Workspace::new(state, window, cx))
                })
            })
            .opened(cx)
            .unwrap();
        let state = cx.update(|cx| crate::workspace::ui::save_database::window_state(cx).unwrap());
        Opened {
            window,
            state,
            workspace,
        }
    }

    /// Type each of `fields` into the dialog, from the one it opens on, and
    /// click `button`.
    fn submit(opened: &Opened, fields: &[&str], button: &'static str, cx: &mut TestAppContext) {
        for (ix, text) in fields.iter().enumerate() {
            cx.update_window(opened.window, |_, window, cx| {
                window.render_frame(cx);
                if ix > 0 {
                    window.press("tab", cx);
                }
                window.input(text, cx);
            })
            .unwrap();
        }
        cx.update_window(opened.window, |_, window, cx| {
            window.render_frame(cx);
            window.click(button, cx);
        })
        .unwrap();
    }

    /// Wait for the dialog to be open, or not.
    #[track_caller]
    fn wait_for_dialog(opened: &Opened, open: bool, cx: &mut TestAppContext) {
        for _ in 0..200 {
            cx.run_until_parked();
            let now = cx
                .update_window(opened.window, |_, window, cx| window.has_active_dialog(cx))
                .unwrap();
            if now == open {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("the dialog never became open = {open}");
    }

    fn config(endpoint: &str, key_id: &str, secret: &str) -> S3Config {
        S3Config {
            endpoint: endpoint.into(),
            region: "us-east-1".into(),
            key_id: key_id.into(),
            secret: secret.into(),
        }
    }

    #[gpui_kit::test]
    fn nothing_is_uploaded_without_s3_or_a_usable_password(cx: &mut TestAppContext) {
        let opened = open(None, cx);
        cx.update_window(opened.window, |_, window, cx| {
            open_upload_dialog("SELECT 1".into(), window, cx);
            assert!(!window.has_active_dialog(cx));
            opened.state.update(cx, |state, cx| {
                state.set_s3_configured(Some(config("http://127.0.0.1:9", "k", "s")), cx)
            });
            open_upload_dialog("SELECT 1".into(), window, cx);
            assert!(window.has_active_dialog(cx));
        })
        .unwrap();
        submit(
            &opened,
            &["s3://b/x.parquet", "12345678", "12345679"],
            "confirm-encrypted-upload",
            cx,
        );
        // Still there, and not working on it; Enter is no way around it.
        cx.update_window(opened.window, |_, window, cx| {
            assert!(window.has_active_dialog(cx));
            window.press("enter", cx);
            assert!(window.has_active_dialog(cx));
            window.render_frame(cx);
            window.click("cancel", cx);
            assert!(!window.has_active_dialog(cx));
        })
        .unwrap();
    }

    /// The whole of it, as a person does it; see
    /// `compute::encrypted::tests::encrypted_upload_round_trip` for the server.
    #[gpui_kit::test]
    #[ignore = "needs an S3 server and the httpfs extension"]
    fn encrypted_upload_round_trip_in_the_window(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let env = std::env::var("DUCKLOCAL_TEST_S3").unwrap();
        let [endpoint, key_id, secret, bucket] = env.split(' ').collect::<Vec<_>>()[..] else {
            panic!("DUCKLOCAL_TEST_S3 is ENDPOINT KEY_ID SECRET BUCKET");
        };
        let config = config(endpoint, key_id, secret);
        let _guard = crate::compute::db::connection_guard();
        let connect = || {
            crate::compute::db::open_memory().unwrap();
            crate::compute::db::set_s3_secret(&config).unwrap();
        };
        connect();
        let opened = open(Some(config.clone()), cx);
        let uri = format!("s3://{bucket}/window/{}.parquet", std::process::id());

        cx.update_window(opened.window, |_, window, cx| {
            open_upload_dialog("SELECT 42 AS answer".into(), window, cx);
        })
        .unwrap();
        submit(
            &opened,
            &[&uri, "correct horse", "correct horse"],
            "confirm-encrypted-upload",
            cx,
        );
        wait_for_dialog(&opened, false, cx);

        // Another session clicks the file.
        connect();
        let click = |cx: &mut TestAppContext| {
            cx.update_window(opened.window, |_, window, cx| {
                open_if_encrypted(
                    &opened.state,
                    opened.workspace.clone(),
                    uri.clone(),
                    window,
                    cx,
                );
            })
            .unwrap();
        };
        click(cx);
        wait_for_dialog(&opened, true, cx);
        submit(&opened, &["wrong horse"], "confirm-encrypted-open", cx);
        // Long enough for the try to fail; the dialog stays for another.
        for _ in 0..40 {
            cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        wait_for_dialog(&opened, true, cx);
        cx.update_window(opened.window, |_, window, cx| {
            window.render_frame(cx);
            window.input("correct horse", cx);
            window.press("enter", cx);
        })
        .unwrap();
        wait_for_dialog(&opened, false, cx);
        let sql = cx
            .update(|cx| opened.workspace.read(cx).active_editor_text(cx))
            .unwrap();
        assert!(sql.contains("footer_key: 'ducklocal_"), "{sql}");
        let outcome = crate::compute::query::run(&sql).unwrap();
        let crate::compute::query::QueryOutcome::Rows(rows) = outcome else {
            panic!("no rows");
        };
        assert_eq!(rows.rows, [["42"]]);
        crate::compute::db::close().unwrap();
    }
}
