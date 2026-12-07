//! Two-scan column overview: `SUMMARIZE` for stats, then one `SELECT` for all distributions.

use std::time::Instant;

use anyhow::{anyhow, Result};
use duckdb::Connection;

const BINS: usize = 12;
const TOP_VALUES: usize = 5;
/// Above this cardinality, fall back to `approx_top_k` without counts to bound memory.
const EXACT_TOP_LIMIT: i64 = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Numeric,
    Temporal,
    Boolean,
    Text,
    Nested,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Distribution {
    None,
    Bins(Vec<(String, u64)>),
    Top(Vec<(String, Option<u64>)>),
}

#[derive(Clone, Debug)]
pub struct ColumnOverview {
    pub name: String,
    pub data_type: String,
    pub shape: Shape,
    pub null_fraction: f64,
    pub approx_unique: i64,
    pub min: Option<String>,
    pub max: Option<String>,
    pub median: Option<String>,
    pub distribution: Distribution,
}

#[derive(Clone, Debug)]
pub struct Overview {
    pub label: String,
    pub row_count: i64,
    pub columns: Vec<ColumnOverview>,
    pub elapsed_ms: u128,
}

pub fn overview_of(conn: &Connection, relation: &str, label: &str) -> Result<Overview> {
    let started = Instant::now();
    let mut stmt = conn.prepare(&format!("SUMMARIZE SELECT * FROM {relation}"))?;
    let mut columns = Vec::new();
    let mut row_count = 0;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get("column_name")?;
        let data_type: String = row.get("column_type")?;
        row_count = row.get::<_, Option<i64>>("count")?.unwrap_or(0);
        let null_percentage: Option<f64> = row
            .get::<_, Option<duckdb::types::Value>>("null_percentage")?
            .and_then(|v| crate::query::value_to_string(&v).parse().ok());
        let shape = shape_of(&data_type);
        columns.push(ColumnOverview {
            shape,
            null_fraction: null_percentage.unwrap_or(0.0) / 100.0,
            approx_unique: row.get::<_, Option<i64>>("approx_unique")?.unwrap_or(0),
            min: row.get("min")?,
            max: row.get("max")?,
            median: if matches!(shape, Shape::Numeric | Shape::Temporal) {
                row.get("q50")?
            } else {
                None
            },
            name,
            data_type,
            distribution: Distribution::None,
        });
    }
    if columns.is_empty() {
        return Err(anyhow!("{label} has no columns"));
    }

    let wanted: Vec<(usize, bool, String)> = columns
        .iter()
        .enumerate()
        .filter_map(|(ix, col)| distribution_sql(col).map(|(binned, sql)| (ix, binned, sql)))
        .collect();
    if !wanted.is_empty() && row_count > 0 {
        let select = wanted
            .iter()
            .map(|(_, _, sql)| sql.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let mut stmt = conn.prepare(&format!("SELECT {select} FROM {relation}"))?;
        let mut rows = stmt.query([])?;
        if let Some(row) = rows.next()? {
            for (slot, (ix, is_binned, _)) in wanted.iter().enumerate() {
                let json: Option<String> = row.get(slot)?;
                columns[*ix].distribution = json
                    .as_deref()
                    .map(|j| parse_distribution(*is_binned, j))
                    .unwrap_or(Distribution::None);
            }
        }
    }

    Ok(Overview {
        label: label.to_string(),
        row_count,
        columns,
        elapsed_ms: started.elapsed().as_millis(),
    })
}

fn shape_of(data_type: &str) -> Shape {
    const NUMERIC: &[&str] = &[
        "TINYINT",
        "SMALLINT",
        "INTEGER",
        "BIGINT",
        "HUGEINT",
        "UTINYINT",
        "USMALLINT",
        "UINTEGER",
        "UBIGINT",
        "UHUGEINT",
        "FLOAT",
        "REAL",
        "DOUBLE",
        "DECIMAL",
    ];
    let upper = data_type.to_uppercase();
    if upper.contains('[')
        || ["STRUCT", "MAP", "UNION", "LIST"]
            .iter()
            .any(|p| upper.starts_with(p))
    {
        Shape::Nested
    } else if upper == "BOOLEAN" {
        Shape::Boolean
    } else if upper == "DATE" || upper.starts_with("TIMESTAMP") {
        Shape::Temporal
    } else if NUMERIC.iter().any(|t| upper.starts_with(t)) {
        Shape::Numeric
    } else {
        Shape::Text
    }
}

