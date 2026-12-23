//! What a result's columns mean in a semantic model, for the Overview: the
//! name a model gives a column, and whether a metric adds it up. And, for a
//! file no model describes yet, a first model to start from.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::compute::overview::{shape_of, Shape};
use crate::context::semantic::{ast, model};
use crate::workspace::semantic::{model_near, MODEL_FILE};

/// A result's columns read through one dataset of one model.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Meanings {
    pub model: String,
    pub path: PathBuf,
    pub metrics: usize,
    /// One per column of the result, in its order; `None` for a column the
    /// dataset does not name.
    pub columns: Vec<Option<Meaning>>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Meaning {
    /// The model's name for it, when it gives one other than the column's.
    pub label: Option<String>,
    /// A metric adds it up (`SUM(dataset.column)` and the like).
    pub measure: bool,
}

/// What the Overview can say about a result: its meanings, or, when no
/// model describes it and it reads one opened file, the offer to start one
/// beside that file.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Described {
    Model(Meanings),
    Offer { table: String, file: PathBuf },
    Nothing,
}

/// Read `columns` of the result of `sql` through the models beside `near`
/// (opened files and dashboards). `files` are the opened files, as their
/// view name and path.
pub(crate) fn describe(
    sql: &str,
    columns: &[String],
    near: &[PathBuf],
    files: &[(String, PathBuf)],
) -> Described {
    let names = identifiers(sql);
    let mut paths: Vec<PathBuf> = Vec::new();
    for path in near {
        if let Some(found) = model_near(path) {
            if !paths.contains(&found) {
                paths.push(found);
            }
        }
    }
    if !paths.is_empty() {
        if let Ok(parser) = ast::Sql::open() {
            let best = paths
                .iter()
                .filter_map(|path| model::load(path, &parser).ok())
                .filter_map(|model| read_through(&model, &names, columns))
                .max_by_key(|meanings| meanings.columns.iter().flatten().count());
            if let Some(meanings) = best {
                return Described::Model(meanings);
            }
        }
    }
    // One opened file read, with no model beside it to extend.
    let mut read = files
        .iter()
        .filter(|(view, _)| names.contains(&view.to_lowercase()));
    match (read.next(), read.next()) {
        (Some((table, file)), None) if model_near(file).is_none() => Described::Offer {
            table: table.clone(),
            file: file.clone(),
        },
        _ => Described::Nothing,
    }
}

/// `columns` through the dataset of `model` the query reads that names the
/// most of them; `None` when no dataset it reads names any.
fn read_through(
    model: &model::Model,
    names: &HashSet<String>,
    columns: &[String],
) -> Option<Meanings> {
    model
        .datasets
        .iter()
        .filter(|dataset| {
            let table = dataset
                .table
                .last()
                .map(String::as_str)
                .unwrap_or(&dataset.source);
            names.contains(&table.to_lowercase()) || names.contains(&dataset.source.to_lowercase())
        })
        .map(|dataset| {
            columns
                .iter()
                .map(|column| meaning(model, dataset, column))
                .collect::<Vec<_>>()
        })
        .filter(|meanings| meanings.iter().any(Option::is_some))
        .max_by_key(|meanings| meanings.iter().flatten().count())
        .map(|columns| Meanings {
            model: model.name.clone(),
            path: model.path.clone(),
            metrics: model.metrics.len(),
            columns,
        })
}

fn meaning(model: &model::Model, dataset: &model::Dataset, column: &str) -> Option<Meaning> {
    let field = dataset.fields.iter().find(|field| {
        field.name.eq_ignore_ascii_case(column)
            || field
                .expression
                .sql
                .as_deref()
                .is_some_and(|sql| unquoted(sql).eq_ignore_ascii_case(column))
    });
    let metric = model.metrics.iter().find(|metric| {
        metric
            .expression
            .sql
            .as_deref()
            .is_some_and(|sql| adds_up(sql, &dataset.name, column))
    });
    if field.is_none() && metric.is_none() {
        return None;
    }
    let label = field
        .and_then(|field| field.label.clone())
        .or_else(|| metric.and_then(|metric| metric.label.clone()))
        .filter(|label| !label.eq_ignore_ascii_case(column));
    Some(Meaning {
        label,
        measure: metric.is_some(),
    })
}

