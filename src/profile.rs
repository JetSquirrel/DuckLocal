//! `ducklocal profile` — what a column actually holds, before anything is built
//! on top of it.
//!
//! The questions this answers are the ones that decide a chart, a scale and a
//! number format, and they are all answered wrong by guessing:
//!
//! - **How much time does this cover, and is it continuous?** An app whose
//!   default range is as long as the data has no previous period to compare
//!   against, and one that plots a column with holes in it draws a continuous
//!   line over days that are not there.
//! - **How far apart are the values?** Four series that differ by five orders
//!   of magnitude share a linear axis badly: the small ones round to nothing.
//! - **How many decimals does the column really use?** A `DECIMAL(38,10)`
//!   holding two-decimal money prints ten unless someone decides otherwise.
//!
//! Every statistic is one aggregate over the relation, and the whole profile is
//! `DESCRIBE` plus a single-pass multi-column aggregate `SELECT` (chunked only
//! for ultra-wide tables).

use anyhow::{anyhow, Result};
use duckdb::Connection;
use serde_json::{json, Value};

/// What kind of statistics a column's type supports.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Numeric,
    Temporal,
    /// Ordered and countable, but neither of the above: strings, booleans.
    Plain,
    /// `LIST`, `STRUCT`, `MAP`, `UNION`. `min`/`max` are not defined on these,
    /// so the profile counts them and says nothing it cannot support.
    Nested,
}

fn shape_of(data_type: &str) -> Shape {
    let upper = data_type.to_uppercase();
    if upper.contains('[')
        || upper.starts_with("STRUCT")
        || upper.starts_with("MAP")
        || upper.starts_with("UNION")
    {
        return Shape::Nested;
    }
    let base = upper.split('(').next().unwrap_or(&upper).trim().to_string();
    match base.as_str() {
        "TINYINT" | "SMALLINT" | "INTEGER" | "BIGINT" | "HUGEINT" | "UTINYINT" | "USMALLINT"
        | "UINTEGER" | "UBIGINT" | "UHUGEINT" | "FLOAT" | "REAL" | "DOUBLE" | "DECIMAL"
        | "NUMERIC" => Shape::Numeric,
        "DATE"
        | "TIMESTAMP"
        | "DATETIME"
        | "TIMESTAMP_S"
        | "TIMESTAMP_MS"
        | "TIMESTAMP_NS"
        | "TIMESTAMPTZ"
        | "TIMESTAMP WITH TIME ZONE" => Shape::Temporal,
        _ => Shape::Plain,
    }
}

/// `name` as a quoted SQL identifier.
fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The relation to profile, as SQL.
///
/// A path that names a CSV/Parquet/JSON file this build can read becomes that
/// reader's call, and so does a glob over such files, read as one; a workbook has no table function, so its first sheet is
/// imported into `conn` as a TEMP table (which a read-only connection still
/// allows) and that table's name is the relation. Anything else is a table or
/// view name, quoted part by part so `main.orders` and a name with a space
/// both work.
pub fn relation_of(conn: &Connection, target: &str) -> Result<String> {
    let expanded = crate::db::expand_tilde(target);
    if let Some(reader) = crate::db::data_file_reader(&expanded) {
        let found = if crate::sources::is_pattern(&expanded) {
            !crate::sources::resolve(std::slice::from_ref(&expanded))
                .files
                .is_empty()
        } else {
            std::path::Path::new(&expanded).is_file()
        };
        if !found {
            return Err(anyhow!("No such file: {target}"));
        }
        return Ok(format!("{reader}('{}')", expanded.replace('\'', "''")));
    }
    if crate::db::is_excel_file(&expanded) {
        if !std::path::Path::new(&expanded).is_file() {
            return Err(anyhow!("No such file: {target}"));
        }
        let sheet = crate::excel::sheets(&expanded)?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("Workbook has no sheets: {target}"))?;
        let name = crate::db::available_view_name_of(conn, &crate::db::view_name_for(&expanded)?);
        crate::excel::attach_temporary_sheet(conn, &expanded, &sheet, &name)?;
        return Ok(quote(&name));
    }
    if target.trim().is_empty() {
        return Err(anyhow!("Name a data file, a table or a view to profile"));
    }
    Ok(target.split('.').map(quote).collect::<Vec<_>>().join("."))
}

/// Maximum columns profiled per single-pass `SELECT` to keep ultra-wide tables
/// within comfortable SQL expression limits while scanning normal tables once.
const MAX_COLS_PER_PASS: usize = 128;

