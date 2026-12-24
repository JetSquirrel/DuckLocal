//! The question asked before DuckLocal loads extensions DuckDB has not
//! signed: when a `LOAD` or an `INSTALL` was refused for that, and when the
//! box on the Extensions page is ticked.

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::{v_flex, ActiveTheme, WindowExt};
use gpui_kit::*;

use crate::i18n::tr;
use crate::workspace::state::{AppState, OpenRequest};
use crate::workspace::ui::run::Executed;

/// Ask, when `executed` failed because an extension is unsigned. The error
/// stays in the results whatever the answer is.
pub(crate) fn ask_if_refused(
    state: &Entity<AppState>,
    executed: &Executed,
    window: &mut Window,
    cx: &mut App,
) {
    let refused = executed.script.steps.iter().any(|step| {
        matches!(&step.outcome, Some(Err(error))
            if crate::compute::extensions::refused_as_unsigned(&error.to_string()))
    });
    if refused {
        ask(state.clone(), window, cx);
    }
}

/// Say what allowing unsigned extensions means, and allow them only when the
/// person says so. Not over another dialog: whatever that one asks came
/// first, and the next refused `LOAD` asks this again.
pub(crate) fn ask(state: Entity<AppState>, window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    window.open_dialog(cx, move |dialog, _, cx| {
        let state = state.clone();
        dialog
            .title(tr("dialog.unsigned_extensions.title"))
            .w(crate::workspace::ui::scale::design(460.))
            .child(
                v_flex()
                    .gap_3()
                    .text_sm()
                    .child(tr("dialog.unsigned_extensions.risk"))
                    .child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child(tr("dialog.unsigned_extensions.reopens")),
                    ),
            )
            .footer(
                DialogFooter::new()
                    .gap_2()
                    .child(
                        Button::new("unsigned-extensions-cancel")
                            .outline()
                            .label(tr("common.cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("unsigned-extensions-allow")
                            .danger()
                            .label(tr("dialog.unsigned_extensions.allow"))
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                crate::workspace::ui::run_open_request(
                                    state.clone(),
                                    OpenRequest::AllowUnsigned,
                                    false,
                                    window,
                                    cx,
                                );
                            }),
                    ),
            )
    });
}
