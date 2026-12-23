//! Proposal review and diff UI for the dashboard view.

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme, Disableable, Sizable, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::i18n::{tr, trf};
use crate::workspace::spec::proposal::{self, ApplyError, Change, DiffLine, Proposal, Verdict};
use crate::workspace::spec::watch::FileStamp;

use super::Dashboard;

/// What the review view shows.
pub(super) struct Review {
    pub(super) id: String,
    pub(super) diff: Vec<DiffLine>,
    /// `None` while the checks run. Run by the window on what it will apply,
    /// not taken from the proposal.
    pub(super) verdict: Option<Verdict>,
    /// Why the last Apply or Reject did not go through.
    pub(super) notice: Option<String>,
}

impl Dashboard {
    /// Read the proposal beside the spec. Only a pending one concerns the
    /// window; closing the review when the one on screen has gone is what
    /// stops a click landing on something the person was not looking at.
    pub(super) fn load_proposal(&mut self) {
        match proposal::load(&self.path) {
            Ok(found) => {
                self.proposal = found.filter(Proposal::is_pending);
                self.proposal_error = None;
            }
            Err(error) => {
                self.proposal = None;
                self.proposal_error = Some(error);
            }
        }
        self.proposal_stale = self
            .proposal
            .as_ref()
            .is_some_and(|proposal| proposal.is_stale(&self.path));
        let current = self.proposal.as_ref().map(|proposal| proposal.id.as_str());
        if self
            .review
            .as_ref()
            .is_some_and(|review| Some(review.id.as_str()) != current)
        {
            self.review = None;
        }
    }

    /// Show the proposal in place of the plots, and only now run its checks:
    /// they run the proposed SQL, which should wait for someone to ask.
    pub fn open_review(&mut self, cx: &mut Context<Self>) {
        let Some(proposal) = self.proposal.clone() else {
            return;
        };
        let current = std::fs::read_to_string(&self.path).unwrap_or_default();
        self.review = Some(Review {
            id: proposal.id.clone(),
            diff: proposal::diff(&current, &proposal.proposed),
            verdict: None,
            notice: None,
        });
        cx.notify();
        let path = self.path.clone();
        cx.spawn(async move |this, cx| {
            let id = proposal.id.clone();
            let verdict =
                crate::storage::epoch::unblock(move || proposal::check(&path, &proposal.proposed))
                    .await;
            this.update(cx, |this, cx| {
                if let Some(review) = this.review.as_mut().filter(|review| review.id == id) {
                    review.verdict = Some(verdict);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn close_review(&mut self, cx: &mut Context<Self>) {
        self.review = None;
        cx.notify();
    }

    /// Apply the proposal under review. Answers what to tell the person, or
    /// leaves the review up with the reason on it.
    pub fn apply_proposal(
        &mut self,
        despite_failed: bool,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let (id, verdict) = {
            let review = self.review.as_ref()?;
            (review.id.clone(), review.verdict.clone()?)
        };
        if self.is_dirty(cx) {
            return self.review_notice(tr("proposal.dirty").to_string(), cx);
        }
        match proposal::apply(&self.path, &id, &verdict, despite_failed) {
            Ok(applied) => {
                self.review = None;
                self.load_proposal();
                // The window's own write: follow it now, and mark the plots
                // it changed as any edit on disk would.
                self.known_stamp = FileStamp::capture(&self.path);
                self.conflict = false;
                self.read_source();
                self.external_reload = true;
                self.reload(cx);
                let backup = applied.backup.unwrap_or_default();
                Some(trf("proposal.applied", &[&backup.to_string_lossy()]))
            }
            Err(error) => {
                let notice = self.apply_error_text(error);
                self.review_notice(notice, cx)
            }
        }
    }

    /// Reject the proposal under review. The spec is not touched.
    pub fn reject_proposal(&mut self, cx: &mut Context<Self>) -> Option<String> {
        let id = self.review.as_ref()?.id.clone();
        match proposal::reject(&self.path, &id) {
            Ok(_) => {
                self.review = None;
                self.load_proposal();
                cx.notify();
                Some(tr("proposal.rejected").to_string())
            }
            Err(error) => {
                let notice = self.apply_error_text(error);
                self.review_notice(notice, cx)
            }
        }
    }

    fn apply_error_text(&self, error: ApplyError) -> String {
        match error {
            ApplyError::Replaced => tr("proposal.replaced").to_string(),
            ApplyError::Stale => tr("proposal.stale").to_string(),
            ApplyError::ChecksFailed => tr("proposal.check.failed").to_string(),
            ApplyError::Io(message) => trf("proposal.failed", &[&message]),
        }
    }

    fn review_notice(&mut self, notice: String, cx: &mut Context<Self>) -> Option<String> {
        self.load_proposal();
        if let Some(review) = self.review.as_mut() {
            review.notice = Some(notice);
            cx.notify();
            return None;
        }
        // The proposal it was about has gone: nothing left to show it on.
        cx.notify();
        Some(notice)
    }

    /// A proposal is waiting: said above whichever view is up, since it can
    /// land while the person is looking at either.
    pub(super) fn render_proposal_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.review.is_some() {
            return None;
        }
        if let Some(error) = &self.proposal_error {
            return Some(
                div()
                    .flex_none()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().danger.alpha(0.12))
                    .text_sm()
                    .child(trf("proposal.unreadable", &[error]))
                    .into_any_element(),
            );
        }
        let proposal = self.proposal.as_ref()?;
        Some(
            h_flex()
                .flex_none()
                .gap_3()
                .px_3()
                .py_2()
                .items_center()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().primary.alpha(0.08))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child(trf("proposal.banner", &[&proposal.author])),
                        )
                        .when_some(proposal.note.clone(), |this, note| {
                            this.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(note),
                            )
                        }),
                )
                .child(
                    Button::new("dashboard-proposal-review")
                        .primary()
                        .xsmall()
                        .label(tr("proposal.review"))
                        .on_click(cx.listener(|this, _, _, cx| this.open_review(cx))),
                )
                .into_any_element(),
        )
    }

