//! `EXPLAIN`, `EXPLAIN ANALYZE`, and plan tree parsing.

use std::time::Instant;

use anyhow::Result;
use duckdb::types::Value;
use duckdb::Connection;

use super::format::value_to_string;
use super::{is_read_only_query, single_statement};

/// [`explain_of`] on the window's connection, with the plan's operators
/// read from `EXPLAIN (FORMAT JSON)` so the window can draw them as a tree.
pub fn explain(sql: &str) -> Result<Explained> {
    crate::compute::db::with_connection(|conn| {
        let (lines, elapsed_ms) = explain_of(conn, sql)?;
        Ok(Explained {
            lines,
            roots: plan_of(conn, sql),
            elapsed_ms,
        })
    })
}

/// A statement's plan, unrun: DuckDB's `EXPLAIN` text and the same plan as
/// operators.
#[derive(Clone, Debug)]
pub struct Explained {
    pub lines: Vec<String>,
    /// Each operator with the optimizer's row estimate and its details;
    /// `seconds` and `rows` are 0, nothing having run. Empty when DuckDB's
    /// JSON plan could not be read, and the text is shown instead.
    pub roots: Vec<PlanNode>,
    pub elapsed_ms: u128,
}

/// [`profile_of`] on the window's connection.
pub fn profile(sql: &str) -> Result<QueryProfile> {
    crate::compute::db::with_connection(|conn| profile_of(conn, sql))
}

/// `EXPLAIN <sql>` rendered as plain text lines.
pub fn explain_of(conn: &Connection, sql: &str) -> Result<(Vec<String>, u128)> {
    let started = Instant::now();
    let statement = single_statement(sql)?;
    // On its own line: a trailing `-- comment` stays a comment.
    let mut stmt = conn.prepare(&format!("EXPLAIN {statement}\n"))?;
    let mut rows = stmt.query([])?;
    let mut lines = Vec::new();
    while let Some(row) = rows.next()? {
        // EXPLAIN returns (explain_key, explain_value); the value holds the plan.
        let text: String = row
            .get::<_, Value>(1)
            .map(|v| value_to_string(&v))
            .unwrap_or_else(|_| {
                row.get::<_, Value>(0)
                    .map(|v| value_to_string(&v))
                    .unwrap_or_default()
            });
        lines.push(text);
    }
    Ok((lines, started.elapsed().as_millis()))
}

/// The operators of `sql`'s plan from `EXPLAIN (FORMAT JSON)`; empty when
/// the plan cannot be read that way.
fn plan_of(conn: &Connection, sql: &str) -> Vec<PlanNode> {
    let read = || -> Result<Vec<PlanNode>> {
        let statement = single_statement(sql)?;
        let mut stmt = conn.prepare(&format!("EXPLAIN (FORMAT JSON) {statement}\n"))?;
        let mut rows = stmt.query([])?;
        let mut roots = Vec::new();
        while let Some(row) = rows.next()? {
            if let Ok(text) = row.get::<_, String>(1) {
                roots.extend(plan_nodes(&serde_json::from_str(&text)?));
            }
        }
        Ok(roots)
    };
    read().unwrap_or_default()
}

/// One operator of a profiled plan, as `EXPLAIN ANALYZE` measured it.
#[derive(Clone, Debug)]
pub struct PlanNode {
    pub name: String,
    /// Time spent in this operator alone, in seconds — children excluded.
    pub seconds: f64,
    /// Rows the operator produced.
    pub rows: u64,
    /// The optimizer's guess at `rows`, where the plan states one. A guess
    /// that is far off is the usual reason a join picked the wrong side.
    pub estimated: Option<u64>,
    /// The rest of DuckDB's `extra_info`: filters, projections, join keys.
    pub details: Vec<(String, String)>,
    pub children: Vec<PlanNode>,
}

/// A query run under `EXPLAIN ANALYZE`, its plan annotated with what each
/// operator cost.
#[derive(Clone, Debug)]
pub struct QueryProfile {
    /// Usually one tree; a plan whose root DuckDB does not name is split
    /// into its children rather than shown as a nameless node.
    pub roots: Vec<PlanNode>,
    /// Sum of every operator's own time. Operators of one pipeline run
    /// interleaved, so this is what the shares in the tree add up to, not
    /// the wall clock.
    pub operator_seconds: f64,
    pub elapsed_ms: u128,
}

