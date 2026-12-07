//! Sidebar extensions page: install, load, or update DuckDB extensions.

use std::rc::Rc;

use gpui_kit::component::button::Button;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme, Disableable, Sizable, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use super::Sidebar;
use crate::extensions::{ExtensionAction, ExtensionInfo, Origin};
use crate::i18n::{tr, trf};

pub(super) enum ExtensionList {
    NotLoaded,
    Loading,
    Loaded(Rc<Vec<ExtensionInfo>>),
    Failed(String),
}

impl Sidebar {
    pub(super) fn reload_extensions(&mut self, cx: &mut Context<Self>) {
        if matches!(self.extensions, ExtensionList::Loading) {
            return;
        }
        self.extensions_gen = self.extensions_gen.wrapping_add(1);
        let generation = self.extensions_gen;
        if !matches!(self.extensions, ExtensionList::Loaded(_)) {
            self.extensions = ExtensionList::Loading;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result =
                smol::unblock(|| crate::db::with_connection(crate::extensions::list_of)).await;
            this.update(cx, |this, cx| {
                if this.extensions_gen != generation {
                    return;
                }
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

    fn run_extension_action(
        &mut self,
        name: String,
        action: ExtensionAction,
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
            let result = smol::unblock(move || {
                crate::db::with_connection(|conn| {
                    crate::extensions::apply_of(conn, &target, action)
                })
            })
            .await;
            this.update_in(cx, |this, window, cx| {
                this.extension_busy = None;
                let key = match action {
                    ExtensionAction::Install => "sidebar.extensions.installed_notice",
                    ExtensionAction::Load => "sidebar.extensions.loaded_notice",
                    ExtensionAction::Update => "sidebar.extensions.updated_notice",
                };
                match result {
                    Ok(()) => window.push_notification(trf(key, &[&name]), cx),
                    Err(e) => window.push_notification(
                        Notification::error(trf(
                            "sidebar.extensions.failed",
                            &[&name, &e.to_string()],
                        )),
                        cx,
                    ),
                }
                if action != ExtensionAction::Install {
                    this.refresh_catalog(cx);
                }
                this.reload_extensions(cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn render_extensions(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let list = match &self.extensions {
            ExtensionList::NotLoaded | ExtensionList::Loading => {
                return crate::ui::empty_state(tr("sidebar.extensions.loading"), cx)
            }
            ExtensionList::Failed(e) => return crate::ui::empty_state(e.clone(), cx),
            ExtensionList::Loaded(list) => list.clone(),
        };
        let busy = self.extension_busy.clone();
        v_flex()
            .id("extension-list")
            .size_full()
            .overflow_y_scroll()
            .children(list.iter().enumerate().map(|(ix, ext)| {
                self.render_extension(ix, ext, ix + 1 == list.len(), busy.as_deref(), cx)
            }))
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
            Origin::NotInstalled => None,
        };
        let meta = [ext.version.clone(), origin]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(crate::i18n::sep());
        let (this_busy, any_busy) = (busy == Some(ext.name.as_str()), busy.is_some());
        let actions = [
            (
                ext.can_install(),
                "extension-install",
                "sidebar.extensions.install",
                ExtensionAction::Install,
            ),
            (
                ext.can_load(),
                "extension-load",
                "sidebar.extensions.load",
                ExtensionAction::Load,
            ),
            (
                ext.can_update(),
                "extension-update",
                "sidebar.extensions.update",
                ExtensionAction::Update,
            ),
        ];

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
                    .child(div().flex_1())
                    .children(actions.into_iter().filter(|(ok, ..)| *ok).map(
                        |(_, id, label, action)| {
                            let name = ext.name.clone();
                            Button::new((id, ix))
                                .outline()
                                .xsmall()
                                .label(tr(label))
                                .loading(this_busy)
                                .disabled(any_busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.run_extension_action(name.clone(), action, window, cx);
                                }))
                        },
                    )),
            )
            .when_some(ext.description.clone(), |this, desc| {
                this.child(crate::ui::muted_xs(desc, cx).line_clamp(2))
            })
            .when(!meta.is_empty(), |this| {
                this.child(
                    crate::ui::muted_xs(meta, cx)
                        .font_family(cx.theme().mono_font_family.clone())
                        .truncate(),
                )
            })
    }
}
