//! `query` blocks that ask the semantic model by metric name instead of
//! holding SQL.
//!
//! ```text
//! dashboard "Orders" { model = "model.ossie.yaml" }   // optional
//!
//! query "revenue_by_channel" {
//!   metrics  = [revenue]
//!   by       = [orders.channel, "orders.day:month"]
//!   where    = "$period AND orders.amount > 0"
//!   order_by = ["revenue:desc"]
//!   limit    = 10
//! }
//! ```
//!
//! The attributes are `ducklocal metrics compile`'s flags, and the request is
//! compiled by the same compiler (`context::semantic`), so a metric means
//! what the model says it means wherever it is asked. A request the model
//! cannot answer exactly is refused with the compiler's `kind`.
//!
//! The model is the `dashboard` block's `model`, relative to the file — a
//! file, or a folder holding `model.ossie.yaml` — or else the
//! `model.ossie.yaml` in the file's folder or one above it, as the sidebar
//! finds one.
//!
//! `where` may read filters. Each `$name` is replaced by its predicate before
//! the request is compiled, so the compiler reads it as any condition: a
//! filter a metric query reads names its column by dataset —
//! `column = orders.day` — since the model names every field that way. A
//! filter with nothing picked is `TRUE`, and a condition that comes out as
//! exactly that is left out.
//!
//! The SQL that runs opens with a comment naming the request and the model,
//! with its sha256: a plot's SQL, opened in a query tab or brought into a
//! notebook as a cell, still says where it came from and which model wrote it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::context::semantic::session::{Order, Request, Session};
use crate::context::semantic::Refusal;

use super::model::{MetricRequest, Spec};

/// The model's file name, in a folder.
const MODEL_FILE: &str = "model.ossie.yaml";

/// The model a spec's metric queries ask, opened the first time one needs it.
pub(crate) struct Models {
    path: Option<PathBuf>,
    opened: Option<Result<Session, Refusal>>,
}

impl Models {
    /// The model for the spec at `file`: its `dashboard` block's `model`, or
    /// one found beside it.
    pub(crate) fn of(file: &Path, spec: &Spec) -> Self {
        let path = match &spec.model {
            Some(written) => {
                let path = super::source::resolve(written, &super::source::base_of(file));
                Some(if path.is_dir() {
                    path.join(MODEL_FILE)
                } else {
                    path
                })
            }
            None => crate::context::semantic::browse::model_near(file),
        };
        Self { path, opened: None }
    }

    fn session(&mut self) -> Result<&Session, Refusal> {
        let path = self.path.clone();
        let opened = self.opened.get_or_insert_with(|| match &path {
            Some(path) => Session::load(path),
            None => Err(Refusal::new(
                "model_not_found",
                format!("no {MODEL_FILE} beside the file or in a folder above it"),
            )
            .with_hint("Name the model: dashboard \"…\" { model = \"path/to/model.ossie.yaml\" }")),
        });
        opened.as_ref().map_err(Clone::clone)
    }
}

/// A metric request compiled: the SQL, over the model's datasets by name,
/// and the comment that says what it was asked and of which model.
pub(crate) struct Compiled {
    pub sql: String,
    pub provenance: String,
}

/// `request`, its conditions read with `predicates` standing for their
/// `$name`s, compiled against the model.
pub(crate) fn compile(
    request: &MetricRequest,
    predicates: &HashMap<String, String>,
    models: &mut Models,
) -> Result<Compiled, Refusal> {
    let filters = request
        .filters
        .iter()
        .map(|condition| super::filter::apply(condition, predicates))
        // A filter with nothing picked, alone: no condition at all.
        .filter(|condition| !condition.trim().eq_ignore_ascii_case("TRUE"))
        .collect();
    let asked = Request {
        metrics: request.metrics.clone(),
        by: request.by.clone(),
        filters,
        order_by: request
            .order_by
            .iter()
            .map(|(name, descending)| Order {
                name: name.clone(),
                descending: *descending,
            })
            .collect(),
        limit: request.limit,
    };
    let ready = models.session()?.compile(&asked, None)?;
    let provenance = ready
        .runnable
        .lines()
        .next()
        .unwrap_or_default()
        .to_string();
    Ok(Compiled {
        sql: ready.sql,
        provenance,
    })
}

