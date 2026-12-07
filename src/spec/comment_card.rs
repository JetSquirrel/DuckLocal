//! Floating review-comment popover card for a dashboard plot.

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::{h_flex, v_flex, ActiveTheme, IconName, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::i18n::{tr, trf};
use crate::spec::comments::{Author, Thread};
use crate::spec::view::Dashboard;
use crate::ui::muted_xs;

const CARD_WIDTH: f32 = 340.;
const THREADS_MAX_HEIGHT: f32 = 300.;

pub struct CommentCard {
    dashboard: WeakEntity<Dashboard>,
    plot: String,
    input: Entity<TextareaState>,
    replying: Option<String>,
    _subscription: Subscription,
}

impl CommentCard {
    pub fn new(
        dashboard: WeakEntity<Dashboard>,
        plot: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 8)
                .placeholder(tr("dashboard.comments.placeholder"))
        });
        let _subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if let InputEvent::PressEnter {
                secondary: true, ..
            } = event
            {
                this.post(window, cx);
            }
        });
        Self {
            dashboard,
            plot,
            input,
            replying: None,
            _subscription,
        }
    }

    pub fn focus(card: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let input = card.read(cx).input.clone();
        input.update(cx, |state, cx| state.focus(window, cx));
    }

    fn post(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        let (plot, replying) = (self.plot.clone(), self.replying.clone());
        let posted = self
            .dashboard
            .update(cx, |d, cx| {
                d.post_comment(&plot, replying.as_deref(), &text, cx)
            })
            .unwrap_or(false);
        if posted {
            self.replying = None;
            self.input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.replying = None;
        self.input.update(cx, |s, cx| s.set_value("", window, cx));
        self.dashboard.update(cx, |d, cx| d.close_comments(cx)).ok();
    }

    fn render_thread(&self, thread: &Thread, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let id = thread.id.clone();
        let resolved = thread.resolved;
        let picked = self.replying.as_deref() == Some(id.as_str());
        let comments: Vec<_> = thread
            .comments
            .iter()
            .map(|c| {
                let agent = c.author == Author::Agent;
                let agent_name = c
                    .name
                    .clone()
                    .unwrap_or_else(|| tr("dashboard.comments.agent").to_string());
                let who = if agent {
                    agent_name.clone()
                } else {
                    tr("dashboard.comments.you").to_string()
                };
                let at = c.at.get(5..16).unwrap_or(&c.at).replace('T', " ");
                v_flex()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .text_xs()
                            .child(if agent {
                                crate::ui::agent_avatar::agent_avatar(&agent_name, px(16.), cx)
                            } else {
                                crate::ui::agent_avatar::person_avatar(px(16.), cx)
                            })
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(who))
                            .child(muted_xs(at, cx)),
                    )
                    .child(div().pl(px(22.)).text_sm().child(c.text.clone()))
            })
            .collect();
        let (reply_id, resolve_id) = (id.clone(), id.clone());
        v_flex()
            .gap_2()
            .p_2()
            .rounded(theme.radius)
            .when(picked, |this| this.bg(theme.accent))
            .when(resolved, |this| this.opacity(0.55))
            .children(comments)
            .child(
                h_flex()
                    .pl_5()
                    .gap_0p5()
                    .child(div().flex_1().when(resolved, |d| {
                        d.child(muted_xs(tr("dashboard.comments.resolved"), cx))
                    }))
                    .child(
                        Button::new(SharedString::from(format!("comment-reply-{id}")))
                            .xsmall()
                            .ghost()
                            .label(tr("dashboard.comments.reply"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.replying = Some(reply_id.clone());
                                this.input.update(cx, |s, cx| s.focus(window, cx));
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("comment-resolve-{id}")))
                            .xsmall()
                            .ghost()
                            .when(!resolved, |this| this.icon(IconName::Check))
                            .label(tr(if resolved {
                                "dashboard.comments.reopen"
                            } else {
                                "dashboard.comments.resolve"
                            }))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let id = resolve_id.clone();
                                this.dashboard
                                    .update(cx, |d, cx| d.set_resolved(&id, !resolved, cx))
                                    .ok();
                            })),
                    ),
            )
    }
}

impl Render for CommentCard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(dashboard) = self.dashboard.upgrade() else {
            return div().into_any_element();
        };
        let (title, threads, error) = {
            let d = dashboard.read(cx);
            (
                d.plot_title(&self.plot),
                d.comments()
                    .on_plot(&self.plot)
                    .into_iter()
                    .cloned()
                    .collect::<Vec<_>>(),
                d.comments_error(),
            )
        };
        if self
            .replying
            .as_ref()
            .is_some_and(|id| !threads.iter().any(|t| &t.id == id))
        {
            self.replying = None;
        }
        let (muted, border, warning, danger) = {
            let t = cx.theme();
            (t.muted_foreground, t.border, t.warning, t.danger)
        };
        let rendered: Vec<_> = threads
            .iter()
            .map(|t| self.render_thread(t, cx).into_any_element())
            .collect();
        let replying = self.replying.clone();
        v_flex()
            .w(px(CARD_WIDTH))
            .gap_2p5()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(2.)).h_4().flex_none().rounded_full().bg(warning))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(muted)
                            .text_ellipsis()
                            .child(title),
                    ),
            )
            .when(!rendered.is_empty(), |this| {
                this.child(
                    div()
                        .id("comment-threads")
                        .max_h(px(THREADS_MAX_HEIGHT))
                        .overflow_y_scroll()
                        .mx_neg_2()
                        .child(v_flex().gap_1().children(rendered)),
                )
                .child(div().h(px(1.)).bg(border))
            })
            .when_some(error, |this, err| {
                this.child(div().text_xs().text_color(danger).child(err))
            })
            .when_some(replying.clone(), |this, id| {
                this.child(
                    h_flex()
                        .gap_1()
                        .text_xs()
                        .text_color(muted)
                        .child(trf("dashboard.comments.replying", &[&id]))
                        .child(
                            Button::new("comment-reply-cancel")
                                .xsmall()
                                .ghost()
                                .icon(IconName::Close)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.replying = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(Textarea::new(&self.input).small())
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .justify_end()
                    .child(
                        Button::new("comment-cancel")
                            .small()
                            .ghost()
                            .label(tr("dashboard.comments.cancel"))
                            .on_click(cx.listener(|this, _, w, cx| this.close(w, cx))),
                    )
                    .child(
                        Button::new("comment-post")
                            .small()
                            .primary()
                            .label(tr(if replying.is_some() {
                                "dashboard.comments.reply"
                            } else {
                                "dashboard.comments.send"
                            }))
                            .tooltip(tr("dashboard.comments.shortcut"))
                            .on_click(cx.listener(|this, _, w, cx| this.post(w, cx))),
                    ),
            )
            .into_any_element()
    }
}
