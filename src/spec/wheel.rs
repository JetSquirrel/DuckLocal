//! Wheel gesture arbitration (chaining, latching, edge-reveal) between nested table plots and the dashboard stack.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::{point, px, Bounds, Pixels, ScrollEvent, ScrollHandle, TouchPhase, Window};

const GESTURE_GAP: Duration = Duration::from_millis(150);
const EDGE: f32 = 0.5;
const REVEAL_SLACK: f32 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Stack,
    Table(usize),
}

#[derive(Clone, Copy, Debug)]
struct Latch {
    target: Target,
    at: Instant,
}

#[derive(Clone, Default)]
pub struct WheelLatch {
    latch: Rc<Cell<Option<Latch>>>,
    /// `Started` arrived with zero delta; next moving event starts a fresh gesture.
    fresh: Rc<Cell<bool>>,
    viewport: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl WheelLatch {
    fn current(&self, now: Instant) -> Option<Target> {
        self.latch
            .get()
            .filter(|l| now.saturating_duration_since(l.at) < GESTURE_GAP)
            .map(|l| l.target)
    }

    fn hold(&self, target: Target, at: Instant) {
        self.latch.set(Some(Latch { target, at }));
    }

    fn begins(&self, event: &ScrollEvent, moved: bool) -> bool {
        let started = event.touch_phase == TouchPhase::Started;
        if !moved {
            if started {
                self.fresh.set(true);
            }
            return false;
        }
        self.fresh.replace(false) || started
    }

    pub fn viewport(&self) -> Rc<Cell<Option<Bounds<Pixels>>>> {
        self.viewport.clone()
    }

    pub fn stack_scrolled(&self, event: &ScrollEvent, window: &Window) {
        let delta = event.delta.pixel_delta(window.line_height());
        let moved = delta.x != Pixels::ZERO || delta.y != Pixels::ZERO;
        self.begins(event, moved);
        if moved {
            self.hold(Target::Stack, Instant::now());
        }
    }

    /// Decide whether table `ix` keeps `event` (returns `true` to stop propagation to stack).
    pub fn table_scrolled(
        &self,
        ix: usize,
        handle: &ScrollHandle,
        table: Option<Bounds<Pixels>>,
        event: &ScrollEvent,
        window: &Window,
    ) -> bool {
        let now = Instant::now();
        let delta = event.delta.pixel_delta(window.line_height());
        let offset = handle.offset();
        let max_y: f32 = handle.max_offset().y.into();
        let before_y = (f32::from(offset.y) - f32::from(delta.y)).clamp(-max_y.max(0.0), 0.0);
        let latched = self.current(now);
        let moved = delta.x != Pixels::ZERO || delta.y != Pixels::ZERO;
        let (dx, dy) = (delta.x.into(), delta.y.into());
        let revealed = match (table, self.viewport.get()) {
            (Some(t), Some(v)) => reveals(
                (t.top().into(), t.bottom().into()),
                (v.top().into(), v.bottom().into()),
                dx,
                dy,
            ),
            _ => true,
        };
        let keeps = revealed && keeps(before_y, max_y, dx, dy);
        let started = self.begins(event, moved);
        let Some(target) = decide(latched, started, moved, keeps, ix) else {
            return latched.is_some_and(|t| t != Target::Stack);
        };
        self.hold(target, now);
        if target != Target::Table(ix) {
            handle.set_offset(point(offset.x, px(before_y)));
        }
        target != Target::Stack
    }
}

fn decide(
    latched: Option<Target>,
    started: bool,
    moved: bool,
    keeps: bool,
    ix: usize,
) -> Option<Target> {
    if !moved {
        return None;
    }
    Some(match latched {
        Some(target) if !started => target,
        _ if keeps => Target::Table(ix),
        _ => Target::Stack,
    })
}

fn keeps(before: f32, max: f32, dx: f32, dy: f32) -> bool {
    if dy.abs() < dx.abs() {
        return true;
    }
    if max <= EDGE {
        return false;
    }
    if dy < 0.0 {
        before > -max + EDGE
    } else if dy > 0.0 {
        before < -EDGE
    } else {
        false
    }
}

fn reveals(table: (f32, f32), viewport: (f32, f32), dx: f32, dy: f32) -> bool {
    if dy.abs() < dx.abs() {
        return true;
    }
    if dy < 0.0 {
        table.1 <= viewport.1 + REVEAL_SLACK
    } else if dy > 0.0 {
        table.0 >= viewport.0 - REVEAL_SLACK
    } else {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{decide, keeps, reveals, Target, WheelLatch, GESTURE_GAP};
    use gpui_kit::{ScrollEvent, TouchPhase};
    use std::time::{Duration, Instant};

    fn phase(touch_phase: TouchPhase) -> ScrollEvent {
        ScrollEvent {
            touch_phase,
            ..Default::default()
        }
    }

    const MAX: f32 = 400.0;

    #[test]
    fn a_table_keeps_the_wheel_until_its_edge() {
        // Scrolling down (negative delta) from the top, and in the middle.
        assert!(keeps(0.0, MAX, 0.0, -20.0));
        assert!(keeps(-200.0, MAX, 0.0, -20.0));
        // At the bottom, down goes to the stack; up stays.
        assert!(!keeps(-MAX, MAX, 0.0, -20.0));
        assert!(keeps(-MAX, MAX, 0.0, 20.0));
        // At the top, up goes to the stack.
        assert!(!keeps(0.0, MAX, 0.0, 20.0));
    }

    #[test]
    fn a_table_takes_the_wheel_once_it_is_on_screen_that_way() {
        let viewport = (0.0, 800.0);
        // Scrolling down onto a table whose bottom is still below the fold:
        // the dashboard keeps moving.
        assert!(!reveals((600.0, 900.0), viewport, 0.0, -20.0));
        // Its bottom is in view: the table may take it.
        assert!(reveals((480.0, 780.0), viewport, 0.0, -20.0));
        assert!(reveals((501.0, 801.0), viewport, 0.0, -20.0));
        // Scrolling up onto a table whose top is above the fold.
        assert!(!reveals((-100.0, 200.0), viewport, 0.0, 20.0));
        assert!(reveals((10.0, 310.0), viewport, 0.0, 20.0));
        // Sideways needs nothing revealed.
        assert!(reveals((600.0, 900.0), viewport, -30.0, 2.0));
    }

    #[test]
    fn a_table_that_does_not_scroll_passes_every_vertical_gesture_on() {
        assert!(!keeps(0.0, 0.0, 0.0, -20.0));
        assert!(!keeps(0.0, 0.0, 0.0, 20.0));
    }

    #[test]
    fn a_sideways_swipe_stays_with_the_table() {
        // The stack would read a sideways delta as vertical; the table's
        // columns are what a sideways swipe means.
        assert!(keeps(-MAX, MAX, 30.0, -2.0));
        assert!(keeps(0.0, 0.0, -30.0, 0.0));
    }

    #[test]
    fn rounding_at_an_edge_counts_as_the_edge() {
        assert!(!keeps(-MAX + 0.2, MAX, 0.0, -20.0));
        assert!(!keeps(-0.2, MAX, 0.0, 20.0));
    }

    #[test]
    fn fingers_landing_decide_nothing() {
        // A trackpad's first event has no movement: it must not latch the
        // gesture to the stack before the table has had a say.
        assert_eq!(decide(None, true, false, false, 3), None);
        assert_eq!(decide(Some(Target::Stack), true, false, false, 3), None);
        // The first event that moves decides.
        assert_eq!(decide(None, false, true, true, 3), Some(Target::Table(3)));
    }

    #[test]
    fn a_new_swipe_decides_afresh_while_momentum_streams() {
        // Momentum from a dashboard scroll is still arriving (the latch is
        // live), and a new swipe begins over a table that can scroll.
        assert_eq!(
            decide(Some(Target::Stack), true, true, true, 3),
            Some(Target::Table(3))
        );
        // ... and one at the table's edge goes to the stack.
        assert_eq!(
            decide(Some(Target::Table(3)), true, true, false, 3),
            Some(Target::Stack)
        );
        // Within a gesture, the latch holds either way.
        assert_eq!(
            decide(Some(Target::Stack), false, true, true, 3),
            Some(Target::Stack)
        );
        assert_eq!(
            decide(Some(Target::Table(3)), false, true, false, 3),
            Some(Target::Table(3))
        );
    }

    #[test]
    fn a_gesture_stays_with_its_target_until_it_pauses() {
        let latch = WheelLatch::default();
        let start = Instant::now();
        assert_eq!(latch.current(start), None);
        latch.hold(Target::Stack, start);
        assert_eq!(
            latch.current(start + Duration::from_millis(16)),
            Some(Target::Stack)
        );
        assert_eq!(latch.current(start + GESTURE_GAP), None);
    }

    #[test]
    fn a_still_started_makes_the_next_move_begin_a_gesture() {
        let latch = WheelLatch::default();
        // Momentum from the last swipe: moving, and begins nothing.
        assert!(!latch.begins(&phase(TouchPhase::Moved), true));
        // Fingers land with no movement (macOS's MayBegin), so the latch is
        // still live when the first move comes — which must decide afresh.
        assert!(!latch.begins(&phase(TouchPhase::Started), false));
        assert!(latch.begins(&phase(TouchPhase::Moved), true));
        // ... and only that one.
        assert!(!latch.begins(&phase(TouchPhase::Moved), true));
        // A Started that moves begins a gesture by itself.
        assert!(latch.begins(&phase(TouchPhase::Started), true));
        assert!(!latch.begins(&phase(TouchPhase::Moved), true));
    }
}