    /// The proposal against the spec, what the checks say, and the decision.
    pub(super) fn render_review(&self, review: &Review, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let mut findings: Vec<(Hsla, String)> = Vec::new();
        let checked = review.verdict.as_ref();
        match checked {
            None => findings.push((muted, tr("proposal.checking").to_string())),
            Some(verdict) => {
                match &verdict.failure {
                    Some(failure) => findings.push((
                        theme.danger,
                        format!("{}: {failure}", tr("proposal.check.failed")),
                    )),
                    None => findings.push((theme.success, tr("proposal.check.passed").to_string())),
                }
                for (key, names) in [
                    ("proposal.check.unresolved", &verdict.unresolved),
                    ("proposal.check.empty", &verdict.empty),
                    ("proposal.check.truncated", &verdict.truncated),
                ] {
                    if !names.is_empty() {
                        findings.push((theme.warning, trf(key, &[&names.join(", ")])));
                    }
                }
            }
        }
        if self.proposal_stale {
            findings.push((theme.danger, tr("proposal.stale").to_string()));
        }
        if self.is_dirty(cx) {
            findings.push((theme.warning, tr("proposal.dirty").to_string()));
        }
        if let Some(notice) = &review.notice {
            findings.push((theme.danger, notice.clone()));
        }
        let theme = cx.theme();
        let (added, removed) = (theme.success.alpha(0.16), theme.danger.alpha(0.16));
        let mono = theme.mono_font_family.clone();

        let can_decide = checked.is_some() && !self.proposal_stale && !self.is_dirty(cx);
        let failed = checked.is_some_and(|verdict| !verdict.passed());
        let notify = |message: Option<String>, window: &mut Window, cx: &mut App| {
            if let Some(message) = message {
                window.push_notification(Notification::info(message), cx);
            }
        };
        let apply = if failed {
            Button::new("dashboard-proposal-apply")
                .danger()
                .label(tr("proposal.apply_anyway"))
        } else {
            Button::new("dashboard-proposal-apply")
                .primary()
                .label(tr("proposal.apply"))
        }
        .small()
        .disabled(!can_decide)
        .on_click(cx.listener(move |this, _, window, cx| {
            let message = this.apply_proposal(failed, cx);
            notify(message, window, cx);
        }));

        v_flex()
            .size_full()
            .min_h_0()
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .items_center()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(tr("proposal.title")),
                    )
                    .child(
                        Button::new("dashboard-proposal-back")
                            .ghost()
                            .small()
                            .label(tr("proposal.back"))
                            .on_click(cx.listener(|this, _, _, cx| this.close_review(cx))),
                    )
                    .child(
                        Button::new("dashboard-proposal-reject")
                            .outline()
                            .small()
                            .label(tr("proposal.reject"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let message = this.reject_proposal(cx);
                                notify(message, window, cx);
                            })),
                    )
                    .child(apply),
            )
            .child(
                v_flex()
                    .flex_none()
                    .gap_1()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(border)
                    .text_xs()
                    .when_some(
                        self.proposal.as_ref().and_then(|p| p.note.clone()),
                        |this, note| this.child(div().text_color(muted).child(note)),
                    )
                    .children(
                        findings
                            .into_iter()
                            .map(|(color, text)| div().text_color(color).child(text)),
                    ),
            )
            .child(
                v_flex()
                    .id("dashboard-proposal-diff")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .py_1()
                    .font_family(mono)
                    .text_xs()
                    .children(review.diff.iter().map(|line| {
                        let (mark, background) = match line.change {
                            Change::Same => (" ", None),
                            Change::Removed => ("-", Some(removed)),
                            Change::Added => ("+", Some(added)),
                        };
                        h_flex()
                            .flex_none()
                            .w_full()
                            .px_3()
                            .gap_2()
                            .when_some(background, |this, background| this.bg(background))
                            .child(div().flex_none().w_3().text_color(muted).child(mark))
                            .child(div().flex_1().min_w_0().child(line.text.clone()))
                    })),
            )
            .into_any_element()
    }
}
