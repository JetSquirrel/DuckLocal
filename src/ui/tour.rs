//! Guided walkthrough overlay pointing at UI targets via frame-tracked anchors.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{h_flex, v_flex, ActiveTheme, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::i18n::{tr, trf};
use crate::ui::scale::design;

const DONE_SETTING: &str = "guide_done";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    Ai,
    Open,
    Sidebar,
    Run,
    Results,
    Card,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Placement {
    Below,
    BelowEnd,
    Right,
    Above,
    Center,
}

struct Step {
    target: Option<Target>,
    placement: Placement,
    mascot: &'static str,
    title: &'static str,
    body: &'static str,
}

const fn step(
    target: Option<Target>,
    placement: Placement,
    mascot: &'static str,
    title: &'static str,
    body: &'static str,
) -> Step {
    Step {
        target,
        placement,
        mascot,
        title,
        body,
    }
}

const STEPS: [Step; 6] = [
    step(
        Some(Target::Ai),
        Placement::BelowEnd,
        "duck-point-up-right",
        "tour.ai.title",
        "tour.ai.body",
    ),
    step(
        Some(Target::Open),
        Placement::Below,
        "duck-drag-file",
        "tour.open.title",
        "tour.open.body",
    ),
    step(
        Some(Target::Sidebar),
        Placement::Right,
        "duck-point-left",
        "tour.sidebar.title",
        "tour.sidebar.body",
    ),
    step(
        Some(Target::Run),
        Placement::Below,
        "duck-point-up",
        "tour.run.title",
        "tour.run.body",
    ),
    step(
        Some(Target::Results),
        Placement::Above,
        "duck-point-down",
        "tour.results.title",
        "tour.results.body",
    ),
    step(
        None,
        Placement::Center,
        "duck-celebrate",
        "tour.done.title",
        "tour.done.body",
    ),
];

static OPEN: AtomicBool = AtomicBool::new(false);
static CHASED: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static FRESH: RefCell<HashMap<Target, Bounds<Pixels>>> = RefCell::new(HashMap::new());
    static SHOWN: RefCell<HashMap<Target, Bounds<Pixels>>> = RefCell::new(HashMap::new());
}

