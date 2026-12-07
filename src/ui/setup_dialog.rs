//! "Command line & AI" setup dialog.

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme, Icon, IconName, Sizable, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::i18n::{tr, trf};
use crate::setup::{self, CommandStatus, SkillStatus};

const DIALOG_WIDTH: f32 = 520.;

pub fn open(window: &mut Window, cx: &mut App) {
    window
        .spawn(cx, async move |cx| {
            let (command, skill) =
                smol::unblock(|| (setup::command_status(), setup::claude_skill_status())).await;
            cx.update(move |window, cx| show(command, skill, window, cx))
                .ok();
        })
        .detach();
}

fn show(command: CommandStatus, skill: SkillStatus, window: &mut Window, cx: &mut App) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let command_done = matches!(command, CommandStatus::Installed(_));
        let skill_done = matches!(skill, SkillStatus::Current(_));
        let (command_status, command_ok): (SharedString, bool) = match &command {
            CommandStatus::Installed(p) => (
                trf("setup.command.installed", &[&p.display().to_string()]).into(),
                true,
            ),
            CommandStatus::Elsewhere(p) => (
                trf("setup.command.elsewhere", &[&p.display().to_string()]).into(),
                false,
            ),
            CommandStatus::NotInstalled => (tr("setup.command.not_installed").into(), false),
        };
        let (skill_status, skill_ok) = match &skill {
            SkillStatus::Current(_) => (tr("setup.ai.claude.installed"), true),
            SkillStatus::Outdated(_) => (tr("setup.ai.claude.outdated"), false),
            SkillStatus::NotInstalled => (tr("setup.ai.claude.missing"), false),
        };
        let action_btn = |id: &'static str,
                          primary: bool,
                          label: &'static str,
                          run: fn(&mut Window, &mut App)| {
            Button::new(id)
                .small()
                .map(|b| if primary { b.primary() } else { b.outline() })
                .label(tr(label))
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    run(window, cx);
                })
        };

        dialog
            .title(tr("setup.title"))
            .w(crate::ui::scale::design(DIALOG_WIDTH))
            .child(
                v_flex()
                    .gap_4()
                    .child(
                        section("setup.command.heading", "setup.command.description", cx).child(
                            row(
                                status(command_status, command_ok, cx),
                                Some(action_btn(
                                    "install-command",
                                    !command_done,
                                    if command_done {
                                        "setup.command.reinstall"
                                    } else {
                                        "setup.command.install"
                                    },
                                    install_command,
                                )),
                            ),
                        ),
                    )
                    .child(div().h_px().bg(cx.theme().border))
                    .child(
                        section("setup.ai.heading", "setup.ai.description", cx)
                            .child(row(
                                v_flex()
                                    .child(div().text_sm().child(tr("setup.ai.claude")))
                                    .child(status(skill_status.into(), skill_ok, cx)),
                                (!skill_done).then(|| {
                                    action_btn(
                                        "install-skill",
                                        command_done,
                                        match skill {
                                            SkillStatus::NotInstalled => "setup.ai.claude.install",
                                            _ => "setup.ai.claude.update",
                                        },
                                        install_skill,
                                    )
                                }),
                            ))
                            .child(row(
                                v_flex()
                                    .child(div().text_sm().child(tr("setup.ai.other")))
                                    .child(crate::ui::muted_xs(
                                        tr("setup.ai.other.description"),
                                        cx,
                                    )),
                                Some(
                                    Button::new("copy-brief")
                                        .small()
                                        .outline()
                                        .icon(IconName::Copy)
                                        .label(tr("setup.ai.other.copy"))
                                        .on_click(|_, window, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                setup::agent_prompt(),
                                            ));
                                            window.push_notification(
                                                Notification::success(tr(
                                                    "notify.setup.prompt_copied",
                                                )),
                                                cx,
                                            );
                                        }),
                                ),
                            )),
                    ),
            )
    });
}

fn section(title: &'static str, description: &'static str, cx: &App) -> Div {
    v_flex().gap_3().child(
        v_flex()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr(title)),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr(description)),
            ),
    )
}

fn row(label: impl IntoElement, action: Option<impl IntoElement>) -> impl IntoElement {
    h_flex()
        .gap_3()
        .items_center()
        .justify_between()
        .child(div().min_w_0().flex_1().child(label))
        .children(action.map(|a| div().flex_none().child(a)))
}

fn status(text: SharedString, ok: bool, cx: &App) -> impl IntoElement {
    h_flex()
        .gap_1()
        .items_center()
        .text_xs()
        .text_color(if ok {
            cx.theme().success
        } else {
            cx.theme().muted_foreground
        })
        .when(ok, |this| {
            this.child(Icon::new(IconName::CircleCheck).xsmall())
        })
        .child(div().min_w_0().truncate().child(text))
}

fn run_setup_task<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    notify: impl FnOnce(T) -> Notification + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    window
        .spawn(cx, async move |cx| {
            let result = smol::unblock(work).await;
            cx.update(move |window, cx| window.push_notification(notify(result), cx))
                .ok();
        })
        .detach();
}

fn install_command(window: &mut Window, cx: &mut App) {
    run_setup_task(
        setup::install_command,
        |result| match result {
            Ok(installed) if installed.needs_path => Notification::warning(trf(
                "notify.setup.command_needs_path",
                &[&installed.path.display().to_string()],
            )),
            Ok(_) => Notification::success(tr("notify.setup.command_installed")),
            Err(e) => Notification::error(trf("notify.setup.command_failed", &[&e.to_string()])),
        },
        window,
        cx,
    );
}

fn install_skill(window: &mut Window, cx: &mut App) {
    run_setup_task(
        setup::install_claude_skill,
        |result| match result {
            Ok(dir) => Notification::success(trf(
                "notify.setup.skill_installed",
                &[&dir.display().to_string()],
            )),
            Err(e) => Notification::error(trf("notify.setup.skill_failed", &[&e.to_string()])),
        },
        window,
        cx,
    );
}