fn is_integer_type(data_type: &str) -> bool {
    let base = data_type
        .split('(')
        .next()
        .unwrap_or(data_type)
        .trim()
        .to_ascii_uppercase();
    matches!(
        base.as_str(),
        "TINYINT"
            | "SMALLINT"
            | "INTEGER"
            | "BIGINT"
            | "HUGEINT"
            | "UTINYINT"
            | "USMALLINT"
            | "UINTEGER"
            | "UBIGINT"
            | "UHUGEINT"
    )
}

/// Append one column's needed aggregate expressions to `exprs` so the relation
/// is scanned once instead of once per column.
fn append_column_exprs(name: &str, data_type: &str, exprs: &mut Vec<String>) {
    let shape = shape_of(data_type);
    let column = quote(name);

    exprs.push(format!("CAST(count(*) - count({column}) AS BIGINT)"));

    if shape != Shape::Nested {
        exprs.push(format!("CAST(count(DISTINCT {column}) AS BIGINT)"));
        exprs.push(format!("CAST(min({column}) AS VARCHAR)"));
        exprs.push(format!("CAST(max({column}) AS VARCHAR)"));
    }

    if shape == Shape::Numeric {
        if is_integer_type(data_type) {
            // Integers never carry fractional digits; preserve NULL when all rows are NULL.
            exprs.push(format!(
                "CASE WHEN count({column}) > 0 THEN 0::BIGINT ELSE NULL END"
            ));
        } else {
            exprs.push(format!(
                "CAST(max(length(split_part(CAST({column} AS VARCHAR), '.', 2))) AS BIGINT)"
            ));
        }
        // `quantile_disc` keeps an actual column value without inventing float digits.
        exprs.push(format!("CAST(quantile_disc({column}, 0.5) AS VARCHAR)"));
    }

    if shape == Shape::Temporal {
        let as_date = |expr: &str| {
            if is_timestamptz(data_type) {
                // Bundled DuckDB ships without ICU; project via UTC microseconds.
                format!("CAST(make_timestamp(epoch_us({expr})) AS DATE)")
            } else {
                format!("CAST({expr} AS DATE)")
            }
        };
        exprs.push(format!(
            "CAST(count(DISTINCT {}) FILTER (WHERE isfinite({column})) AS BIGINT)",
            as_date(&column)
        ));
        exprs.push(format!(
            "CASE WHEN isfinite(min({column})) AND isfinite(max({column})) \
             THEN CAST({} - {} + 1 AS BIGINT) END",
            as_date(&format!("max({column})")),
            as_date(&format!("min({column})")),
        ));
    }

    if is_text(data_type) {
        let other = format!("TRY_CAST({column} AS DOUBLE) IS NULL AND {column} IS NOT NULL");
        exprs.push(format!(
            "CASE WHEN count(DISTINCT {column}) FILTER (WHERE {other}) = 1 \
             THEN CAST(any_value({column}) FILTER (WHERE {other}) AS VARCHAR) END"
        ));
        exprs.push(format!(
            "CAST(count({column}) - count(TRY_CAST({column} AS DOUBLE)) AS BIGINT)"
        ));
        exprs.push(format!(
            "CAST(count(TRY_CAST({column} AS DOUBLE)) AS BIGINT)"
        ));
    }
}

fn read_column_stats(
    row: &duckdb::Row<'_>,
    data_type: &str,
    cursor: &mut usize,
) -> duckdb::Result<Statistics> {
    let mut next = || {
        let ix = *cursor;
        *cursor += 1;
        ix
    };
    let shape = shape_of(data_type);
    let nulls = row.get(next())?;
    let (distinct_values, min_value, max_value) = if shape != Shape::Nested {
        (row.get(next())?, row.get(next())?, row.get(next())?)
    } else {
        (None, None, None)
    };
    let (decimals, median) = if shape == Shape::Numeric {
        (row.get(next())?, row.get(next())?)
    } else {
        (None, None)
    };
    let (covered_days, span_days) = if shape == Shape::Temporal {
        (row.get(next())?, row.get(next())?)
    } else {
        (None, None)
    };
    let (marker, marker_rows, numbers) = if is_text(data_type) {
        (row.get(next())?, row.get(next())?, row.get(next())?)
    } else {
        (None, None, None)
    };
    Ok(Statistics {
        nulls,
        distinct_values,
        min_value,
        max_value,
        decimals,
        median,
        covered_days,
        span_days,
        marker,
        marker_rows,
        numbers,
    })
}

