//! Keys the code editors share beyond gpui-base's own.
//!
//! * Tab takes the completion the menu has selected, as Enter does; with no
//!   menu open it indents, as it always has.
//! * Ctrl+Space asks for completions at the caret — after the menu was
//!   dismissed, or before anything has been typed.
//!
//! gpui-base binds Tab to indenting in every editor and leaves the request
//! for completions unbound. Both bindings here are made after its own, in the
//! same key context, so they come first. Ctrl+Space dispatches gpui-base's
//! own request. Tab dispatches [`AcceptCompletion`], which the element around
//! an editor answers when that editor's menu is open
//! ([`tab_accepts_completion`]); otherwise it lets the action pass, and the
//! next binding for the key, gpui-base's indent, runs as before.

use gpui_kit::base::input::{EditorState, Enter, ShowCompletions};
use gpui_kit::{actions, App, Entity, InteractiveElement, KeyBinding};

actions!(
    ducklocal,
    [
        /// Tab in a code editor: take the selected completion when the
        /// menu is open, indent otherwise.
        AcceptCompletion
    ]
);

/// The key context of a code editor (gpui-base's editor mode of `Input`).
const EDITOR_KEY_CONTEXT: &str = "Input && mode == editor";

/// Tab and Ctrl+Space in a code editor.
pub(super) fn bindings(cx: &App) -> [KeyBinding; 2] {
    [
        super::bind("tab", AcceptCompletion, Some(EDITOR_KEY_CONTEXT), cx),
        super::bind("ctrl-space", ShowCompletions, Some(EDITOR_KEY_CONTEXT), cx),
    ]
}

/// `element` — the one holding `editor` — with Tab taking the completion the
/// editor's menu has selected while one is open.
pub fn tab_accepts_completion<E: InteractiveElement>(
    element: E,
    editor: &Entity<EditorState>,
) -> E {
    let editor = editor.clone();
    element.on_action(move |_: &AcceptCompletion, window, cx| {
        if editor.read(cx).completion_menu_state().open {
            // The menu's own confirm: what Enter does with it open.
            window.dispatch_action(
                Box::new(Enter {
                    secondary: false,
                    shift: false,
                }),
                cx,
            );
        } else {
            cx.propagate();
        }
    })
}

#[cfg(test)]
mod tests {
    use gpui_kit::base::input::EditorState;
    use gpui_kit::component::input::Editor;
    use gpui_kit::component::{Theme, ThemeMode};
    use gpui_kit::{
        div, AnyWindowHandle, AppContext as _, Context, Entity, IntoElement, ParentElement, Render,
        Styled as _, TestAppContext, Window, WindowOptions,
    };

    use crate::test_support::Opened as _;

    /// An editor with the SQL completions, inside the element that answers
    /// Tab, as the query tab has it.
    struct Harness {
        editor: Entity<EditorState>,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            super::tab_accepts_completion(div().size_full(), &self.editor)
                .child(Editor::new(&self.editor))
        }
    }

    fn open(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<EditorState>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        let (window, harness) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    let state = cx.new(crate::workspace::state::AppState::new);
                    let provider =
                        crate::workspace::ui::completion::SqlCompletionProvider::new(state);
                    let editor = cx.new(|cx| {
                        let mut editor = EditorState::new(window, cx);
                        editor.lsp_mut().completion_provider = Some(provider);
                        editor
                    });
                    cx.new(|_| Harness { editor })
                })
            })
            .opened(cx)
            .expect("open test window");
        let editor = cx.read(|cx| harness.read(cx).editor.clone());
        cx.update_window(window, |_, window, cx| {
            editor.update(cx, |editor, cx| editor.focus(window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        (window, editor)
    }

    fn text(cx: &TestAppContext, editor: &Entity<EditorState>) -> String {
        cx.read(|cx| editor.read(cx).value().to_string())
    }

    fn menu_open(cx: &TestAppContext, editor: &Entity<EditorState>) -> bool {
        cx.read(|cx| editor.read(cx).completion_menu_state().open)
    }

    #[gpui_kit::test]
    fn tab_takes_the_selected_completion_and_ctrl_space_asks_again(cx: &mut TestAppContext) {
        let (window, editor) = open(cx);
        cx.simulate_input(window, "SEL");
        cx.run_until_parked();
        assert!(menu_open(cx, &editor), "typing a prefix offers completions");
        cx.simulate_keystrokes(window, "tab");
        cx.run_until_parked();
        assert_eq!(text(cx, &editor), "SELECT");
        assert!(!menu_open(cx, &editor));

        // Dismissed, the menu comes back on request, without typing.
        cx.simulate_input(window, " FR");
        cx.run_until_parked();
        assert!(menu_open(cx, &editor));
        cx.simulate_keystrokes(window, "escape");
        cx.run_until_parked();
        assert!(!menu_open(cx, &editor), "escape dismisses it");
        cx.simulate_keystrokes(window, "ctrl-space");
        cx.run_until_parked();
        assert!(menu_open(cx, &editor), "ctrl-space asks for it again");
        cx.simulate_keystrokes(window, "tab");
        cx.run_until_parked();
        assert_eq!(text(cx, &editor), "SELECT FROM");
    }

    #[gpui_kit::test]
    fn tab_with_no_menu_open_still_indents(cx: &mut TestAppContext) {
        let (window, editor) = open(cx);
        cx.simulate_keystrokes(window, "tab");
        cx.run_until_parked();
        let indented = text(cx, &editor);
        assert!(
            !indented.is_empty() && indented.trim().is_empty(),
            "{indented:?}"
        );
        assert!(!menu_open(cx, &editor));
    }
}
