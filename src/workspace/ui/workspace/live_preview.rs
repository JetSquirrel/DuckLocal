//! Live preview: a query tab's first rows as its query is typed, once the
//! person turns it on. What may be previewed, and at what cost, is
//! `compute::preview`'s to say; this decides when to ask.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::EditorState;
use gpui_kit::*;

use super::{run_range, Scope, Workspace, WorkspaceTab};
use crate::compute::overview::{Cancel, Cancelled};
use crate::compute::preview::{preview, Preview, Skipped, TIME_LIMIT};
use crate::workspace::ui::ToggleLivePreview;

/// The app setting the switch is kept under.
const SETTING: &str = "live_preview";

/// How long typing pauses before the query is read.
const PAUSE: Duration = Duration::from_millis(300);

/// Whether live preview is on, and the one under way.
pub(super) struct LivePreview {
    on: bool,
    /// Stops the query of the preview under way.
    cancel: Option<Arc<Cancel>>,
    /// The wait for a pause in typing, then the preview; replaced by the next.
    _task: Option<Task<()>>,
}

impl LivePreview {
    pub(super) fn load() -> Self {
        Self {
            on: crate::storage::settings::get(SETTING)
                .ok()
                .flatten()
                .is_some_and(|value| value == "true"),
            cancel: None,
            _task: None,
        }
    }

    pub(super) fn is_on(&self) -> bool {
        self.on
    }

    /// Drop the preview waited for or under way, letting go of the window's
    /// connection: a run is about to need it, or the SQL has changed.
    pub(super) fn stop(&mut self) {
        self._task = None;
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
    }
}

impl Workspace {
    pub(super) fn toggle_live_preview(
        &mut self,
        _: &ToggleLivePreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.live_preview.on = !self.live_preview.on;
        let on = self.live_preview.on;
        cx.background_spawn(async move {
            let value = if on { "true" } else { "false" };
            if let Err(error) = crate::storage::settings::set(SETTING, value) {
                tracing::warn!("Failed to keep the live preview setting: {error}");
            }
        })
        .detach();
        match self.active_tab().and_then(WorkspaceTab::as_query) {
            Some(tab) if on => {
                let editor = tab.editor.clone();
                self.preview_soon(&editor, window, cx);
            }
            _ => self.live_preview.stop(),
        }
        cx.notify();
    }

    /// `editor`'s text changed under someone's hands: preview the statement
    /// the cursor is in once they pause.
    pub(super) fn preview_soon(
        &mut self,
        editor: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.live_preview.stop();
        // A remote target's query is not this machine's to run.
        if !self.live_preview.on || !self.run_targets.current.is_local() {
            return;
        }
        let editor = editor.downgrade();
        self.live_preview._task = Some(cx.spawn_in(window, async move |this, cx| {
            smol::Timer::after(PAUSE).await;
            let started = this.update(cx, |this, cx| this.start_preview(&editor, cx));
            let Ok(Some((sql, results, cancel))) = started else {
                return;
            };
            let running = {
                let (sql, cancel) = (sql.clone(), cancel.clone());
                crate::storage::epoch::unblock(move || preview(&sql, &cancel))
            };
            let slow = {
                let cancel = cancel.clone();
                async move {
                    smol::Timer::after(TIME_LIMIT).await;
                    cancel.cancel();
                    // The preview ends as cancelled; this only stops it.
                    std::future::pending().await
                }
            };
            let outcome = smol::future::or(running, slow).await;
            this.update_in(cx, |this, window, cx| {
                this.live_preview.cancel = None;
                results.update(cx, |results, cx| match outcome {
                    Ok(Preview::Rows(rows)) => results.set_preview(rows, sql, window, cx),
                    Ok(Preview::Skipped(Skipped::NotAQuery)) => results.set_preview_note(None, cx),
                    Ok(Preview::Skipped(Skipped::MayReachFar)) => {
                        results.set_preview_note(Some("results.preview.far"), cx)
                    }
                    Ok(Preview::Skipped(Skipped::InTransaction)) => {
                        results.set_preview_note(Some("results.preview.transaction"), cx)
                    }
                    Err(error) if error.is::<Cancelled>() => {
                        results.set_preview_note(Some("results.preview.slow"), cx)
                    }
                    // Half a query fails all the time while it is typed: the
                    // last rows stay, and Run is what reports an error.
                    Err(_) => results.set_preview_note(None, cx),
                });
            })
            .ok();
        }));
    }