impl QueryProfile {
    /// The operator that cost the most on its own.
    pub fn hottest(&self) -> Option<&PlanNode> {
        fn walk<'a>(node: &'a PlanNode, best: &mut Option<&'a PlanNode>) {
            if best.is_none_or(|b| node.seconds > b.seconds) {
                *best = Some(node);
            }
            for child in &node.children {
                walk(child, best);
            }
        }
        let mut best = None;
        for root in &self.roots {
            walk(root, &mut best);
        }
        best
    }
}

/// Run `sql` under `EXPLAIN (ANALYZE, FORMAT JSON)` and read back the
/// per-operator profile.
///
/// The statement really runs — that is how its operators get timed — so
/// only statements that read are profiled: an `UPDATE` profiled to see why
/// it is slow would also have updated. The first keyword does not say so —
/// `WITH x AS (…) INSERT …` starts like a query — so DuckDB's parser decides.
pub fn profile_of(conn: &Connection, sql: &str) -> Result<QueryProfile> {
    let statement = single_statement(sql)?;
    if !is_read_only_query(conn, statement)? {
        anyhow::bail!(crate::i18n::tr("query.profile.read_only"));
    }
    let started = Instant::now();
    let mut stmt = conn.prepare(&format!("EXPLAIN (ANALYZE, FORMAT JSON) {statement}\n"))?;
    let mut rows = stmt.query([])?;
    let mut json = None;
    while let Some(row) = rows.next()? {
        // (explain_key, explain_value): the value holds the JSON profile.
        if let Ok(text) = row.get::<_, String>(1) {
            json = Some(text);
        }
    }
    let elapsed_ms = started.elapsed().as_millis();
    let json = json.ok_or_else(|| anyhow::anyhow!("EXPLAIN ANALYZE returned no profile"))?;
    parse_profile(&json, elapsed_ms)
}

fn parse_profile(json: &str, elapsed_ms: u128) -> Result<QueryProfile> {
    let value: serde_json::Value = serde_json::from_str(json)?;
    let roots = plan_nodes(&value);
    let operator_seconds = roots.iter().map(subtree_seconds).sum();
    Ok(QueryProfile {
        roots,
        operator_seconds,
        elapsed_ms,
    })
}

fn subtree_seconds(node: &PlanNode) -> f64 {
    node.seconds + node.children.iter().map(subtree_seconds).sum::<f64>()
}

