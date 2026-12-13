//! The view a command line asks for: `--pick NAME=VALUE` gives a click filter
//! a value, `--set NAME=TEXT` gives a typed filter the text in its box. See
//! docs/adr/0003.
//!
//! ```text
//! ducklocal check orders.dash --pick channel=Web --pick channel=null --set period="last week"
//! ```
//!
//! What comes out is the window's own state — the picks a click makes and the
//! text a box holds — so the queries run as `filter::predicates_for` runs them
//! in the window, and a view given here is one the window could show.
//!
//! A value is text, cast by DuckDB to the column's type where it is compared.
//! `null` alone is SQL NULL; a leading `\` is dropped, so `\null` is the text
//! `null`. Values are never split on commas: a `multiple` filter takes its
//! values one `--pick` each.

use std::collections::HashMap;

use super::expression::{self, Clock};
use super::filter::Pick;
use super::model::{Filter, Spec};
use crate::workspace::cli::CliError;

/// What the command line asked for, as given: `(NAME, VALUE)` per flag, in
/// order.
#[derive(Debug, Default, Clone)]
pub(crate) struct Asked {
    pub picks: Vec<(String, String)>,
    pub sets: Vec<(String, String)>,
}

impl Asked {
    /// Take one `--pick` or `--set` argument, `NAME=VALUE`.
    pub(crate) fn take(&mut self, flag: &str, argument: &str) -> Result<(), CliError> {
        let Some((name, value)) = argument.split_once('=') else {
            let what = if flag == "--pick" { "VALUE" } else { "TEXT" };
            return Err(CliError::argument(format!(
                "{flag} {argument:?}: write it as {flag} NAME={what}"
            )));
        };
        let pair = (name.trim().to_string(), value.to_string());
        if flag == "--pick" {
            self.picks.push(pair);
        } else {
            self.sets.push(pair);
        }
        Ok(())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.picks.is_empty() && self.sets.is_empty()
    }
}

/// The view, as the window holds one: what each click filter has picked, and
/// the text each typed filter's box holds. A filter the command line did not
/// name is in neither, so it reads as when the dashboard opens.
#[derive(Debug, Default)]
pub(crate) struct Chosen {
    pub picks: HashMap<String, Pick>,
    pub typed: HashMap<String, String>,
}

/// Read `asked` against `spec`, refusing what the window could not show: a
/// filter the spec lacks, the other kind's flag, several values for a filter
/// that takes one, two texts for one box, or text that does not parse.
pub(crate) fn resolve(spec: &Spec, asked: &Asked, clock: &Clock) -> Result<Chosen, CliError> {
    let mut chosen = Chosen::default();
    for (name, raw) in &asked.picks {
        let filter = find(spec, "--pick", name)?;
        if filter.typed.is_some() {
            return Err(CliError::argument(format!(
                "--pick {name}: filter {name:?} is typed into a box, not picked; \
                 give it text with --set {name}=TEXT"
            )));
        }
        let pick = chosen.picks.entry(name.clone()).or_insert_with(|| Pick {
            column: filter.column.clone(),
            values: Vec::new(),
        });
        if !pick.values.is_empty() && !filter.multiple {
            return Err(CliError::argument(format!(
                "--pick {name} is given more than once, but filter {name:?} picks one value; \
                 only a filter with multiple = true takes several"
            )));
        }
        let value = pick_value(raw);
        // A value given twice is picked once, as a second click on a
        // `multiple` filter would take it out rather than add it again.
        if !pick.values.contains(&value) {
            pick.values.push(value);
        }
    }
    for (name, text) in &asked.sets {
        let filter = find(spec, "--set", name)?;
        let Some(typed) = &filter.typed else {
            return Err(CliError::argument(format!(
                "--set {name}: filter {name:?} is picked on plot {:?}, not typed; \
                 give it a value with --pick {name}=VALUE",
                filter.plot
            )));
        };
        if chosen.typed.contains_key(name) {
            return Err(CliError::argument(format!(
                "--set {name} is given more than once; a filter's box holds one text"
            )));
        }
        // The window's own test of what is typed: the message is the one it
        // shows under the box.
        expression::predicate(typed.kind, &filter.column_sql(), text, clock)
            .map_err(|message| CliError::argument(format!("--set {name}: {message}")))?;
        chosen.typed.insert(name.clone(), text.clone());
    }
    Ok(chosen)
}

fn find<'a>(spec: &'a Spec, flag: &str, name: &str) -> Result<&'a Filter, CliError> {
    spec.filters
        .iter()
        .find(|filter| filter.name == name)
        .ok_or_else(|| {
            let names: Vec<&str> = spec.filters.iter().map(|f| f.name.as_str()).collect();
            let known = if names.is_empty() {
                "the spec has no filter blocks".to_string()
            } else {
                format!("its filters are {}", names.join(", "))
            };
            CliError::argument(format!(
                "{flag} {name}: the spec has no filter named {name:?}{}; {known}",
                super::model::did_you_mean(name, names.iter().copied())
            ))
        })
}

