//! Panels that slide to their place on the grid rather than jump there.
//!
//! A drag changes where every panel stands from one frame to the next. Each
//! is drawn on its way from where it was last seen to where it now stands, so
//! the eye can follow which went where, and the one let go of settles into
//! its slot.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::super::grid::Rect;

/// Long enough to follow, short enough not to wait for.
const GLIDE: Duration = Duration::from_millis(180);

/// Where a panel is drawn: in columns across and pixels down, as a [`Rect`]
/// is, but anywhere between them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Spot {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl From<Rect> for Spot {
    fn from(rect: Rect) -> Self {
        Self {
            x: rect.x as f32,
            y: rect.y,
            w: rect.w as f32,
            h: rect.h,
        }
    }
}

struct Glide {
    from: Spot,
    to: Spot,
    start: Instant,
}

impl Glide {
    fn at(&self, now: Instant) -> Spot {
        let t = now.saturating_duration_since(self.start).as_secs_f32() / GLIDE.as_secs_f32();
        if t >= 1. {
            return self.to;
        }
        // Quick off the mark and easy to a stop, as a thing pulled into place.
        let eased = 1. - (1. - t).powi(3);
        let mix = |from: f32, to: f32| from + (to - from) * eased;
        Spot {
            x: mix(self.from.x, self.to.x),
            y: mix(self.from.y, self.to.y),
            w: mix(self.from.w, self.to.w),
            h: mix(self.from.h, self.to.h),
        }
    }
}

/// Every panel's way to its place, by its index.
#[derive(Default)]
pub(super) struct Glides {
    panels: HashMap<usize, Glide>,
    /// The panel last let go of: drawn over the others until it has settled.
    settling: Option<(usize, Instant)>,
}

impl Glides {
    /// Panel `ix` is held at `spot`: there at once, and from there once let go.
    pub fn hold(&mut self, ix: usize, spot: Spot, now: Instant) {
        self.panels.insert(
            ix,
            Glide {
                from: spot,
                to: spot,
                start: now,
            },
        );
    }

    /// Panel `ix` was let go of.
    pub fn release(&mut self, ix: usize, now: Instant) {
        self.settling = Some((ix, now));
    }

    /// The panel on its way back to the grid, if one is.
    pub fn settling(&self, now: Instant) -> Option<usize> {
        self.settling
            .filter(|(_, at)| now.saturating_duration_since(*at) < GLIDE)
            .map(|(ix, _)| ix)
    }

    /// Where to draw panel `ix`, which stands at `to`: on its way there when
    /// `moving`, there otherwise — a reload or a resized window is no drag.
    pub fn spot(&mut self, ix: usize, to: Spot, moving: bool, now: Instant) -> Spot {
        let from = match self.panels.get(&ix) {
            Some(glide) if moving && glide.to == to => return glide.at(now),
            Some(glide) if moving => glide.at(now),
            _ => to,
        };
        self.panels.insert(
            ix,
            Glide {
                from,
                to,
                start: now,
            },
        );
        from
    }

    /// A panel has yet to arrive: there is another frame to draw.
    pub fn under_way(&self, now: Instant) -> bool {
        self.settling(now).is_some()
            || self.panels.values().any(|glide| {
                glide.from != glide.to && now.saturating_duration_since(glide.start) < GLIDE
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Spot = Spot {
        x: 0.,
        y: 0.,
        w: 6.,
        h: 300.,
    };
    const B: Spot = Spot { x: 6., y: 60., ..A };

    #[test]
    fn a_panel_slides_to_a_new_place_and_stops_there() {
        let start = Instant::now();
        let mut glides = Glides::default();
        assert_eq!(glides.spot(0, A, true, start), A, "first seen in place");
        assert_eq!(glides.spot(0, B, true, start), A, "sets off from there");
        assert!(glides.under_way(start));
        let midway = glides.spot(0, B, true, start + GLIDE / 2);
        assert!(midway.x > 3. && midway.x < 6., "{midway:?}");
        // Turned back midway, it goes on from where it is.
        assert_eq!(glides.spot(0, A, true, start + GLIDE / 2), midway);
        let end = start + GLIDE * 2;
        assert_eq!(glides.spot(0, A, true, end), A);
        assert!(!glides.under_way(end));
    }

    #[test]
    fn a_panel_let_go_settles_from_the_pointer_and_a_reload_does_not_slide() {
        let start = Instant::now();
        let mut glides = Glides::default();
        glides.hold(0, B, start);
        glides.release(0, start);
        assert_eq!(glides.spot(0, A, true, start), B);
        assert_eq!(glides.settling(start), Some(0));
        assert_eq!(glides.settling(start + GLIDE), None);
        assert_eq!(glides.spot(0, B, false, start), B);
    }
}
