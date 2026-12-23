//! DuckLocal's look on top of the component library's stock themes.
//!
//! The stock light theme highlights SQL in saturated Xcode-classic blue and
//! green against an otherwise grey interface, and leaves the app without an
//! accent of its own. Rather than copy the stock themes whole, this takes the
//! registered defaults and merges a few overrides into them, so every key
//! not named here keeps tracking the library:
//!
//! - syntax colours after One Light / One Dark, softer than the stock ones;
//! - DuckDB's yellow, used sparingly, for selections and the selected row;
//! - a lighter current-line band in the editor;
//! - distinct chart hues ([`crate::workspace::ui::palette`]) for the stock blue ramp.
//!
//! `Theme::change` reapplies whichever of the two configs is current, so
//! installing them once makes every later light/dark switch use them.
//!
//! # Corners
//!
//! Corners come from the theme, so what is drawn here matches the library's
//! own controls. Which one depends on what the thing is:
//!
//! | What | Radius |
//! |---|---|
//! | Runs to the edge of its pane: bars, banners, rows, table cells. Data: bars, heatmap cells | none |
//! | A label or chip inside something else | `radius_tokens().sm` (3px) |
//! | A control, a card, a box around content | `radius` (6px) |
//! | Floats over the window: a dialog, the guide's card | `radius_lg` (8px) |
//! | A dot, an avatar, a thin track and its fill | `rounded_full()` |
//!
//! A shape that follows another's corner from inside takes that radius less
//! the distance between them. The exported HTML pages use the same numbers.

use std::rc::Rc;

use gpui_kit::component::{Theme, ThemeConfig, ThemeMode, ThemeRegistry};
use gpui_kit::*;
use serde_json::{json, Value};