/// The operators under `value`. The profile's root is the query itself and
/// wraps the plan in `EXPLAIN_ANALYZE` (and, since DuckDB 2.0,
/// `RESULT_COLLECTOR` and `EXECUTE`); none is part of the plan the user
/// wrote, so each gives way to its children. DuckDB 2.0 also hangs the tree
/// off `operator` rather than `children` and shortens the keys
/// (`type`, `timing`, `intermediate_rows`); both shapes are read.
fn plan_nodes(value: &serde_json::Value) -> Vec<PlanNode> {
    // A plain `EXPLAIN (FORMAT JSON)` is a list of trees.
    if let Some(trees) = value.as_array() {
        return trees.iter().flat_map(plan_nodes).collect();
    }
    let children = || -> Vec<PlanNode> {
        value
            .get("children")
            .or_else(|| value.get("operator"))
            .and_then(|c| c.as_array())
            .map(|c| c.iter().flat_map(plan_nodes).collect())
            .unwrap_or_default()
    };
    let name = value
        .get("operator_name")
        .or_else(|| value.get("name"))
        .or_else(|| value.get("operator_type"))
        .or_else(|| value.get("type"))
        .and_then(|n| n.as_str())
        .map(str::trim)
        .unwrap_or("");
    if matches!(
        name,
        "" | "EXPLAIN_ANALYZE" | "RESULT_COLLECTOR" | "EXECUTE"
    ) {
        return children();
    }
    let number = |keys: [&str; 2]| {
        keys.iter()
            .find_map(|key| value.get(*key).and_then(|v| v.as_f64()))
            .unwrap_or(0.0)
    };
    let mut estimated = None;
    let mut details = Vec::new();
    if let Some(extra) = value.get("extra_info").and_then(|e| e.as_object()) {
        for (key, item) in extra {
            let text = match item {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Array(items) => items
                    .iter()
                    .map(|i| {
                        i.as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| i.to_string())
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
                other => other.to_string(),
            };
            if key == "Estimated Cardinality" {
                estimated = text.trim().parse().ok();
            } else if !text.is_empty() {
                details.push((key.clone(), text));
            }
        }
    }
    vec![PlanNode {
        name: name.to_string(),
        seconds: number(["operator_timing", "timing"]),
        rows: number(["operator_cardinality", "intermediate_rows"]) as u64,
        estimated,
        details,
        children: children(),
    }]
}

/// Format an operator's time, which is often well under a millisecond.
pub fn format_seconds(seconds: f64) -> String {
    if seconds < 0.001 {
        format!("{:.0} µs", seconds * 1_000_000.0)
    } else if seconds < 1.0 {
        format!("{:.1} ms", seconds * 1000.0)
    } else {
        format!("{seconds:.2} s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        Connection::open_in_memory_with_flags(crate::storage::duckdb_file::config().unwrap())
            .unwrap()
    }

    #[test]
    fn profile_times_each_operator_of_the_plan() {
        let conn = mem();
        conn.execute_batch(
            "CREATE TABLE t AS SELECT range AS i, range % 7 AS g FROM range(100000)",
        )
        .unwrap();
        let profile = profile_of(
            &conn,
            "SELECT g, count(*) FROM t WHERE i > 10 GROUP BY g ORDER BY g;",
        )
        .unwrap();
        // The query and EXPLAIN_ANALYZE wrappers are not part of the plan.
        assert_eq!(profile.roots.len(), 1);
        fn names(node: &PlanNode, out: &mut Vec<String>) {
            out.push(node.name.clone());
            node.children.iter().for_each(|c| names(c, out));
        }
        let mut all = Vec::new();
        names(&profile.roots[0], &mut all);
        assert!(!all.iter().any(|n| n == "EXPLAIN_ANALYZE"), "{all:?}");
        assert!(all.iter().any(|n| n.contains("SCAN")), "{all:?}");
        assert!(all.iter().any(|n| n.contains("GROUP_BY")), "{all:?}");
        assert!(profile.operator_seconds > 0.0);
        assert!(profile.hottest().is_some());
        // The aggregate produces one row per group.
        fn find<'a>(node: &'a PlanNode, name: &str) -> Option<&'a PlanNode> {
            if node.name.contains(name) {
                return Some(node);
            }
            node.children.iter().find_map(|c| find(c, name))
        }
        assert_eq!(find(&profile.roots[0], "GROUP_BY").unwrap().rows, 7);
    }

    #[test]
    fn profile_refuses_statements_that_write() {
        let conn = mem();
        conn.execute_batch("CREATE TABLE t(i INTEGER)").unwrap();
        for sql in [
            "INSERT INTO t VALUES (1)",
            "DELETE FROM t",
            "CALL pragma_version()",
            "EXPLAIN SELECT 1",
            // A write behind a CTE starts like a query.
            "WITH s AS (SELECT 2) INSERT INTO t SELECT * FROM s",
            // DuckDB would run the DELETE while preparing the last statement.
            "SELECT 1; DELETE FROM t",
            "INSERT INTO t VALUES (1); SELECT 1",
        ] {
            assert!(profile_of(&conn, sql).is_err(), "{sql}");
        }
        let count: i64 = conn
            .query_row("SELECT count(*) FROM t", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn profile_reads_estimates_and_details() {
        let json = r#"{"children":[{"operator_name":"EXPLAIN_ANALYZE","children":[
            {"operator_name":"FILTER","operator_timing":0.002,"operator_cardinality":5,
             "extra_info":{"Expression":"(i > 10)","Estimated Cardinality":"400"},
             "children":[{"operator_name":"TABLE_SCAN","operator_timing":0.01,
             "operator_cardinality":400,"extra_info":{"Projections":["i","g"]},"children":[]}]}]}]}"#;
        let profile = parse_profile(json, 3).unwrap();
        let filter = &profile.roots[0];
        assert_eq!(filter.name, "FILTER");
        assert_eq!(filter.estimated, Some(400));
        assert_eq!(
            filter.details,
            vec![("Expression".into(), "(i > 10)".into())]
        );
        let scan = &filter.children[0];
        assert_eq!(scan.details, vec![("Projections".into(), "i, g".into())]);
        assert!((profile.operator_seconds - 0.012).abs() < 1e-9);
        assert_eq!(profile.hottest().unwrap().name, "TABLE_SCAN");
    }

    /// DuckDB 2.0's shape: the tree under `operator`, short keys, and two
    /// more wrappers above `EXPLAIN_ANALYZE`, whose own timing is not counted.
    #[test]
    fn profile_reads_the_duckdb_2_shape() {
        let json = r#"{"io":{},"query":{"total_time":0.02},"operator":[
            {"type":"RESULT_COLLECTOR","timing":0.5,"intermediate_rows":0,"extra_info":{},"children":[
            {"type":"EXECUTE","timing":0.5,"intermediate_rows":0,"extra_info":{},"children":[
            {"type":"EXPLAIN_ANALYZE","timing":0.5,"intermediate_rows":0,"extra_info":{},"children":[
            {"type":"FILTER","timing":0.002,"intermediate_rows":5,
             "extra_info":{"Expression":"(i > 10)","Estimated Cardinality":"400"},
             "children":[{"type":"TABLE_SCAN","timing":0.01,"intermediate_rows":400,
             "extra_info":{"Projections":["i","g"]},"children":[]}]}]}]}]}]}"#;
        let profile = parse_profile(json, 3).unwrap();
        assert_eq!(profile.roots.len(), 1);
        let filter = &profile.roots[0];
        assert_eq!(filter.name, "FILTER");
        assert_eq!(filter.rows, 5);
        assert_eq!(filter.estimated, Some(400));
        assert_eq!(filter.children[0].rows, 400);
        assert!((profile.operator_seconds - 0.012).abs() < 1e-9);
        assert_eq!(profile.hottest().unwrap().name, "TABLE_SCAN");
    }

    #[test]
    fn explain_returns_plan_text() {
        let conn = mem();
        let (lines, _) = explain_of(&conn, "SELECT 42").unwrap();
        assert!(!lines.is_empty());
        // A trailing comment does not swallow anything.
        assert!(explain_of(&conn, "SELECT 42 -- answer").is_ok());
    }

    #[test]
    fn explain_reads_the_plan_as_operators() {
        let conn = mem();
        conn.execute_batch("CREATE TABLE t AS SELECT range AS a FROM range(10)")
            .unwrap();
        let roots = plan_of(&conn, "SELECT a FROM t WHERE a > 3 LIMIT 5 -- top");
        let mut names = Vec::new();
        let mut node = roots.first();
        while let Some(n) = node {
            names.push(n.name.as_str());
            node = n.children.first();
        }
        assert!(
            names.contains(&"FILTER") || names.contains(&"SEQ_SCAN"),
            "{names:?}"
        );
        let scan = names.last().unwrap();
        assert!(scan.contains("SCAN"), "{names:?}");
        // Nothing ran: no operator has rows or time, and estimates are kept.
        fn walk(n: &PlanNode, out: &mut Vec<Option<u64>>) {
            assert_eq!((n.rows, n.seconds), (0, 0.0));
            out.push(n.estimated);
            n.children.iter().for_each(|c| walk(c, out));
        }
        let mut estimates = Vec::new();
        roots.iter().for_each(|r| walk(r, &mut estimates));
        assert!(estimates.iter().any(Option::is_some));
        assert!(plan_of(&conn, "SELECT * FROM missing").is_empty());
    }

    #[test]
    fn explain_never_runs_a_statement_before_the_last() {
        let conn = mem();
        conn.execute_batch("CREATE TABLE t AS SELECT 1 AS i")
            .unwrap();
        assert!(explain_of(&conn, "DELETE FROM t; SELECT 1").is_err());
        assert!(explain_of(&conn, "SELECT 1; DELETE FROM t").is_err());
        // Explaining a write plans it without running it.
        assert!(explain_of(&conn, "DELETE FROM t;").is_ok());
        let count: i64 = conn
            .query_row("SELECT count(*) FROM t", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn profile_runs_every_kind_of_query() {
        let conn = mem();
        conn.execute_batch("CREATE TABLE t AS SELECT 1 AS i")
            .unwrap();
        for sql in [
            "WITH s AS (SELECT 2 AS i) SELECT * FROM s",
            "FROM t -- trailing comment",
            "SUMMARIZE t",
            "SELECT 1;",
        ] {
            assert!(profile_of(&conn, sql).is_ok(), "{sql}");
        }
    }
}