fn is_timestamptz(data_type: &str) -> bool {
    let upper = data_type.trim().to_uppercase();
    upper == "TIMESTAMPTZ" || upper == "TIMESTAMP WITH TIME ZONE"
}

fn is_text(data_type: &str) -> bool {
    matches!(
        data_type.to_uppercase().as_str(),
        "VARCHAR" | "TEXT" | "STRING"
    )
}

/// The longest word read as a missing-value marker. `NA`, `N/A`, `#N/A`,
/// `NULL`, `None`, `-` and `?` fit; a word longer than this is data.
const MARKER_CHARS: usize = 6;

/// `marker` when the column is otherwise numbers, else `None`.
fn null_marker(statistics: &Statistics) -> Option<&str> {
    let marker = statistics.marker.as_deref()?;
    let numbers = statistics.numbers.unwrap_or(0);
    (numbers > 0 && marker.chars().count() <= MARKER_CHARS).then_some(marker)
}

/// What to run instead when columns hold numbers and a marker: read the file
/// with the marker as NULL, or — for a table — cast it away.
fn marker_hint(relation: &str, found: &[(&str, &str)]) -> String {
    let mut markers: Vec<&str> = found.iter().map(|(_, marker)| *marker).collect();
    markers.sort_unstable();
    markers.dedup();
    let names = found
        .iter()
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(", ");
    let literal = |m: &str| format!("'{}'", m.replace('\'', "''"));
    let nullstr = match markers.as_slice() {
        [one] => literal(one),
        many => format!(
            "[{}]",
            many.iter()
                .map(|m| literal(m))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let file = relation
        .strip_prefix("read_csv_auto(")
        .and_then(|rest| rest.strip_suffix(')'));
    match file {
        Some(path) => format!(
            "{names} hold numbers and {nullstr} for missing values; read them as numbers \
             with read_csv({path}, nullstr = {nullstr})"
        ),
        None => format!(
            "{names} hold numbers and {nullstr} for missing values; TRY_CAST(column AS DOUBLE) \
             reads them as numbers with the marker as NULL"
        ),
    }
}

/// Profile `relation` on `conn`, as the JSON the CLI prints.
///
/// `target` is what the caller asked for and is echoed back; `relation` is what
/// [`relation_of`] made of it. They are separate arguments because resolving a
/// target is an argument question — a path that is not there is not a SQL
/// error — and the caller answers that one before opening a connection.
#[hotpath::measure]
pub fn run(conn: &Connection, target: &str, relation: &str) -> Result<Value> {
    let started = std::time::Instant::now();

    let mut describe = conn.prepare(&format!("DESCRIBE SELECT * FROM {relation}"))?;
    let columns: Vec<(String, String)> = describe
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<_, _>>()?;
    if columns.is_empty() {
        return Err(anyhow!("{target} has no columns"));
    }

    let mut row_count = 0i64;
    let mut stats = Vec::with_capacity(columns.len());
    // Smaller aggregates on a wide native table use fewer simultaneous DISTINCT hash tables.
    // Keep file scans and views in one pass whenever possible.
    let native_table = columns.len() > 8 && conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM duckdb_tables() WHERE database_name = current_database() AND schema_name = current_schema() AND table_name = ?)",
        [target], |row| row.get::<_, bool>(0),
    )?;
    let chunk_size = if native_table { 8 } else { MAX_COLS_PER_PASS };
    for (chunk_ix, chunk) in columns.chunks(chunk_size).enumerate() {
        let mut exprs = Vec::with_capacity(chunk.len() * 6 + 1);
        if chunk_ix == 0 {
            exprs.push("CAST(count(*) AS BIGINT)".to_string());
        }
        for (name, data_type) in chunk {
            append_column_exprs(name, data_type, &mut exprs);
        }
        let sql = format!("SELECT {} FROM {relation}", exprs.join(", "));
        conn.query_row(&sql, [], |row| {
            let mut cursor = 0usize;
            if chunk_ix == 0 {
                row_count = row.get(0)?;
                cursor = 1;
            }
            for (_, data_type) in chunk {
                stats.push(read_column_stats(row, data_type, &mut cursor)?);
            }
            Ok(())
        })?;
    }

    let described: Vec<Value> = columns
        .iter()
        .zip(&stats)
        .map(|((name, data_type), stat)| column_value(name, data_type, Some(stat), row_count))
        .collect();

    let marked: Vec<(&str, &str)> = columns
        .iter()
        .zip(&stats)
        .filter_map(|((name, _), stat)| Some((name.as_str(), null_marker(stat)?)))
        .collect();

    let mut profile = json!({
        "target": target,
        "relation": relation,
        "row_count": row_count,
        "columns": described,
        "elapsed_ms": started.elapsed().as_millis() as u64,
    });
    if !marked.is_empty() {
        profile["hint"] = json!(marker_hint(relation, &marked));
    }
    Ok(profile)
}

