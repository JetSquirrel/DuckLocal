//! A model held open for the sidebar's Metrics tab, where a request is built
//! one ticked box at a time.
//!
//! The window's model list (`crate::workspace::semantic`) reads each model once to list it and compiles one
//! metric per click. The Metrics tab compiles after every change to the
//! request, so a [`Session`] keeps the parser connection and the model
//! between compiles rather than reopening both. It is `Send`, so loading
//! and compiling happen off the UI thread.

use std::path::Path;

use super::ast::Sql;
use super::model::{self, Model};
use super::{compile, Refusal};

#[cfg(test)]
pub(crate) use super::compile::GRAINS;
pub(crate) use super::compile::{Order, Request};

/// What puts the definitions a model's datasets read in front of its
/// compiled SQL, or says why it cannot.
pub(crate) type Expand<'a> = &'a dyn Fn(&str) -> Result<String, String>;

/// What can be asked of a model: every metric, and every field to break the
/// metrics down by.
#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) struct Vocabulary {
    pub name: String,
    pub description: Option<String>,
    pub metrics: Vec<MetricEntry>,
    pub datasets: Vec<DatasetEntry>,
}

#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) struct MetricEntry {
    pub name: String,
    pub label: Option<String>,
    pub description: Option<String>,
    /// Why the metric cannot be asked for at all, on its own.
    pub problem: Option<Refusal>,
}

#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) struct DatasetEntry {
    pub name: String,
    pub fields: Vec<FieldEntry>,
}

#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) struct FieldEntry {
    pub name: String,
    /// `dataset.field`, as a request names it.
    pub reference: String,
    pub label: Option<String>,
    pub description: Option<String>,
    pub is_time: bool,
    /// Why the field cannot be broken down by.
    pub problem: Option<Refusal>,
}

/// A request compiled, and the SQL that runs it in a query tab.
#[derive(Debug, Clone)]
pub(crate) struct Ready {
    /// The SELECT the compiler wrote, over the model's sources by name.
    pub sql: String,
    /// `sql` with the dashboard's source and view blocks in front of it, when
    /// the model's datasets are a dashboard's, after a comment naming the
    /// request and the model: what the query tab gets.
    pub runnable: String,
    #[cfg_attr(not(test), allow(dead_code))]
    pub columns: Vec<String>,
    /// The dataset the metrics count the rows of.
    #[cfg_attr(not(test), allow(dead_code))]
    pub base: String,
}

pub(crate) struct Session {
    sql: Sql,
    model: Model,
}

impl Session {
    /// Load the model at `path`, and say what can be asked of it.
    #[cfg(test)]
    pub(crate) fn open(path: &Path) -> Result<(Self, Vocabulary), Refusal> {
        let session = Self::load(path)?;
        let vocabulary = session.vocabulary();
        Ok((session, vocabulary))
    }

    /// Load the model at `path`, to compile requests against it.
    pub(crate) fn load(path: &Path) -> Result<Self, Refusal> {
        let sql = Sql::open().map_err(|e| Refusal::new("internal", e))?;
        let model = model::load(path, &sql)?;
        Ok(Self { sql, model })
    }

    #[cfg(test)]
    fn vocabulary(&self) -> Vocabulary {
        let (model, sql) = (&self.model, &self.sql);
        let metrics = model
            .metrics
            .iter()
            .map(|m| {
                let alone = Request {
                    metrics: vec![m.name.clone()],
                    ..Default::default()
                };
                MetricEntry {
                    name: m.name.clone(),
                    label: m.label.clone(),
                    description: m.description.clone(),
                    problem: compile::compile(model, sql, &alone).err(),
                }
            })
            .collect();
        let datasets = model
            .datasets
            .iter()
            .map(|d| DatasetEntry {
                name: d.name.clone(),
                fields: d
                    .fields
                    .iter()
                    .map(|f| FieldEntry {
                        name: f.name.clone(),
                        reference: format!("{}.{}", d.name, f.name),
                        label: f.label.clone(),
                        description: f.description.clone(),
                        is_time: f.is_time,
                        problem: compile::check_field(model, sql, d, f).err(),
                    })
                    .collect(),
            })
            .collect();
        Vocabulary {
            name: model.name.clone(),
            description: model.description.clone(),
            metrics,
            datasets,
        }
    }

    /// Compile `request`; with `views`, what puts the definitions the
    /// model's datasets read in front of the SQL (a dashboard's source and
    /// view blocks, as `metrics query --views` does).
    pub(crate) fn compile(
        &self,
        request: &Request,
        views: Option<Expand>,
    ) -> Result<Ready, Refusal> {
        let compiled = compile::compile(&self.model, &self.sql, request)?;
        let body = match views {
            Some(expand) => expand(&compiled.sql).map_err(|e| Refusal::new("views_invalid", e))?,
            None => compiled.sql.clone(),
        };
        // After the expansion, which drops a leading comment.
        let runnable = format!("{}\n{body}", self.provenance(request));
        Ok(Ready {
            sql: compiled.sql,
            runnable,
            columns: compiled.columns.into_iter().map(|c| c.name).collect(),
            base: compiled.base,
        })
    }

    /// The comment a query tab's SQL opens with: the request, and the model
    /// it was asked of, in the words of `workspace::semantic::metric_sql`'s.
    fn provenance(&self, request: &Request) -> String {
        let noun = if request.metrics.len() == 1 {
            "Metric"
        } else {
            "Metrics"
        };
        let mut line = format!("-- {noun} {}", request.metrics.join(", "));
        if !request.by.is_empty() {
            line.push_str(&format!(" by {}", request.by.join(", ")));
        }
        for filter in &request.filters {
            // One line: a newline in the condition would end the comment.
            let filter = filter.split_whitespace().collect::<Vec<_>>().join(" ");
            line.push_str(&format!(" where {filter}"));
        }
        let file = self
            .model
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        line.push_str(&format!(
            ", from model {} ({file}, sha256 {})",
            self.model.name,
            &self.model.sha256[..12.min(self.model.sha256.len())]
        ));
        line
    }
}
