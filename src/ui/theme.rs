//! DuckLocal theme overrides merged into the stock light/dark theme configs.

use std::rc::Rc;

use gpui_kit::component::{Theme, ThemeConfig, ThemeMode, ThemeRegistry};
use gpui_kit::*;
use serde_json::{json, Value};

/// Install custom light/dark configs and apply `mode`. Call once at startup before `scale::apply`.
pub fn install(mode: ThemeMode, cx: &mut App) {
    let registry = ThemeRegistry::global(cx);
    let light = customized(registry.default_light_theme(), overrides(false));
    let dark = customized(registry.default_dark_theme(), overrides(true));
    if !cx.has_global::<Theme>() {
        Theme::change(mode, None, cx);
    }
    let theme = Theme::global_mut(cx);
    if let Some(light) = light {
        theme.light_theme = light;
    }
    if let Some(dark) = dark {
        theme.dark_theme = dark;
    }
    Theme::change(mode, None, cx);
}

fn customized(base: &Rc<ThemeConfig>, patch: Value) -> Option<Rc<ThemeConfig>> {
    let mut value = serde_json::to_value(base.as_ref()).ok()?;
    merge(&mut value, patch);
    match serde_json::from_value::<ThemeConfig>(value) {
        Ok(mut config) => {
            config.name = format!("DuckLocal {}", base.name).into();
            Some(Rc::new(config))
        }
        Err(e) => {
            tracing::warn!("Keeping the stock theme: {e}");
            None
        }
    }
}

fn merge(target: &mut Value, patch: Value) {
    match (target, patch) {
        (Value::Object(target), Value::Object(patch)) => {
            for (key, value) in patch {
                merge(target.entry(key).or_insert(Value::Null), value);
            }
        }
        (target, patch) => *target = patch,
    }
}

fn overrides(dark: bool) -> Value {
    let pick = |light: &'static str, dark_hex: &'static str| if dark { dark_hex } else { light };
    let [c1, c2, c3, c4, c5] = crate::ui::palette::theme_hexes(dark);
    let active_bg = pick("#fef3c7", "#78350f66");
    let active_border = pick("#f59e0b", "#d97706");
    let fg = pick("#383a42", "#d4d4d4");
    let comment = pick("#a0a1a7", "#7f848e");

    let mut syntax = serde_json::Map::new();
    for (color, keys) in [
        (pick("#c18401", "#e5c07b"), "attribute constructor type"),
        (pick("#986801", "#d19a66"), "boolean constant number"),
        (pick("#4078f2", "#61afef"), "function"),
        (pick("#a626a4", "#c678dd"), "keyword tag title"),
        (fg, "embedded operator property punctuation variable"),
        (pick("#50a14f", "#98c379"), "string string.regex"),
        (
            pick("#e45649", "#e06c75"),
            "string.escape string.special string.special.symbol variable.special",
        ),
    ] {
        for key in keys.split(' ') {
            syntax.insert(key.into(), json!({ "color": color }));
        }
    }
    for key in ["comment", "comment.doc"] {
        syntax.insert(
            key.into(),
            json!({ "color": comment, "font_style": "italic" }),
        );
    }

    json!({
        "colors": {
            "chart.1": c1, "chart.2": c2, "chart.3": c3, "chart.4": c4, "chart.5": c5,
            "selection.background": pick("#fde68a", "#a16207"),
            "list.active.background": active_bg,
            "list.active.border": active_border,
            "table.active.background": active_bg,
            "table.active.border": active_border,
        },
        "highlight": {
            "editor.foreground": fg,
            "editor.active_line.background": pick("#fafafa", "#141414"),
            "editor.line_number": pick("#a3a3a3", "#6b6b6b"),
            "editor.active_line_number": pick("#404040", "#d4d4d4"),
            "syntax": Value::Object(syntax),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::merge;
    use serde_json::json;

    #[test]
    fn merging_keeps_untouched_keys_and_replaces_named_ones() {
        let mut target = json!({ "colors": { "a": "1", "b": "2" }, "name": "x" });
        merge(&mut target, json!({ "colors": { "b": "3", "c": "4" } }));
        assert_eq!(
            target,
            json!({ "colors": { "a": "1", "b": "3", "c": "4" }, "name": "x" })
        );
    }
}