/// Overlay canvas recording a `relative` parent's bounds while the tour is open.
pub fn anchor(target: Target) -> impl IntoElement {
    canvas(
        move |bounds, _, _| {
            if OPEN.load(Ordering::Relaxed) {
                FRESH.with(|f| f.borrow_mut().insert(target, bounds));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

pub fn offer_at_launch() -> bool {
    let done = crate::history::get_setting(DONE_SETTING)
        .ok()
        .flatten()
        .is_some();
    !done && crate::history::recent(1).is_ok_and(|entries| entries.is_empty())
}

pub struct NeedsEditor;
impl EventEmitter<NeedsEditor> for Tour {}

struct GlobalTour(WeakEntity<Tour>);
impl Global for GlobalTour {}

pub struct Tour {
    step: Option<usize>,
}

impl Tour {
    pub fn new(cx: &mut Context<Self>) -> Self {
        cx.set_global(GlobalTour(cx.entity().downgrade()));
        Self { step: None }
    }

    pub fn start(&mut self, cx: &mut Context<Self>) {
        self.go(0, cx);
    }

    pub fn start_global(cx: &mut App) {
        if let Some(tour) = cx.try_global::<GlobalTour>().and_then(|g| g.0.upgrade()) {
            tour.update(cx, |tour, cx| tour.start(cx));
        }
    }

    fn go(&mut self, step: usize, cx: &mut Context<Self>) {
        OPEN.store(true, Ordering::Relaxed);
        self.step = Some(step);
        if matches!(STEPS[step].target, Some(Target::Run | Target::Results)) {
            cx.emit(NeedsEditor);
        }
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        OPEN.store(false, Ordering::Relaxed);
        self.step = None;
        FRESH.with(|f| f.borrow_mut().clear());
        SHOWN.with(|s| s.borrow_mut().clear());
        cx.background_spawn(async {
            if let Err(error) = crate::history::set_setting(DONE_SETTING, "1") {
                tracing::warn!("Could not note the guide as seen: {error}");
            }
        })
        .detach();
        cx.notify();
    }

    fn render_card(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let step = &STEPS[index];
        let last = index + 1 == STEPS.len();
        let suffix = if cx.theme().mode.is_dark() {
            "-dark"
        } else {
            ""
        };
        let mascot = format!("mascot/{}{suffix}.png", step.mascot);
        let body = match step.target {
            Some(Target::Run) => trf(step.body, &[RUN_KEYS]),
            None => trf(step.body, &[tr(AGAIN_HINT)]),
            Some(_) => tr(step.body).to_string(),
        };
        let nav_btn =
            |id: &'static str, label: &'static str, next: Option<usize>, cx: &mut Context<Self>| {
                Button::new(id)
                    .small()
                    .label(tr(label))
                    .on_click(cx.listener(move |this, _, _, cx| match next {
                        Some(i) => this.go(i, cx),
                        None => this.close(cx),
                    }))
            };
        v_flex()
            .id("tour-card")
            .relative()
            .w(design(CARD_WIDTH))
            .p_4()
            .gap_3()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .shadow_lg()
            .occlude()
            .child(anchor(Target::Card))
            .child(
                h_flex().justify_center().child(
                    img(SharedString::from(mascot))
                        .h(design(MASCOT_HEIGHT))
                        .object_fit(ObjectFit::Contain),
                ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tr(step.title)),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(body),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(crate::ui::muted_xs(
                        trf(
                            "tour.step",
                            &[&(index + 1).to_string(), &STEPS.len().to_string()],
                        ),
                        cx,
                    ))
                    .child(div().flex_1())
                    .when(!last, |this| {
                        this.child(nav_btn("tour-skip", "tour.skip", None, cx).ghost())
                    })
                    .when(index > 0, |this| {
                        this.child(nav_btn("tour-back", "tour.back", Some(index - 1), cx).outline())
                    })
                    .child(
                        nav_btn(
                            "tour-next",
                            if last { "tour.finish" } else { "tour.next" },
                            (!last).then_some(index + 1),
                            cx,
                        )
                        .primary(),
                    ),
            )
    }
}

const CARD_WIDTH: f32 = 340.;
const MASCOT_HEIGHT: f32 = 120.;
const GAP: f32 = 36.;
const RUN_KEYS: &str = if cfg!(target_os = "macos") {
    "⌘↵"
} else {
    "Ctrl+Enter"
};
const AGAIN_HINT: &str = if cfg!(target_os = "macos") {
    "tour.again.menu"
} else {
    "tour.again.status_bar"
};

impl Render for Tour {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(index) = self.step else {
            return div().into_any_element();
        };
        let shown = FRESH.with(|f| std::mem::take(&mut *f.borrow_mut()));
        SHOWN.with(|s| *s.borrow_mut() = shown.clone());

        let step = &STEPS[index];
        let target = step.target.and_then(|t| shown.get(&t).copied());
        let card = shown.get(&Target::Card).copied();
        let viewport = window.viewport_size();
        let gap = design(GAP);

        let (anchor_corner, position) = match (target, step.placement) {
            (Some(t), Placement::Below) => (Anchor::TopLeft, point(t.left(), t.bottom() + gap)),
            (Some(t), Placement::BelowEnd) => (
                Anchor::TopRight,
                point(t.right() + px(8.), t.bottom() + gap),
            ),
            (Some(t), Placement::Right) => (
                Anchor::TopLeft,
                point(t.right() + gap, t.top() + design(72.)),
            ),
            (Some(t), Placement::Above) => (
                Anchor::BottomLeft,
                point(t.left() + design(48.), t.top() - gap),
            ),
            _ => (
                Anchor::TopCenter,
                point(viewport.width / 2., viewport.height * 0.22),
            ),
        };
        let arrow = target
            .zip(card)
            .and_then(|(t, c)| arrow_ends(step.placement, t, c, gap));
        let accent = cx.theme().primary;

        deferred(
            div()
                .absolute()
                .inset_0()
                .child(
                    canvas(
                        |_, _, _| {},
                        move |_, _, window, _| {
                            if let Some(t) = target {
                                let ring = Bounds::from_corners(
                                    t.origin + point(px(3.), px(3.)),
                                    t.bottom_right() - point(px(3.), px(3.)),
                                );
                                window.paint_quad(quad(
                                    ring,
                                    px(8.),
                                    transparent_black(),
                                    px(2.),
                                    accent,
                                    BorderStyle::Solid,
                                ));
                            }
                            if let Some((from, ctrl, to)) = arrow {
                                paint_arrow(from, ctrl, to, accent, window);
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
                .child(
                    anchored()
                        .anchor(anchor_corner)
                        .position(position)
                        .snap_to_window_with_margin(Edges::all(px(12.)))
                        .child(self.render_card(index, cx)),
                )
                .child(
                    canvas(
                        |_, window, _| {
                            let moved = FRESH.with(|f| SHOWN.with(|s| *f.borrow() != *s.borrow()));
                            let again = moved && CHASED.fetch_add(1, Ordering::Relaxed) < 8;
                            if !moved {
                                CHASED.store(0, Ordering::Relaxed);
                            }
                            if again {
                                window.on_next_frame(|window, _| window.refresh());
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_0(),
                ),
        )
        .with_priority(1)
        .into_any_element()
    }
}

fn arrow_ends(
    placement: Placement,
    target: Bounds<Pixels>,
    card: Bounds<Pixels>,
    gap: Pixels,
) -> Option<(Point<Pixels>, Point<Pixels>, Point<Pixels>)> {
    let reach = gap * 0.3;
    let (from, to) = match placement {
        Placement::Below => (
            point(card.left() + px(40.), card.top() - px(4.)),
            point(
                target
                    .center()
                    .x
                    .clamp(target.left() + px(12.), target.right()),
                target.bottom() + reach,
            ),
        ),
        Placement::BelowEnd => (
            point(card.right() - px(48.), card.top() - px(4.)),
            point(
                target
                    .center()
                    .x
                    .clamp(target.left(), target.right() - px(12.)),
                target.bottom() + reach,
            ),
        ),
        Placement::Right => (
            point(card.left() - px(4.), card.top() + px(56.)),
            point(target.right() - px(10.), card.top() + px(28.)),
        ),
        Placement::Above => (
            point(card.left() + px(56.), card.bottom() + px(4.)),
            point(card.left() + px(32.), target.top() + reach),
        ),
        Placement::Center => return None,
    };
    let runs_right_way = match placement {
        Placement::Below | Placement::BelowEnd => to.y < from.y,
        Placement::Right => to.x < from.x,
        Placement::Above => to.y > from.y,
        Placement::Center => false,
    };
    if !runs_right_way {
        return None;
    }
    let mid = point((from.x + to.x) / 2., (from.y + to.y) / 2.);
    let bow = match placement {
        Placement::Right => point(px(0.), px(-14.)),
        Placement::BelowEnd => point(px(14.), px(0.)),
        _ => point(px(-14.), px(0.)),
    };
    Some((from, mid + bow, to))
}

fn paint_arrow(
    from: Point<Pixels>,
    ctrl: Point<Pixels>,
    to: Point<Pixels>,
    color: Hsla,
    window: &mut Window,
) {
    let mut shaft = PathBuilder::stroke(px(2.));
    shaft.move_to(from);
    shaft.curve_to(to, ctrl);
    if let Ok(path) = shaft.build() {
        window.paint_path(path, color);
    }
    let (dx, dy) = (f32::from(to.x - ctrl.x), f32::from(to.y - ctrl.y));
    let len = (dx * dx + dy * dy).sqrt().max(1.);
    let (ux, uy) = (dx / len, dy / len);
    let (sin, cos) = 0.5_f32.sin_cos();
    let mut head = PathBuilder::stroke(px(2.));
    for sign in [1., -1.] {
        let (rx, ry) = (-ux * cos + sign * -uy * sin, -uy * cos + sign * ux * sin);
        head.move_to(to);
        head.line_to(point(to.x + px(rx * 9.), to.y + px(ry * 9.)));
    }
    if let Ok(path) = head.build() {
        window.paint_path(path, color);
    }
}

#[cfg(test)]
mod tests {
    use super::{arrow_ends, Placement, STEPS};
    use gpui_kit::{point, px, size, Bounds, Pixels};

    fn bounds(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn an_arrow_runs_from_the_card_toward_its_target() {
        let open = bounds(60., 4., 80., 28.);
        let card = bounds(60., 68., 340., 300.);
        let (from, _, to) = arrow_ends(Placement::Below, open, card, px(36.)).unwrap();
        assert!(from.y > to.y && to.y > open.bottom());

        let sidebar = bounds(0., 40., 280., 800.);
        let card = bounds(316., 112., 340., 300.);
        let (from, _, to) = arrow_ends(Placement::Right, sidebar, card, px(36.)).unwrap();
        assert!(from.x > to.x && to.x < sidebar.right());
    }

    #[test]
    fn a_card_pushed_past_its_target_draws_no_arrow() {
        // The window's edge moved the card above the button it points up at.
        let run = bounds(600., 500., 80., 28.);
        let card = bounds(560., 100., 340., 300.);
        assert_eq!(arrow_ends(Placement::Below, run, card, px(36.)), None);
    }

    #[test]
    fn every_step_has_its_words_in_both_languages() {
        for step in &STEPS {
            for key in [step.title, step.body] {
                for lang in [crate::i18n::Language::En, crate::i18n::Language::Zh] {
                    assert_ne!(crate::i18n::trf_in(lang, key, &[]), key, "{key}");
                }
            }
        }
    }
}
