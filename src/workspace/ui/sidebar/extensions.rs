//! The sidebar's 扩展 page: every extension DuckDB knows of, whether it is
//! built in, installed or loaded, and buttons to install, load or update it.
//! A few community extensions are listed before they are installed; any
//! other installs by name from the box at the top. One DuckDB will not load
//! on its own has a Load automatically box, ticked once it is loaded.
//!
//! The list is read on demand — when the page is shown, after each action,
//! and on a new connection while the page is open — never cached past that:
//! a `LOAD` typed in a query tab changes it too.

use std::rc::Rc;

use gpui_kit::component::button::Button;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::Input;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme, Disableable, Sizable, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::Sidebar;
use crate::compute::extensions::{ExtensionAction, ExtensionInfo, Origin};
use crate::i18n::{tr, trf};

/// What the page shows.
pub(super) enum ExtensionList {
    NotLoaded,
    Loading,
    Loaded(Rc<Vec<ExtensionInfo>>),
    Failed(String),
}

impl Sidebar {
    /// Re-read the list from the engine.
    pub(super) fn reload_extensions(&mut self, cx: &mut Context<Self>) {
        if matches!(self.extensions, ExtensionList::Loading) {
            return;
        }
        // Keep showing the old list while the new one loads, so a row's
        // buttons do not flicker away after every action.
        if !matches!(self.extensions, ExtensionList::Loaded(_)) {
            self.extensions = ExtensionList::Loading;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (result, at_launch, unsigned) = crate::storage::epoch::unblock(|| {
                (
                    crate::compute::extensions::list(),
                    crate::compute::extensions::at_launch(),
                    crate::compute::extensions::unsigned_allowed(),
                )
            })
            .await;
            this.update(cx, |this, cx| {
                this.extensions_at_launch = at_launch;
                this.unsigned_extensions = unsigned;
                this.extensions = match result {
                    Ok(list) => ExtensionList::Loaded(Rc::new(list)),
                    Err(e) => ExtensionList::Failed(e.to_string()),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Install the community extension named in the box.
    pub(super) fn install_typed_extension(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self
            .community_name
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        if name.is_empty() {
            return;
        }
        if !crate::compute::extensions::is_extension_name(&name) {
            window.push_notification(
                Notification::error(trf("sidebar.extensions.bad_name", &[&name])),
                cx,
            );
            return;
        }
        self.run_extension_action(name, ExtensionAction::Install, true, window, cx);
    }

    fn run_extension_action(
        &mut self,
        name: String,
        action: ExtensionAction,
        typed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.extension_busy.is_some() {
            return;
        }
        self.extension_busy = Some(name.clone());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let target = name.clone();
            let result = crate::storage::epoch::unblock(move || {
                crate::compute::extensions::act(&target, action, typed)
            })
            .await;
            this.update_in(cx, |this, window, cx| {
                this.extension_busy = None;
                let key = match action {
                    ExtensionAction::Install => "sidebar.extensions.installed_notice",
                    ExtensionAction::Load => "sidebar.extensions.loaded_notice",
                    ExtensionAction::Update => "sidebar.extensions.updated_notice",
                };
                if typed && result.is_ok() {
                    this.community_name
                        .update(cx, |input, cx| input.set_value("", window, cx));
                }
                match result {
                    Ok(()) => window.push_notification(trf(key, &[&name]), cx),
                    Err(e) => {
                        let error = e.to_string();
                        window.push_notification(
                            Notification::error(trf("sidebar.extensions.failed", &[&name, &error])),
                            cx,
                        );
                        if crate::compute::extensions::refused_as_unsigned(&error) {
                            let state = this.state.clone();
                            crate::workspace::ui::unsigned_extensions::ask(state, window, cx);
                        }
                    }
                }
                // A loaded extension can bring tables and functions with it.
                if action != ExtensionAction::Install {
                    this.refresh_catalog(cx);
                }
                this.reload_extensions(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Tick or untick an extension's Load automatically.
    fn toggle_at_launch(&mut self, name: String, on: bool, cx: &mut Context<Self>) {
        // Shown at once; the list is read back once it is written.
        if on {
            self.extensions_at_launch.insert(name.clone());
        } else {
            self.extensions_at_launch.remove(&name);
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let _ = crate::storage::epoch::unblock(move || {
                crate::compute::extensions::set_at_launch(&name, on)
            })
            .await;
            this.update(cx, |this, cx| this.reload_extensions(cx)).ok();
        })
        .detach();
    }

    /// Tick or untick Allow unsigned extensions. Ticking only asks: the box
    /// follows the setting, which the answer changes.
    fn toggle_unsigned(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if on {
            let state = self.state.clone();
            crate::workspace::ui::unsigned_extensions::ask(state, window, cx);
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let result =
                crate::storage::epoch::unblock(crate::compute::extensions::refuse_unsigned).await;
            this.update_in(cx, |this, window, cx| {
                if let Err(e) = result {
                    window.push_notification(
                        Notification::error(trf(
                            "sidebar.extensions.unsigned.off_failed",
                            &[&e.to_string()],
                        )),
                        cx,
                    );
                }
                this.reload_extensions(cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn render_extensions(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let message = |text: String, cx: &mut Context<Self>| {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .p_4()
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .text_center()
                        .child(text),
                )
                .into_any_element()
        };
        let list = match &self.extensions {
            ExtensionList::NotLoaded | ExtensionList::Loading => {
                return message(tr("sidebar.extensions.loading").to_string(), cx)
            }
            ExtensionList::Failed(e) => return message(e.clone(), cx),
            ExtensionList::Loaded(list) => list.clone(),
        };
        let busy = self.extension_busy.clone();
        let typed_busy = busy.is_some();
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.community_name).xsmall()),
                    )
                    .child(
                        Button::new("extension-install-typed")
                            .outline()
                            .xsmall()
                            .label(tr("sidebar.extensions.install"))
                            .tooltip(tr("sidebar.extensions.install.community_tooltip"))
                            .disabled(typed_busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.install_typed_extension(window, cx)
                            })),
                    ),
            )
            .child(
                div()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Checkbox::new("extensions-allow-unsigned")
                            .xsmall()
                            .label(tr("sidebar.extensions.unsigned"))
                            .tooltip(tr("sidebar.extensions.unsigned.tooltip"))
                            .checked(self.unsigned_extensions)
                            .on_click(cx.listener(|this, on: &bool, window, cx| {
                                this.toggle_unsigned(*on, window, cx)
                            })),
                    ),
            )
            .child(
                v_flex()
                    .id("extension-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(list.iter().enumerate().map(|(ix, ext)| {
                        let is_last = ix + 1 == list.len();
                        self.render_extension(ix, ext, is_last, busy.as_deref(), cx)
                    })),
            )
            .into_any_element()
    }

    fn render_extension(
        &self,
        ix: usize,
        ext: &ExtensionInfo,
        is_last: bool,
        busy: Option<&str>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let status = if ext.loaded {
            Tag::success().child(tr("sidebar.extensions.status.loaded"))
        } else if ext.installed {
            Tag::info().child(tr("sidebar.extensions.status.installed"))
        } else {
            Tag::secondary().child(tr("sidebar.extensions.status.available"))
        };
        let origin = match ext.origin {
            Origin::Builtin => Some(tr("sidebar.extensions.origin.builtin").to_string()),
            Origin::Repository | Origin::Other => ext.installed_from.clone(),
            Origin::NotInstalled if ext.community => Some("community".to_string()),
            Origin::NotInstalled => None,
        };
        let meta = [ext.version.clone(), origin]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(crate::i18n::sep());
        let this_busy = busy == Some(ext.name.as_str());
        let any_busy = busy.is_some();

        let action_button = |id: &'static str,
                             label: &'static str,
                             action: ExtensionAction,
                             cx: &mut Context<Self>| {
            let name = ext.name.clone();
            let install_tooltip = if crate::compute::extensions::is_large_download(&ext.name) {
                "sidebar.extensions.install.large_tooltip"
            } else if ext.community {
                "sidebar.extensions.install.community_tooltip"
            } else {
                "sidebar.extensions.install.tooltip"
            };
            Button::new((id, ix))
                .outline()
                .xsmall()
                .label(tr(label))
                // Installing is a download: say so before it is one.
                .when(matches!(action, ExtensionAction::Install), |button| {
                    button.tooltip(tr(install_tooltip))
                })
                .loading(this_busy)
                .disabled(any_busy)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.run_extension_action(name.clone(), action, false, window, cx);
                }))
        };

        v_flex()
            .id(("extension", ix))
            .w_full()
            .px_3()
            .py_2()
            .gap_1()
            .when(!is_last, |this| this.border_b_1())
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_sm()
                            .font_family(cx.theme().mono_font_family.clone())
                            .truncate()
                            .child(ext.name.clone()),
                    )
                    .child(status.xsmall())
                    .when(ext.community, |row| {
                        row.child(
                            Tag::warning()
                                .xsmall()
                                .child(tr("sidebar.extensions.community")),
                        )
                    })
                    .child(div().flex_1())
                    .when(ext.can_install(), |row| {
                        row.child(action_button(
                            "extension-install",
                            "sidebar.extensions.install",
                            ExtensionAction::Install,
                            cx,
                        ))
                    })
                    .when(ext.can_load(), |row| {
                        row.child(action_button(
                            "extension-load",
                            "sidebar.extensions.load",
                            ExtensionAction::Load,
                            cx,
                        ))
                    })
                    .when(ext.can_update(), |row| {
                        row.child(action_button(
                            "extension-update",
                            "sidebar.extensions.update",
                            ExtensionAction::Update,
                            cx,
                        ))
                    }),
            )
            .when_some(ext.description.clone(), |this, description| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .line_clamp(2)
                        .child(description),
                )
            })
            .when(!meta.is_empty(), |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .font_family(cx.theme().mono_font_family.clone())
                        .truncate()
                        .child(meta),
                )
            })
            // Only where DuckDB would not load it on its own: a builtin
            // always is, and a core extension autoloads.
            .when(crate::compute::extensions::needs_loading(ext), |this| {
                let sidebar = cx.entity().downgrade();
                let name = ext.name.clone();
                this.child(
                    Checkbox::new(("extension-at-launch", ix))
                        .xsmall()
                        .label(tr("sidebar.extensions.load_automatically"))
                        .tooltip(tr("sidebar.extensions.load_automatically.tooltip"))
                        .checked(self.extensions_at_launch.contains(&ext.name))
                        .on_click(move |checked, _, cx| {
                            let on = *checked;
                            sidebar
                                .update(cx, |this, cx| this.toggle_at_launch(name.clone(), on, cx))
                                .ok();
                        }),
                )
            })
    }
}
