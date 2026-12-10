//! A folder's semantic model, compiled to SQL.
//!
//! An Apache Ossie model (`model.ossie.yaml`) says once what a metric means;
//! a request names metrics and the fields to break them down by, and this
//! writes the one SELECT that answers it. Asking by name keeps an agent's
//! answers to the model's definitions instead of to SQL it improvises.
//!
//! The compiler is DuckLocal's own, built on DuckDB's parser (`ast`): it
//! reads every expression as DuckDB will, has DuckDB write the SQL back, and
//! never needs data to do it. A request the model cannot answer exactly is
//! refused with a stable `kind` (`metric_fanout`, `metric_multi_grain`, ...),
//! not answered approximately. The `ducklocal metrics` command that asks is
//! in `crate::workspace::metrics_cli`.

pub(crate) mod ast;
pub(crate) mod browse;
pub(crate) mod compile;
pub(crate) mod model;
pub(crate) mod session;

use std::path::Path;

use serde_json::{json, Value};

use compile::Request;

/// Why a model or request cannot be compiled.
#[derive(Debug, Clone)]
pub(crate) struct Refusal {
    pub kind: &'static str,
    pub message: String,
    pub hint: Option<String>,
}

impl Refusal {
    pub(crate) fn new(kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            hint: None,
        }
    }

    pub(crate) fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// The same refusal, said in a wider context.
    pub(crate) fn reworded(&self, message: String) -> Self {
        Self {
            kind: self.kind,
            message,
            hint: self.hint.clone(),
        }
    }

    fn report(&self) -> Value {
        let mut out = json!({"kind": self.kind, "message": self.message});
        if let Some(hint) = &self.hint {
            out["hint"] = json!(hint);
        }
        out
    }
}

pub(crate) fn model_report(model: &model::Model) -> Value {
    json!({
        "path": model.path.display().to_string(),
        "name": model.name,
        "version": model.version,
        "sha256": model.sha256,
    })
}

pub(crate) fn vocabulary(model: &model::Model, sql: &ast::Sql) -> Value {
    let datasets: Vec<Value> = model
        .datasets
        .iter()
        .map(|d| {
            let fields: Vec<Value> = d
                .fields
                .iter()
                .map(|f| {
                    let mut out = json!({
                        "name": f.name,
                        "reference": format!("{}.{}", d.name, f.name),
                        "is_time": f.is_time,
                        "description": f.description,
                        "label": f.label,
                        "synonyms": model::synonyms(&f.ai_context),
                        "expression": f.expression.sql,
                        "dialect": f.expression.dialect,
                    });
                    let usable = compile::check_field(model, sql, d, f);
                    out["usable"] = json!(usable.is_ok());
                    if let Err(refusal) = usable {
                        out["problem"] = refusal.report();
                    }
                    out
                })
                .collect();
            json!({
                "name": d.name,
                "source": d.source,
                "primary_key": d.primary_key,
                "description": d.description,
                "synonyms": model::synonyms(&d.ai_context),
                "fields": fields,
            })
        })
        .collect();
    let metrics: Vec<Value> = model
        .metrics
        .iter()
        .map(|m| {
            let mut out = json!({
                "name": m.name,
                "description": m.description,
                "label": m.label,
                "synonyms": model::synonyms(&m.ai_context),
                "expression": m.expression.sql,
                "dialect": m.expression.dialect,
            });
            let request = Request {
                metrics: vec![m.name.clone()],
                ..Default::default()
            };
            match compile::compile(model, sql, &request) {
                Ok(compiled) => {
                    out["queryable"] = json!(true);
                    out["base"] = json!(compiled.base);
                }
                Err(refusal) => {
                    out["queryable"] = json!(false);
                    out["problem"] = refusal.report();
                }
            }
            out
        })
        .collect();
    let relationships: Vec<Value> = model
        .relationships
        .iter()
        .map(|r| {
            json!({
                "name": r.name,
                "from": r.from,
                "to": r.to,
                "from_columns": r.from_columns,
                "to_columns": r.to_columns,
                "cardinality": if r.many_to_one { "many_to_one" } else { "unknown" },
            })
        })
        .collect();
    let mut model_out = model_report(model);
    model_out["description"] = json!(model.description);
    model_out["ai_context"] = json!(model.ai_context);
    json!({
        "model": model_out,
        "metrics": metrics,
        "datasets": datasets,
        "relationships": relationships,
        "time_grains": compile::GRAINS,
        "dialects": model::DIALECTS,
    })
}

/// `sql` with the source and view blocks of the dashboard at `file` in front
/// of it, as the dashboard's own queries get them. The problem is said as
/// text: the window shows it.
pub(crate) fn expand_views(sql: &str, file: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let parsed = crate::workspace::spec::model::parse(&text)
        .map_err(|e| format!("{}:{}: {}", file.display(), e.line, e.message))?;
    let spec = crate::workspace::spec::model::validate(&parsed).map_err(|diagnostics| {
        diagnostics
            .first()
            .map(|d| format!("{}:{}: {}", file.display(), d.line, d.message))
            .unwrap_or_else(|| format!("{} is not a valid dashboard", file.display()))
    })?;
    if let Some((view, message)) = crate::workspace::spec::source::unsound_view(&spec.views) {
        return Err(format!(
            "{}: view {:?}: {message}",
            file.display(),
            view.name
        ));
    }
    let base = crate::workspace::spec::source::base_of(file);
    Ok(crate::workspace::spec::source::expand(
        sql,
        &spec.sources,
        &spec.views,
        &base,
    ))
}

#[cfg(test)]
mod tests;