/// Whether `sql` is an aggregate straight over `dataset.column`.
fn adds_up(sql: &str, dataset: &str, column: &str) -> bool {
    let sql = sql.trim();
    let Some(open) = sql.find('(') else {
        return false;
    };
    let function = sql[..open].trim().to_uppercase();
    if !["SUM", "AVG", "MIN", "MAX", "MEDIAN"].contains(&function.as_str()) {
        return false;
    }
    let Some(inner) = sql[open + 1..].strip_suffix(')') else {
        return false;
    };
    let inner = unquoted(inner.trim());
    let bare = inner
        .rsplit_once('.')
        .filter(|(prefix, _)| unquoted(prefix).eq_ignore_ascii_case(dataset))
        .map_or(inner.as_str(), |(_, name)| name);
    unquoted(bare).eq_ignore_ascii_case(column)
}

fn unquoted(text: &str) -> String {
    text.trim().trim_matches('"').replace("\"\"", "\"")
}

/// The names `sql` mentions, lowercased: words, and what is in double
/// quotes whole. Enough to tell which tables a query reads, without parsing.
fn identifiers(sql: &str) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut quoted = sql.split('"');
    let mut inside = false;
    for part in quoted.by_ref() {
        if inside {
            names.insert(part.to_lowercase());
        } else {
            for word in part.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
                if !word.is_empty() {
                    names.insert(word.to_lowercase());
                }
            }
        }
        inside = !inside;
    }
    names
}

/// A first model for the opened file read as `table`, with `columns` as
/// name and type: every column not a number is a field to group by, a
/// date or time one marked so; every number gets a metric that adds it
/// up. It has no labels or descriptions: those are the person's to write.
pub(crate) fn starter(table: &str, columns: &[(String, String)]) -> String {
    let dataset = identifier(table);
    let quoted = |column: &str| {
        if identifier(column) == column {
            column.to_string()
        } else {
            format!("\"{}\"", column.replace('"', "\"\""))
        }
    };
    let mut fields = String::new();
    let mut metrics = String::new();
    let mut taken = HashSet::new();
    for (column, data_type) in columns {
        let mut name = identifier(column);
        while !taken.insert(name.clone()) {
            name.push('_');
        }
        let expression = yaml_text(&quoted(column));
        match shape_of(data_type) {
            Shape::Numeric => metrics.push_str(&format!(
                "- name: total_{name}\n  expression: {{dialects: [{{dialect: ANSI_SQL, expression: {}}}]}}\n",
                yaml_text(&format!("SUM({dataset}.{})", quoted(column)))
            )),
            shape => fields.push_str(&format!(
                "  - name: {name}\n    expression: {{dialects: [{{dialect: ANSI_SQL, expression: {expression}}}]}}\n    dimension: {{is_time: {}}}\n",
                shape == Shape::Temporal
            )),
        }
    }
    format!(
        "version: 0.2.0.dev0\nname: {dataset}\ndatasets:\n- name: {dataset}\n  source: {}\n  fields:\n{}metrics:\n{}",
        yaml_text(table),
        if fields.is_empty() { "  []\n".to_string() } else { fields },
        if metrics.is_empty() { "[]\n".to_string() } else { metrics },
    )
}

/// Where the first model for `file` is written.
pub(crate) fn starter_path(file: &Path) -> Option<PathBuf> {
    Some(file.parent()?.join(MODEL_FILE))
}

