//! Distinct 8-hue series palette and dashboard surface/status colors.

use gpui_kit::component::ActiveTheme;
use gpui_kit::{rgb, App, Hsla};

pub const SLOTS: usize = 8;

const LIGHT: [u32; SLOTS] = [
    0x2a78d6, 0xeb6834, 0x1baf7a, 0xeda100, 0xe87ba4, 0x008300, 0x6250d6, 0xe34948,
];
const DARK: [u32; SLOTS] = [
    0x3987e5, 0xd95926, 0x199e70, 0xc98500, 0xd55181, 0x008300, 0x9085e9, 0xe66767,
];

fn slots(dark: bool) -> [u32; SLOTS] {
    if dark {
        DARK
    } else {
        LIGHT
    }
}

fn mode_hex(light: u32, dark: u32, cx: &App) -> Hsla {
    rgb(if cx.theme().mode.is_dark() {
        dark
    } else {
        light
    })
    .into()
}

pub fn series(cx: &App) -> [Hsla; SLOTS] {
    slots(cx.theme().mode.is_dark()).map(|hex| rgb(hex).into())
}

pub fn color(slot: usize, cx: &App) -> Hsla {
    series(cx)[slot % SLOTS]
}

pub(crate) fn theme_hexes(dark: bool) -> [String; 5] {
    let hexes = slots(dark);
    std::array::from_fn(|i| format!("#{:06x}", hexes[i]))
}

/// Top rule and value ink colors for a KPI card tone (`None` if unknown).
pub fn tone(name: &str, cx: &App) -> Option<(Hsla, Hsla)> {
    let dark = cx.theme().mode.is_dark();
    let (rule, ink) = match name {
        "accent" => {
            let c = if dark { DARK[0] } else { LIGHT[0] };
            (c, c)
        }
        "good" => (0x0ca30c, if dark { 0x0ca30c } else { 0x006300 }),
        "warning" => (0xfab219, if dark { 0xfab219 } else { 0xb45309 }),
        "critical" => (0xd03b3b, if dark { 0xe66767 } else { 0xd03b3b }),
        _ => return None,
    };
    Some((rgb(rule).into(), rgb(ink).into()))
}

pub fn page(cx: &App) -> Hsla {
    if cx.theme().mode.is_dark() {
        cx.theme().background
    } else {
        rgb(0xf7f7f5).into()
    }
}

pub fn presence(cx: &App) -> Hsla {
    mode_hex(0x6d3df5, 0x9b7bff, cx)
}

pub fn panel(cx: &App) -> Hsla {
    mode_hex(0xffffff, 0x1c1c1b, cx)
}