pub(crate) fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Returns `(is_binned, sql)` yielding a column's distribution as JSON, or `None` if not charted.
fn distribution_sql(column: &ColumnOverview) -> Option<(bool, String)> {
    let name = quote(&column.name);
    // Struct sorts by its first field (`n`), yielding descending count order.
    let ranked = |hist: String| {
        (
            false,
            format!(
                "CAST(to_json(list_reverse_sort(list_transform(map_entries({hist}), \
                 lambda e: {{'n': e.value, 'v': CAST(e.key AS VARCHAR)}}))[1:{TOP_VALUES}]) AS VARCHAR)"
            ),
        )
    };
    let top_values = || {
        if column.approx_unique <= EXACT_TOP_LIMIT {
            ranked(format!("histogram({name})"))
        } else {
            (
                false,
                format!(
                    "CAST(to_json(list_transform(approx_top_k({name}, {TOP_VALUES}), \
                     lambda v: {{'v': CAST(v AS VARCHAR)}})) AS VARCHAR)"
                ),
            )
        }
    };
    let binned = |val: String, lo: String, hi: String| {
        Some((
            true,
            format!(
                "CAST(to_json(list_transform(map_entries(histogram({val}, \
                 equi_width_bins({lo}, {hi}, {BINS}, true))), \
                 lambda e: {{'v': CAST(e.key AS VARCHAR), 'n': e.value}})) AS VARCHAR)"
            ),
        ))
    };
    let cast_binned = |ty: &str, min: &str, max: &str| {
        binned(
            format!("CAST({name} AS {ty})"),
            format!("CAST({} AS {ty})", literal(min)),
            format!("CAST({} AS {ty})", literal(max)),
        )
    };
    match column.shape {
        Shape::Nested => None,
        Shape::Numeric => {
            let (min, max) = (column.min.as_deref()?, column.max.as_deref()?);
            if min == max {
                return Some(ranked(format!("histogram({name})")));
            }
            // Guard NaN, ±Inf, overflowed spans, and distinct ints/decimals that collapse in f64.
            let valid_range = min
                .trim()
                .parse::<f64>()
                .ok()
                .zip(max.trim().parse::<f64>().ok())
                .is_some_and(|(lo, hi)| {
                    lo.is_finite() && hi.is_finite() && lo < hi && (hi - lo).is_finite()
                });
            if !valid_range {
                return Some(top_values());
            }
            cast_binned("DOUBLE", min, max)
        }
        Shape::Temporal => {
            let (min, max) = (column.min.as_deref()?, column.max.as_deref()?);
            if min == max {
                return Some(ranked(format!("histogram({name})")));
            }
            let is_inf = |v: &str| {
                let t = v.trim();
                t.eq_ignore_ascii_case("infinity") || t.eq_ignore_ascii_case("-infinity")
            };
            if is_inf(min) || is_inf(max) {
                return Some(top_values());
            }
            let upper = column.data_type.trim().to_uppercase();
            if upper == "TIMESTAMPTZ" || upper == "TIMESTAMP WITH TIME ZONE" {
                // Bundled DuckDB ships without ICU, so project via UTC microseconds instead of CAST.
                let utc = |expr: &str| format!("make_timestamp(epoch_us({expr}))");
                return binned(
                    utc(&name),
                    utc(&format!("CAST({} AS TIMESTAMPTZ)", literal(min))),
                    utc(&format!("CAST({} AS TIMESTAMPTZ)", literal(max))),
                );
            }
            let cast = if upper == "DATE" { "DATE" } else { "TIMESTAMP" };
            cast_binned(cast, min, max)
        }
        Shape::Boolean | Shape::Text => Some(top_values()),
    }
}