/// Replace the stock light and dark configs with DuckLocal's, and apply the
/// one for `mode`. Call once at startup, before [`crate::workspace::ui::scale::apply`].
pub fn install(mode: ThemeMode, cx: &mut App) {
    let registry = ThemeRegistry::global(cx);
    let light = customized(registry.default_light_theme(), light_overrides());
    let dark = customized(registry.default_dark_theme(), dark_overrides());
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

/// `base` with `overrides` merged in. `None` — keep the stock theme — if the
/// library's schema ever stops round-tripping the merge.
fn customized(base: &Rc<ThemeConfig>, overrides: Value) -> Option<Rc<ThemeConfig>> {
    let mut value = serde_json::to_value(base.as_ref()).ok()?;
    merge(&mut value, overrides);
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

/// Deep-merge objects; anything else in `patch` replaces what is in `target`.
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

fn light_overrides() -> Value {
    let [c1, c2, c3, c4, c5] = crate::workspace::ui::palette::theme_hexes(false);
    json!({
        "colors": {
            "chart.1": c1,
            "chart.2": c2,
            "chart.3": c3,
            "chart.4": c4,
            "chart.5": c5,
            "selection.background": "#fde68a",
            "list.active.background": "#fef3c7",
            "list.active.border": "#f59e0b",
            "table.active.background": "#fef3c7",
            "table.active.border": "#f59e0b",
        },
        "highlight": {
            "editor.foreground": "#383a42",
            "editor.active_line.background": "#fafafa",
            "editor.line_number": "#a3a3a3",
            "editor.active_line_number": "#404040",
            "syntax": syntax(SyntaxPalette {
                keyword: "#a626a4",
                string: "#50a14f",
                number: "#986801",
                function: "#4078f2",
                kind: "#c18401",
                comment: "#a0a1a7",
                plain: "#383a42",
                special: "#e45649",
            }),
        },
    })
}

fn dark_overrides() -> Value {
    let [c1, c2, c3, c4, c5] = crate::workspace::ui::palette::theme_hexes(true);
    json!({
        "colors": {
            "chart.1": c1,
            "chart.2": c2,
            "chart.3": c3,
            "chart.4": c4,
            "chart.5": c5,
            "selection.background": "#a16207",
            "list.active.background": "#78350f66",
            "list.active.border": "#d97706",
            "table.active.background": "#78350f66",
            "table.active.border": "#d97706",
        },
        "highlight": {
            "editor.foreground": "#d4d4d4",
            "editor.active_line.background": "#141414",
            "editor.line_number": "#6b6b6b",
            "editor.active_line_number": "#d4d4d4",
            "syntax": syntax(SyntaxPalette {
                keyword: "#c678dd",
                string: "#98c379",
                number: "#d19a66",
                function: "#61afef",
                kind: "#e5c07b",
                comment: "#7f848e",
                plain: "#d4d4d4",
                special: "#e06c75",
            }),
        },
    })
}

/// The handful of roles SQL actually shows, spread over the highlighter's
/// capture names.
struct SyntaxPalette {
    keyword: &'static str,
    string: &'static str,
    number: &'static str,
    function: &'static str,
    /// Types and constructors.
    kind: &'static str,
    comment: &'static str,
    /// Identifiers, operators and punctuation.
    plain: &'static str,
    /// Escapes and special variables.
    special: &'static str,
}

fn syntax(p: SyntaxPalette) -> Value {
    let color = |c: &str| json!({ "color": c });
    json!({
        "attribute": color(p.kind),
        "boolean": color(p.number),
        "comment": { "color": p.comment, "font_style": "italic" },
        "comment.doc": { "color": p.comment, "font_style": "italic" },
        "constant": color(p.number),
        "constructor": color(p.kind),
        "embedded": color(p.plain),
        "function": color(p.function),
        "keyword": color(p.keyword),
        "number": color(p.number),
        "operator": color(p.plain),
        "property": color(p.plain),
        "punctuation": color(p.plain),
        "string": color(p.string),
        "string.escape": color(p.special),
        "string.regex": color(p.string),
        "string.special": color(p.special),
        "string.special.symbol": color(p.special),
        "tag": color(p.keyword),
        "title": color(p.keyword),
        "type": color(p.kind),
        "variable": color(p.plain),
        "variable.special": color(p.special),
    })
}

#[cfg(test)]
mod tests {
    use super::merge;
    use serde_json::json;
    use std::path::{Path, PathBuf};

    #[test]
    fn merging_keeps_untouched_keys_and_replaces_named_ones() {
        let mut target = json!({ "colors": { "a": "1", "b": "2" }, "name": "x" });
        merge(&mut target, json!({ "colors": { "b": "3", "c": "4" } }));
        assert_eq!(
            target,
            json!({ "colors": { "a": "1", "b": "3", "c": "4" }, "name": "x" })
        );
    }

    /// Every corner is one of the kinds in this module's table: none is a
    /// number of its own.
    #[test]
    fn corners_come_from_the_theme() {
        fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    sources(&path, out);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    out.push(path);
                }
            }
        }
        // A corner given a number, or a size that is not the theme's.
        fn stray(line: &str) -> bool {
            let line = line.trim_start();
            if line.starts_with("//") {
                return false;
            }
            if let Some((_, css)) = line.split_once("border-radius: ") {
                return !["3px;", "6px;", "50%;"].iter().any(|r| css.starts_with(r));
            }
            [".rounded", ".corner_radii", "Corners::all"]
                .iter()
                .filter_map(|call| line.split_once(call))
                .any(|(_, rest)| {
                    let (corner, value) = rest.split_once('(').unwrap_or((rest, ""));
                    match value.strip_prefix(')') {
                        Some(_) => corner != "_full" && corner != "_none",
                        None => value.starts_with("px(") || value.starts_with("rems("),
                    }
                })
        }
        assert!(stray("div().rounded_sm()"));
        assert!(stray(".rounded_t(px(4.))"));
        assert!(stray(".panel { border-radius: 10px;"));
        assert!(!stray(".rounded(cx.theme().radius - px(1.))"));
        assert!(!stray("div().rounded_full()"));

        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        sources(&root.join("src/workspace"), &mut files);
        let own = root.join("src/workspace/ui/theme.rs");
        let mut found = Vec::new();
        for file in files.iter().filter(|file| **file != own) {
            let text = std::fs::read_to_string(file).unwrap();
            for (ix, line) in text.lines().enumerate().filter(|(_, line)| stray(line)) {
                found.push(format!("{}:{}: {}", file.display(), ix + 1, line.trim()));
            }
        }
        assert!(
            found.is_empty(),
            "take these from the theme, by the table in ui/theme.rs:\n{}",
            found.join("\n")
        );
    }
}