/// A refusal as a line: what the compiler said, its kind, and its hint.
pub(crate) fn said(refusal: &Refusal) -> String {
    let mut line = format!("{} ({})", refusal.message, refusal.kind);
    if let Some(hint) = &refusal.hint {
        line.push_str(&format!("; {hint}"));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/cloudtrail_investigation")
    }

    fn spec(source: &str) -> Spec {
        let file = super::super::model::parse(source).unwrap();
        super::super::model::validate(&file).unwrap()
    }

    const BOARD: &str = r#"
query "by_service" {
  metrics  = [event_count, error_count]
  by       = [events.service]
  where    = "$period"
  order_by = ["event_count:desc"]
  limit    = 3
}
plot "services" { type = "table" query = query.by_service }
filter "period" {
  type   = "time"
  column = events.event_time
}
"#;

    #[test]
    fn a_metric_query_compiles_against_the_model_beside_the_file() {
        let spec = spec(BOARD);
        let file = example().join("reports/investigation.dash");
        let mut models = Models::of(&file, &spec);
        let request = spec.queries[0].metric.as_ref().unwrap();

        let open = compile(request, &HashMap::new(), &mut models).unwrap();
        assert!(!open.sql.contains("WHERE"), "{}", open.sql);
        assert!(open.sql.contains("LIMIT 3"), "{}", open.sql);
        assert!(
            open.provenance
                .starts_with("-- Metrics event_count, error_count by events.service"),
            "{}",
            open.provenance
        );
        assert!(open.provenance.contains("sha256"), "{}", open.provenance);

        let narrowed = compile(
            request,
            &HashMap::from([(
                "period".to_string(),
                "(\"events\".\"event_time\" >= '2026-01-01 00:00:00+00:00')".to_string(),
            )]),
            &mut models,
        )
        .unwrap();
        assert!(
            narrowed
                .sql
                .contains("WHERE ((events.event_time >= '2026-01-01 00:00:00+00:00'))"),
            "{}",
            narrowed.sql
        );
    }

    #[test]
    fn a_request_the_model_cannot_answer_is_refused_with_its_kind() {
        let spec = spec(&BOARD.replace("event_count, error_count", "event_cnt"));
        let mut models = Models::of(&example().join("reports/investigation.dash"), &spec);
        let refusal = compile(
            spec.queries[0].metric.as_ref().unwrap(),
            &HashMap::new(),
            &mut models,
        )
        .err()
        .unwrap();
        assert_eq!(refusal.kind, "metric_unknown_name");
        assert!(
            said(&refusal).contains("Did you mean event_count?"),
            "{}",
            said(&refusal)
        );

        // An unqualified column is not a field the model knows.
        let refusal = compile(
            spec.queries[0].metric.as_ref().unwrap(),
            &HashMap::from([("period".to_string(), "(\"event_time\" IS NULL)".to_string())]),
            &mut Models::of(&example().join("reports/investigation.dash"), &spec),
        )
        .err()
        .unwrap();
        assert_eq!(refusal.kind, "metric_unknown_name");
    }

    #[test]
    fn without_a_model_a_metric_query_says_how_to_name_one() {
        let spec = spec(BOARD);
        let dir = std::env::temp_dir().join(format!("ducklocal_nomodel_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(crate::workspace::project::MANIFEST), "{}").unwrap();
        let mut models = Models::of(&dir.join("a.dash"), &spec);
        let refusal = compile(
            spec.queries[0].metric.as_ref().unwrap(),
            &HashMap::new(),
            &mut models,
        )
        .err()
        .unwrap();
        assert_eq!(refusal.kind, "model_not_found");
        assert!(refusal.hint.unwrap().contains("model = "));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