fn parse_distribution(binned: bool, json: &str) -> Distribution {
    let Ok(serde_json::Value::Array(entries)) = serde_json::from_str(json) else {
        return Distribution::None;
    };
    let pairs: Vec<(String, Option<u64>)> = entries
        .iter()
        .filter_map(|entry| {
            let value = match entry.get("v")? {
                serde_json::Value::Null => "NULL".to_string(),
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            Some((value, entry.get("n").and_then(|n| n.as_u64())))
        })
        .collect();
    if binned {
        Distribution::Bins(
            pairs
                .into_iter()
                .map(|(b, n)| (b, n.unwrap_or(0)))
                .collect(),
        )
    } else {
        Distribution::Top(pairs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE t AS SELECT
                range AS id,
                CASE WHEN range % 10 = 0 THEN NULL ELSE range * 1.5 END AS amount,
                DATE '2026-01-01' + CAST(range % 90 AS INTEGER) AS day,
                ['web', 'shop', 'app', 'shop'][range % 4 + 1] AS channel,
                range % 3 = 0 AS flag,
                [range, range] AS pair,
                'same' AS constant
             FROM range(1000)",
        )
        .unwrap();
        conn
    }

    #[test]
    fn summarizes_every_column_in_two_scans() {
        let overview = overview_of(&conn(), "t", "t").unwrap();
        assert_eq!(overview.row_count, 1000);
        let names: Vec<&str> = overview.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            ["id", "amount", "day", "channel", "flag", "pair", "constant"]
        );
        let col = |name: &str| overview.columns.iter().find(|c| c.name == name).unwrap();

        let amount = col("amount");
        assert_eq!(amount.shape, Shape::Numeric);
        assert!((amount.null_fraction - 0.1).abs() < 1e-9);
        let Distribution::Bins(bins) = &amount.distribution else {
            panic!("{:?}", amount.distribution);
        };
        // `nice` bounds round the range out, so the count is near BINS,
        // not exactly it.
        assert!(bins.len() > 1 && bins.len() <= BINS * 2, "{bins:?}");
        // Every non-NULL row lands in a bin.
        assert_eq!(bins.iter().map(|(_, n)| n).sum::<u64>(), 900);

        assert!(matches!(col("day").distribution, Distribution::Bins(_)));
        assert!(col("day").median.is_some());

        let Distribution::Top(top) = &col("channel").distribution else {
            panic!();
        };
        assert_eq!(top[0], ("shop".to_string(), Some(500)));
        assert_eq!(top.len(), 3);

        let Distribution::Top(flags) = &col("flag").distribution else {
            panic!();
        };
        assert_eq!(flags[0], ("false".to_string(), Some(666)));

        assert_eq!(col("pair").shape, Shape::Nested);
        assert_eq!(col("pair").distribution, Distribution::None);
        assert_eq!(
            col("constant").distribution,
            Distribution::Top(vec![("same".to_string(), Some(1000))])
        );
    }

    #[test]
    fn a_query_and_an_empty_relation_work_too() {
        let conn = conn();
        let overview = overview_of(&conn, "(SELECT channel FROM t WHERE flag)", "query").unwrap();
        assert_eq!(overview.row_count, 334);
        let empty = overview_of(&conn, "(SELECT * FROM t WHERE false)", "empty").unwrap();
        assert_eq!(empty.row_count, 0);
        assert!(empty
            .columns
            .iter()
            .all(|c| c.distribution == Distribution::None));
    }

    #[test]
    fn many_distinct_values_are_estimated_without_counts() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE ids AS SELECT 'user-' || range AS id FROM range({})",
            EXACT_TOP_LIMIT * 3
        ))
        .unwrap();
        let overview = overview_of(&conn, "ids", "ids").unwrap();
        let Distribution::Top(top) = &overview.columns[0].distribution else {
            panic!();
        };
        assert!(!top.is_empty());
        assert!(top.iter().all(|(_, n)| n.is_none()));
    }

    #[test]
    fn handles_timestamptz_without_icu() {
        let conn = Connection::open_in_memory_with_flags(crate::db::config().unwrap()).unwrap();
        conn.execute_batch(
            "CREATE TABLE tz_events AS SELECT
                to_timestamp(1767225600 + range * 3600) AS ts
             FROM range(48)",
        )
        .unwrap();
        let overview = overview_of(&conn, "tz_events", "tz_events").unwrap();
        assert_eq!(overview.row_count, 48);
        let col = &overview.columns[0];
        assert_eq!(col.shape, Shape::Temporal);
        let Distribution::Bins(bins) = &col.distribution else {
            panic!("expected bins for TIMESTAMPTZ, got {:?}", col.distribution);
        };
        assert_eq!(bins.iter().map(|(_, n)| n).sum::<u64>(), 48);
    }

    #[test]
    fn handles_non_finite_and_precision_colliding_numerics() {
        let conn = Connection::open_in_memory_with_flags(crate::db::config().unwrap()).unwrap();
        conn.execute_batch(
            "CREATE TABLE tricky (
                nan_col DOUBLE,
                inf_col DOUBLE,
                wide_col DOUBLE,
                big_col BIGINT,
                inf_date DATE
             );
             INSERT INTO tricky VALUES
                (1.0, '-Infinity'::DOUBLE, -1e308, 9007199254740992, DATE '2024-01-01'),
                ('NaN'::DOUBLE, 'Infinity'::DOUBLE, 1e308, 9007199254740993, DATE 'infinity');",
        )
        .unwrap();
        let overview = overview_of(&conn, "tricky", "tricky").unwrap();
        assert_eq!(overview.row_count, 2);
        for col in &overview.columns {
            assert!(
                matches!(col.distribution, Distribution::Top(_)),
                "column {} should fall back to Top, got {:?}",
                col.name,
                col.distribution
            );
        }
    }
}
