//! Interface size: scales text, icons, and controls from one rem base.

use std::sync::RwLock;

use gpui_kit::component::Theme;
use gpui_kit::*;

/// Scale a pixel length designed at `UiSize::Default` to the current size.
pub fn design(pixels: f32) -> Pixels {
    px(pixels * current().spec().1 / UiSize::Default.spec().1)
}

/// Control size for fixed-height components (e.g. segmented pills) that step up at large sizes.
pub fn compact_control() -> gpui_kit::component::Size {
    match current() {
        UiSize::Small | UiSize::Default => gpui_kit::component::Size::XSmall,
        UiSize::Large | UiSize::ExtraLarge => gpui_kit::component::Size::Small,
    }
}

const SETTING: &str = "ui_size";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiSize {
    Small,
    Default,
    Large,
    ExtraLarge,
}

impl UiSize {
    pub const ALL: [UiSize; 4] = [
        UiSize::Small,
        UiSize::Default,
        UiSize::Large,
        UiSize::ExtraLarge,
    ];

    fn spec(self) -> (&'static str, f32, &'static str) {
        match self {
            UiSize::Small => ("small", 13., "ui_size.small"),
            UiSize::Default => ("default", 14., "ui_size.default"),
            UiSize::Large => ("large", 16., "ui_size.large"),
            UiSize::ExtraLarge => ("xlarge", 18., "ui_size.xlarge"),
        }
    }

    fn code(self) -> &'static str {
        self.spec().0
    }

    fn from_code(code: &str) -> UiSize {
        UiSize::ALL
            .into_iter()
            .find(|size| size.code() == code)
            .unwrap_or(UiSize::Default)
    }

    fn font_size(self) -> Pixels {
        px(self.spec().1)
    }

    fn mono_font_size(self) -> Pixels {
        self.font_size() - px(1.)
    }

    pub fn label_key(self) -> &'static str {
        self.spec().2
    }

    fn step(self, delta: isize) -> UiSize {
        let ix = UiSize::ALL.iter().position(|s| *s == self).unwrap_or(1) as isize;
        UiSize::ALL[(ix + delta).clamp(0, UiSize::ALL.len() as isize - 1) as usize]
    }

    pub fn larger(self) -> UiSize {
        self.step(1)
    }

    pub fn smaller(self) -> UiSize {
        self.step(-1)
    }
}

static CURRENT: RwLock<UiSize> = RwLock::new(UiSize::Default);

pub fn current() -> UiSize {
    *CURRENT.read().unwrap_or_else(|e| e.into_inner())
}

pub fn load() {
    if let Ok(Some(code)) = crate::workspace::history::get_setting(SETTING) {
        *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = UiSize::from_code(&code);
    }
}

/// Apply the current size to the theme. Call at startup and after `Theme::change`.
pub fn apply(cx: &mut App) {
    let size = current();
    let theme = Theme::global_mut(cx);
    theme.font_size = size.font_size();
    theme.mono_font_size = size.mono_font_size();
    Theme::sync_base(cx);
}

pub fn set(size: UiSize, cx: &mut App) {
    if size == current() {
        return;
    }
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = size;
    if let Err(e) = crate::workspace::history::set_setting(SETTING, size.code()) {
        tracing::warn!("Failed to persist the interface size: {e}");
    }
    apply(cx);
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use super::UiSize;

    #[test]
    fn steps_stop_at_both_ends() {
        assert_eq!(UiSize::Small.smaller(), UiSize::Small);
        assert_eq!(UiSize::Small.larger(), UiSize::Default);
        assert_eq!(UiSize::Default.larger(), UiSize::Large);
        assert_eq!(UiSize::ExtraLarge.larger(), UiSize::ExtraLarge);
        assert_eq!(UiSize::ExtraLarge.smaller(), UiSize::Large);
    }

    #[test]
    fn a_stored_value_round_trips_and_an_unknown_one_is_the_default() {
        for size in UiSize::ALL {
            assert_eq!(UiSize::from_code(size.code()), size);
        }
        assert_eq!(UiSize::from_code("enormous"), UiSize::Default);
    }

    #[test]
    fn a_design_length_is_unchanged_at_the_default_size() {
        // `current()` is the default unless something set it; no test does.
        assert_eq!(f32::from(super::design(440.)), 440.);
    }

    #[test]
    fn the_default_keeps_the_long_standing_density() {
        assert_eq!(f32::from(UiSize::Default.font_size()), 14.);
        assert!(UiSize::Small.font_size() < UiSize::Default.font_size());
        assert!(UiSize::ExtraLarge.mono_font_size() < UiSize::ExtraLarge.font_size());
    }
}