    /// What to preview of `editor`, and the handle that stops it; `None` when
    /// something else has the connection or the results are not showing rows.
    fn start_preview(
        &mut self,
        editor: &WeakEntity<EditorState>,
        cx: &App,
    ) -> Option<(
        String,
        Entity<crate::workspace::ui::results::ResultsPanel>,
        Arc<Cancel>,
    )> {
        if self.busy() {
            return None;
        }
        let tab = self
            .tabs
            .iter()
            .filter_map(WorkspaceTab::as_query)
            .find(|tab| tab.editor.entity_id() == editor.entity_id())?;
        if !tab.results.read(cx).takes_preview() {
            return None;
        }
        let editor = tab.editor.read(cx);
        let text = editor.value();
        let sql = text[run_range(&text, editor.selected_range(), Scope::AtCursor)].to_string();
        if sql.trim().is_empty() {
            return None;
        }
        let cancel = Arc::new(Cancel::default());
        self.live_preview.cancel = Some(cancel.clone());
        Some((sql, tab.results.clone(), cancel))
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::Opened as _;
    use crate::workspace::ui::workspace::Workspace;
    use gpui_kit::component::{Theme, ThemeMode};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext, Focusable, TestAppContext, WindowOptions};

    /// Typed into a real editor: nothing until it is turned on, then the
    /// rows of what is typed, with the last run still there to go back to.
    #[gpui_kit::test]
    fn typing_shows_the_first_rows_once_turned_on(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let _guard = crate::compute::db::connection_guard();
        crate::compute::db::open_memory().unwrap();
        crate::compute::db::execute("CREATE TABLE t AS SELECT range AS n FROM range(2500)")
            .unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        let (window, workspace) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    let state = cx.new(crate::workspace::state::AppState::new);
                    cx.new(|cx| Workspace::new(state, window, cx))
                })
            })
            .opened(cx)
            .expect("open test window");
        let summary = |cx: &gpui_kit::App| {
            let workspace = workspace.read(cx);
            let tab = workspace.tabs[workspace.active].as_query().unwrap();
            tab.results.read(cx).summary()
        };
        cx.update_window(window, |_, window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.live_preview.on = false;
                workspace.open_query_tab("FROM t LIMIT 2".into(), None, window, cx);
            });
            let editor = workspace.read(cx).tabs[1]
                .as_query()
                .unwrap()
                .editor
                .clone();
            editor.update(cx, |editor, cx| editor.set_selected_range(14..14, cx));
            editor.read(cx).focus_handle(cx).focus(window, cx);
            window.render_frame(cx);
        })
        .unwrap();
        // Runs what is pending until `done`, or for as long as a preview
        // that is not coming would have taken.
        let settle = |cx: &mut TestAppContext, done: &dyn Fn(&serde_json::Value) -> bool| {
            for _ in 0..150 {
                cx.run_until_parked();
                let shown = cx.update(|cx| summary(cx));
                if done(&shown) {
                    return shown;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            cx.update(|cx| summary(cx))
        };

        cx.simulate_keystrokes(window, "0");
        let shown = settle(cx, &|shown| shown["status"] != "empty");
        assert_eq!(shown["status"], "empty", "off until asked for: {shown}");

        // Turned on, the query as it stands shows at once.
        cx.simulate_keystrokes(window, "secondary-shift-l");
        let shown = settle(cx, &|shown| shown["row_count"] == 20);
        assert_eq!(shown["row_count"], 20, "{shown}");
        assert_eq!(shown["live_preview"], true, "{shown}");

        cx.simulate_keystrokes(window, "0 0");
        let shown = settle(cx, &|shown| shown["row_count"] == 1000);
        assert_eq!(shown["row_count"], 1000, "{shown}");
        assert_eq!(shown["truncated"], true, "{shown}");

        // A run is a run: all the rows, and nothing says preview.
        cx.simulate_keystrokes(window, "secondary-enter");
        let shown = settle(cx, &|shown| shown["row_count"] == 2000);
        assert_eq!(shown["row_count"], 2000, "{shown}");
        assert!(shown.get("live_preview").is_none(), "{shown}");

        // Half a word fails, and the rows stay as they were.
        cx.simulate_keystrokes(window, "x");
        let shown = settle(cx, &|shown| shown["row_count"] != 2000);
        assert_eq!(shown["row_count"], 2000, "{shown}");

        cx.simulate_keystrokes(window, "backspace backspace");
        let shown = settle(cx, &|shown| shown["row_count"] == 200);
        assert_eq!(shown["live_preview"], true, "{shown}");
        cx.update_window(window, |_, window, cx| {
            let results = workspace.read(cx).tabs[1]
                .as_query()
                .unwrap()
                .results
                .clone();
            results.update(cx, |results, cx| results.show_latest_run(window, cx));
        })
        .unwrap();
        let shown = cx.update(|cx| summary(cx));
        assert_eq!(shown["row_count"], 2000, "the run is still there: {shown}");
    }
}