struct Statistics {
    nulls: i64,
    distinct_values: Option<i64>,
    min_value: Option<String>,
    max_value: Option<String>,
    decimals: Option<i64>,
    median: Option<String>,
    covered_days: Option<i64>,
    span_days: Option<i64>,
    /// The one non-number a text column holds besides numbers, if just one.
    marker: Option<String>,
    marker_rows: Option<i64>,
    /// Values that read as numbers.
    numbers: Option<i64>,
}

fn column_value(
    name: &str,
    data_type: &str,
    statistics: Option<&Statistics>,
    row_count: i64,
) -> Value {
    let mut value = json!({ "name": name, "type": data_type });
    let object = value.as_object_mut().expect("just built as an object");
    let Some(statistics) = statistics else {
        return value;
    };
    object.insert("nulls".into(), json!(statistics.nulls));
    if let Some(distinct) = statistics.distinct_values {
        object.insert("distinct".into(), json!(distinct));
        // The two shapes a column can have that change what to draw: one value
        // is a constant, and one value per row is a key.
        if row_count > 0 && distinct == row_count {
            object.insert("unique".into(), json!(true));
        }
    }
    if let Some(min) = &statistics.min_value {
        object.insert("min".into(), json!(min));
    }
    if let Some(max) = &statistics.max_value {
        object.insert("max".into(), json!(max));
    }
    if let Some(decimals) = statistics.decimals {
        object.insert("decimals".into(), json!(decimals));
    }
    if let Some(median) = &statistics.median {
        object.insert("median".into(), json!(median));
        // How many times the middle value the largest one is. This is the
        // number that decides a linear axis from a logarithmic one, and it is
        // spelled out rather than left to be derived from min/max/median.
        if let Some(ratio) = spread(median, statistics.max_value.as_deref()) {
            object.insert("max_over_median".into(), json!(ratio));
        }
    }
    if let Some(marker) = null_marker(statistics) {
        object.insert("null_marker".into(), json!(marker));
        object.insert(
            "null_marker_rows".into(),
            json!(statistics.marker_rows.unwrap_or(0)),
        );
    }
    if let (Some(covered), Some(span)) = (statistics.covered_days, statistics.span_days) {
        object.insert("covered_days".into(), json!(covered));
        object.insert("span_days".into(), json!(span));
        // Days inside the range that the column never names. Zero is a
        // continuous series; anything else is holes a line would draw over.
        object.insert("missing_days".into(), json!((span - covered).max(0)));
    }
    value
}

/// `max / median`, rounded to one decimal, when both parse and the median is
/// not zero. A ratio against zero is not a number worth printing.
fn spread(median: &str, max: Option<&str>) -> Option<f64> {
    let median: f64 = median.parse().ok()?;
    let max: f64 = max?.parse().ok()?;
    if median == 0.0 || !median.is_finite() || !max.is_finite() {
        return None;
    }
    let ratio = (max / median).abs();
    if !ratio.is_finite() {
        return None;
    }
    let rounded = (ratio * 10.0).round() / 10.0;
    Some(if rounded.is_finite() { rounded } else { ratio })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_of_recognizes_timestamp_with_time_zone() {
        assert!(shape_of("TIMESTAMP WITH TIME ZONE") == Shape::Temporal);
        assert!(shape_of("TIMESTAMPTZ") == Shape::Temporal);
    }

    #[test]
    fn profiles_timestamp_with_time_zone_without_icu() {
        let conn = Connection::open_in_memory_with_flags(crate::db::config().unwrap()).unwrap();
        conn.execute_batch(
            "CREATE TABLE events (ts TIMESTAMPTZ);
             INSERT INTO events VALUES
                (TIMESTAMPTZ '2026-01-01 01:00:00+00'),
                (TIMESTAMPTZ '2026-01-01 23:00:00+00'),
                (TIMESTAMPTZ '2026-01-03 12:00:00+00');",
        )
        .unwrap();
        let profile = run(&conn, "events", "events").unwrap();
        let col = &profile["columns"][0];
        assert_eq!(col["type"], "TIMESTAMP WITH TIME ZONE");
        assert_eq!(col["covered_days"], 2);
        assert_eq!(col["span_days"], 3);
        assert_eq!(col["missing_days"], 1);
    }
}