/// A `--pick` value as text: `null` alone is SQL NULL, and a leading `\` is
/// dropped so that `\null` is the text `null`.
fn pick_value(raw: &str) -> Option<String> {
    match raw {
        "null" => None,
        _ => Some(raw.strip_prefix('\\').unwrap_or(raw).to_string()),
    }
}

/// What each filter given on the command line ran with, for `--summary`:
/// a click filter's values (`null` for NULL), a typed filter's text.
pub(crate) fn summary(asked: &Asked, chosen: &Chosen) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    for (name, _) in &asked.picks {
        if let Some(pick) = chosen.picks.get(name) {
            out.insert(name.clone(), serde_json::json!(pick.values));
        }
    }
    for (name, _) in &asked.sets {
        if let Some(text) = chosen.typed.get(name) {
            out.insert(name.clone(), serde_json::json!(text));
        }
    }
    serde_json::Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPEC: &str = r#"
query "by_channel" { sql = "SELECT channel, sum(n) AS n FROM t WHERE $period GROUP BY 1" }
query "rows" { sql = "SELECT day, channel, n FROM t WHERE $channel AND $one" }
plot "channels" { type = "bar" query = query.by_channel x = channel y = n }
plot "list" { type = "table" query = query.rows }
filter "channel" {
  plot     = plot.channels
  multiple = true
}
filter "one" {
  plot   = plot.list
  column = day
}
filter "period" {
  type    = "time"
  column  = day
  default = "last 30 days"
}
"#;

    fn spec() -> Spec {
        super::super::model::validate(&super::super::model::parse(SPEC).unwrap()).unwrap()
    }

    fn asked(picks: &[(&str, &str)], sets: &[(&str, &str)]) -> Asked {
        let pairs = |given: &[(&str, &str)]| {
            given
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect()
        };
        Asked {
            picks: pairs(picks),
            sets: pairs(sets),
        }
    }

    fn refused(picks: &[(&str, &str)], sets: &[(&str, &str)]) -> String {
        let error = resolve(&spec(), &asked(picks, sets), &Clock::now(None))
            .expect_err("the view should be refused");
        assert_eq!((error.kind, error.code), ("argument", 2));
        error.message
    }

    #[test]
    fn a_flag_splits_at_its_first_equals_sign_only() {
        let mut asked = Asked::default();
        asked.take("--pick", "note=a=b, c").unwrap();
        asked.take("--set", "period=").unwrap();
        assert_eq!(asked.picks, [("note".to_string(), "a=b, c".to_string())]);
        assert_eq!(asked.sets, [("period".to_string(), String::new())]);
        let error = asked.take("--pick", "channel").unwrap_err();
        assert!(
            error.message.contains("--pick NAME=VALUE"),
            "{}",
            error.message
        );
    }

    #[test]
    fn null_is_sql_null_and_a_backslash_makes_it_text() {
        assert_eq!(pick_value("null"), None);
        assert_eq!(pick_value("\\null").as_deref(), Some("null"));
        assert_eq!(pick_value("\\\\x").as_deref(), Some("\\x"));
        assert_eq!(pick_value("").as_deref(), Some(""));
        assert_eq!(pick_value("NULL").as_deref(), Some("NULL"));
    }

    #[test]
    fn picks_and_texts_become_the_windows_state() {
        let chosen = resolve(
            &spec(),
            &asked(
                &[("channel", "Web"), ("channel", "null"), ("channel", "Web")],
                &[("period", "")],
            ),
            &Clock::now(None),
        )
        .unwrap();
        let pick = &chosen.picks["channel"];
        assert_eq!(pick.column, "channel");
        assert_eq!(pick.values, [Some("Web".to_string()), None]);
        // Blank text replaces the default: the box emptied, `TRUE`.
        assert_eq!(chosen.typed["period"], "");
        assert!(!chosen.picks.contains_key("one"));
    }

    #[test]
    fn what_the_window_could_not_show_is_refused() {
        let message = refused(&[("chanel", "Web")], &[]);
        assert!(
            message.contains("no filter named \"chanel\"")
                && message.contains("did you mean \"channel\"")
                && message.contains("its filters are channel, one, period"),
            "{message}"
        );
        let message = refused(&[("period", "2026")], &[]);
        assert!(message.contains("--set period=TEXT"), "{message}");
        let message = refused(&[], &[("channel", "Web")]);
        assert!(message.contains("--pick channel=VALUE"), "{message}");
        let message = refused(&[("one", "2026-01-01"), ("one", "2026-01-02")], &[]);
        assert!(message.contains("multiple = true"), "{message}");
        let message = refused(&[], &[("period", "2026"), ("period", "2025")]);
        assert!(message.contains("holds one text"), "{message}");
        let message = refused(&[], &[("period", "last fortnight")]);
        assert!(message.starts_with("--set period: "), "{message}");
    }
}