/// `text` as a name a model accepts: lower case, letters, digits and `_`.
fn identifier(text: &str) -> String {
    let mut out: String = text
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

fn is_yaml_keyword(text: &str) -> bool {
    matches!(
        text.to_ascii_lowercase().as_str(),
        "true" | "false" | "yes" | "no" | "on" | "off" | "y" | "n" | "null" | "~"
    )
}

fn looks_numeric(text: &str) -> bool {
    let clean: String = text.chars().filter(|&c| c != '_').collect();
    !clean.is_empty()
        && clean.bytes().any(|b| b.is_ascii_digit())
        && (clean.parse::<i64>().is_ok() || clean.parse::<f64>().is_ok())
}

/// `text` as a YAML scalar: quoted when it holds anything YAML reads.
fn yaml_text(text: &str) -> String {
    if !text.is_empty()
        && !text.starts_with(' ')
        && !text.ends_with(' ')
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_.() ".contains(c))
        && !is_yaml_keyword(text)
        && !looks_numeric(text)
    {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', "''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODEL: &str = r#"
version: 0.2.0.dev0
name: search_console
datasets:
- name: queries
  source: Queries
  fields:
  - name: query
    label: 搜索词
    expression: {dialects: [{dialect: ANSI_SQL, expression: '"Top queries"'}]}
    dimension: {is_time: false}
metrics:
- name: clicks
  label: 点击
  expression: {dialects: [{dialect: ANSI_SQL, expression: SUM(queries.Clicks)}]}
- name: query_count
  expression: {dialects: [{dialect: ANSI_SQL, expression: COUNT(queries.query)}]}
"#;

    #[test]
    fn a_column_takes_its_fields_label_and_a_summed_one_is_a_measure() {
        let parser = ast::Sql::open().unwrap();
        let model = model::from_str(MODEL, &parser).unwrap();
        let columns = ["Top queries", "Clicks", "Position"].map(String::from);
        let names = identifiers("SELECT * FROM Queries LIMIT 100");
        let meanings = read_through(&model, &names, &columns).unwrap();
        assert_eq!(meanings.model, "search_console");
        assert_eq!(meanings.metrics, 2);
        assert_eq!(
            meanings.columns,
            [
                Some(Meaning {
                    label: Some("搜索词".into()),
                    measure: false
                }),
                Some(Meaning {
                    label: Some("点击".into()),
                    measure: true
                }),
                None,
            ]
        );
        // A query that reads another table is not read through it.
        assert!(read_through(&model, &identifiers("SELECT * FROM orders"), &columns).is_none());
    }

    #[test]
    fn a_file_with_no_model_is_offered_one_that_loads() {
        let dir = std::env::temp_dir().join(format!("ducklocal-starter-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Queries.csv");
        let files = [("Queries".to_string(), file.clone())];
        assert_eq!(
            describe(
                "SELECT * FROM Queries",
                &[],
                std::slice::from_ref(&file),
                &files
            ),
            Described::Offer {
                table: "Queries".into(),
                file: file.clone()
            }
        );

        let columns = [
            ("Top queries", "VARCHAR"),
            ("Clicks", "BIGINT"),
            ("Date", "DATE"),
            ("CTR", "VARCHAR"),
        ]
        .map(|(n, t)| (n.to_string(), t.to_string()));
        let text = starter("Queries", &columns);
        let path = starter_path(&file).unwrap();
        std::fs::write(&path, &text).unwrap();
        let parser = ast::Sql::open().unwrap();
        let model = model::load(&path, &parser).unwrap_or_else(|e| panic!("{}\n{text}", e.message));
        assert_eq!(model.datasets[0].fields.len(), 3, "{text}");
        assert!(model.datasets[0].fields[1].is_time, "{text}");
        assert_eq!(model.metrics.len(), 1);

        // Written, it describes the file it was made for.
        let names: Vec<String> = columns.iter().map(|(n, _)| n.clone()).collect();
        let Described::Model(meanings) = describe("SELECT * FROM Queries", &names, &[file], &files)
        else {
            panic!("the new model is found");
        };
        assert!(meanings.columns[1].as_ref().unwrap().measure);
        assert!(!meanings.columns[0].as_ref().unwrap().measure);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn yaml_text_quotes_ambiguous_scalars() {
        assert_eq!(yaml_text(""), "''");
        assert_eq!(yaml_text("trailing "), "'trailing '");
        assert_eq!(yaml_text(" leading"), "' leading'");
        assert_eq!(yaml_text("123"), "'123'");
        assert_eq!(yaml_text("1.5"), "'1.5'");
        assert_eq!(yaml_text("true"), "'true'");
        assert_eq!(yaml_text("NULL"), "'NULL'");
        assert_eq!(yaml_text("yes"), "'yes'");
        assert_eq!(yaml_text("Top queries"), "Top queries");
    }
}
