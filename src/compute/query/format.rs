//! Value, temporal, JSON, and Markdown formatting for query results.

use anyhow::Result;
use duckdb::types::{TimeUnit, Value, ValueRef};

use super::CliResult;

fn cli_integer(value: i128) -> serde_json::Value {
    if (-9_007_199_254_740_991..=9_007_199_254_740_991).contains(&value) {
        serde_json::json!(value as i64)
    } else {
        serde_json::json!({"encoding": "integer", "value": value.to_string()})
    }
}

/// `zoned`: the value is from a TIMESTAMPTZ column, so its `iso` ends in `Z`.
pub(super) fn cli_value(value: ValueRef<'_>, zoned: bool) -> Result<serde_json::Value> {
    use serde_json::json;
    Ok(match value {
        ValueRef::Null => serde_json::Value::Null,
        ValueRef::Boolean(v) => json!(v),
        ValueRef::TinyInt(v) => cli_integer(v.into()),
        ValueRef::SmallInt(v) => cli_integer(v.into()),
        ValueRef::Int(v) => cli_integer(v.into()),
        ValueRef::BigInt(v) => cli_integer(v.into()),
        ValueRef::HugeInt(v) => cli_integer(v),
        ValueRef::UTinyInt(v) => cli_integer(v.into()),
        ValueRef::USmallInt(v) => cli_integer(v.into()),
        ValueRef::UInt(v) => cli_integer(v.into()),
        ValueRef::UBigInt(v) => cli_integer(v.into()),
        ValueRef::UHugeInt(v) => {
            if v <= 9_007_199_254_740_991 {
                json!(v as u64)
            } else {
                json!({"encoding": "integer", "value": v.to_string()})
            }
        }
        ValueRef::Float(v) => cli_float(v.into()),
        ValueRef::Double(v) => cli_float(v),
        ValueRef::Decimal(v) => tagged([
            ("encoding", json!("decimal")),
            ("value", json!(v.to_string())),
        ]),
        ValueRef::Text(v) => json!(std::str::from_utf8(v)?),
        ValueRef::Enum(..) => json!(value.as_str().map_err(|e| anyhow::anyhow!("{e:?}"))?),
        ValueRef::Blob(v) | ValueRef::Geometry(v) => {
            use std::fmt::Write as _;
            let mut hex = String::with_capacity(v.len() * 2);
            for byte in v {
                let _ = write!(hex, "{byte:02x}");
            }
            tagged([("encoding", json!("hex")), ("value", json!(hex))])
        }
        // The exact count, and beside it the same moment as ISO 8601 text
        // for a person or a script that only wants to read it.
        ValueRef::Date32(v) => tagged([
            ("encoding", json!("date")),
            ("unit", json!("Day")),
            ("value", json!(v.to_string())),
            ("iso", json!(format_date(v))),
        ]),
        ValueRef::Timestamp(unit, v) => tagged([
            ("encoding", json!("timestamp")),
            ("unit", json!(unit_name(unit))),
            ("value", json!(v.to_string())),
            ("iso", json!(iso_timestamp(unit, v, zoned))),
        ]),
        ValueRef::Time64(unit, v) => tagged([
            ("encoding", json!("time")),
            ("unit", json!(unit_name(unit))),
            ("value", json!(v.to_string())),
            ("iso", json!(format_precise_time(unit_name(unit), v))),
        ]),
        ValueRef::Interval {
            months,
            days,
            nanos,
        } => {
            json!({"encoding": "interval", "months": months, "days": days, "nanos": nanos.to_string()})
        }
        ValueRef::List(..)
        | ValueRef::Array(..)
        | ValueRef::Struct(..)
        | ValueRef::Map(..)
        | ValueRef::Union(..) => cli_owned(&Value::from(value))?,
        _ => anyhow::bail!("Unsupported result type; CAST the value to VARCHAR explicitly"),
    })
}

/// An encoded cell, built without the `json!` macro's per-call work: the map
/// is sized up front (with `preserve_order` it is an `IndexMap`, whose growth
/// reallocates both its table and its entries) and the unit is a static name
/// rather than a `Debug` render. Tagged cells were ~5x the cost of plain ones.
fn tagged<const N: usize>(fields: [(&'static str, serde_json::Value); N]) -> serde_json::Value {
    let mut map = serde_json::Map::with_capacity(N);
    for (key, value) in fields {
        map.insert(key.to_owned(), value);
    }
    serde_json::Value::Object(map)
}

/// `TimeUnit`'s `Debug` name, which is what the encoding has always carried.
fn unit_name(unit: TimeUnit) -> &'static str {
    match unit {
        TimeUnit::Second => "Second",
        TimeUnit::Millisecond => "Millisecond",
        TimeUnit::Microsecond => "Microsecond",
        TimeUnit::Nanosecond => "Nanosecond",
    }
}

fn cli_float(value: f64) -> serde_json::Value {
    if value.is_finite() {
        serde_json::json!(value)
    } else {
        serde_json::json!({"encoding": "float", "value": value.to_string()})
    }
}

fn cli_owned(value: &Value) -> Result<serde_json::Value> {
    use serde_json::json;
    Ok(match value {
        Value::List(values) | Value::Array(values) => json!(values.iter().map(cli_owned).collect::<Result<Vec<_>>>()?),
        Value::Struct(fields) => json!({"encoding": "struct", "fields": fields.iter().map(|(name, value)| Ok(json!([name, cli_owned(value)?]))).collect::<Result<Vec<_>>>()?}),
        Value::Map(entries) => json!({"encoding": "map", "entries": entries.iter().map(|(key, value)| Ok(json!([cli_owned(key)?, cli_owned(value)?]))).collect::<Result<Vec<_>>>()?}),
        Value::Union(value) => json!({"encoding": "union-value", "value": cli_owned(value)?}),
        Value::HugeInt(_) => anyhow::bail!("Nested HUGEINT/UHUGEINT/DECIMAL(38,0) has ambiguous Arrow metadata; CAST it to VARCHAR explicitly"),
        // Nested values carry no column type: a zoned one's `iso` has no `Z`.
        other => cli_value(ValueRef::from(other), false)?,
    })
}

/// Longest a composite cell is allowed to run before it is elided.
///
/// A list of a thousand elements, or a map of as many keys, is one cell in one
/// row: past this it stops being readable text and starts being a wall. The
/// JSON format keeps it whole; this is the rendering, not the contract.
const CELL_CAP: usize = 120;

/// A cell as readable text.
///
/// [`CliResult`] holds every value exactly — a `DECIMAL` as its digits, a
/// `DATE` as days since the epoch — because that JSON is a contract a caller
/// parses. A rendering meant to be *read* wants the same values the results
/// grid shows, so this is the encoded cell read back: the counterpart of
/// [`value_to_string`], for values that have been through the encoder.
pub fn plain_text(value: &serde_json::Value) -> String {
    use serde_json::Value as Json;
    match value {
        Json::Null => "NULL".to_string(),
        Json::Bool(v) => v.to_string(),
        Json::Number(v) => v.to_string(),
        Json::String(v) => v.clone(),
        Json::Array(values) => {
            let inner: Vec<String> = values.iter().map(plain_text).collect();
            elide(format!("[{}]", inner.join(", ")))
        }
        Json::Object(fields) => plain_encoded(fields),
    }
}

/// A cell that arrived as an `encoding` object.
///
/// An unrecognised encoding falls back to its own JSON, which is at least the
/// truth about what arrived, rather than an empty cell that reads like a null.
fn plain_encoded(fields: &serde_json::Map<String, serde_json::Value>) -> String {
    let named = |name: &str| {
        fields
            .get(name)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
    };
    let integer = || named("value").parse::<i64>().ok();
    match named("encoding") {
        "integer" | "decimal" | "float" => named("value").to_string(),
        "date" => integer()
            .and_then(|days| i32::try_from(days).ok())
            .map(format_date)
            .unwrap_or_else(|| named("value").to_string()),
        "timestamp" => match integer() {
            Some(value) => format_precise_timestamp(named("unit"), value),
            None => named("value").to_string(),
        },
        "time" => match integer() {
            Some(value) => format_precise_time(named("unit"), value),
            None => named("value").to_string(),
        },
        "interval" => format_interval(
            fields.get("months").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            fields.get("days").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
            named("nanos").parse().unwrap_or(0),
        ),
        "hex" => elide(format!("0x{}", named("value"))),
        "struct" => {
            let inner: Vec<String> = fields
                .get("fields")
                .and_then(|v| v.as_array())
                .map(|fields| {
                    fields
                        .iter()
                        .filter_map(|field| {
                            let pair = field.as_array()?;
                            Some(format!(
                                "{}: {}",
                                plain_text(pair.first()?),
                                plain_text(pair.get(1)?)
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
            elide(format!("{{{}}}", inner.join(", ")))
        }
        "map" => {
            let inner: Vec<String> = fields
                .get("entries")
                .and_then(|v| v.as_array())
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(|entry| {
                            let pair = entry.as_array()?;
                            Some(format!(
                                "{}: {}",
                                plain_text(pair.first()?),
                                plain_text(pair.get(1)?)
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
            elide(format!("{{{}}}", inner.join(", ")))
        }
        "union-value" => fields.get("value").map(plain_text).unwrap_or_default(),
        _ => serde_json::Value::Object(fields.clone()).to_string(),
    }
}

fn elide(text: String) -> String {
    if text.chars().count() <= CELL_CAP {
        return text;
    }
    let mut out: String = text.chars().take(CELL_CAP).collect();
    out.push('…');
    out
}

fn time_unit(name: &str) -> Option<TimeUnit> {
    // The names the encoder writes are this enum's `Debug` names, so a miss
    // here means the unit came from somewhere else and the raw count is the
    // honest answer.
    match name {
        "Second" => Some(TimeUnit::Second),
        "Millisecond" => Some(TimeUnit::Millisecond),
        "Microsecond" => Some(TimeUnit::Microsecond),
        "Nanosecond" => Some(TimeUnit::Nanosecond),
        _ => None,
    }
}

/// Seconds-resolution text with the fraction the value actually carries.
///
/// The grid shows whole seconds, because a column is a fixed width there. A
/// document is not, and dropping the fraction would make two events in the
/// same second read as one — so the fraction appears only when there is one.
fn format_precise_timestamp(unit: &str, value: i64) -> String {
    match time_unit(unit) {
        Some(unit) => format_timestamp(unit, value),
        None => value.to_string(),
    }
}

/// A timestamp as ISO 8601: `2026-10-20T01:02:03.5`, with `Z` when it is a
/// UTC instant. Out of chrono's range, the count itself.
fn iso_timestamp(unit: TimeUnit, value: i64, zoned: bool) -> String {
    let Some(t) = moment(unit, value) else {
        return value.to_string();
    };
    let mut text = format_moment(t, 'T');
    if zoned {
        text.push('Z');
    }
    text
}

fn format_precise_time(unit: &str, value: i64) -> String {
    let Some(unit) = time_unit(unit) else {
        return value.to_string();
    };
    format_time(unit, value)
}

/// A count of `unit`s as whole seconds and the nanoseconds past them. Going
/// through microseconds would cut a TIMESTAMP_NS's last three digits, and
/// through nanoseconds would overflow a TIMESTAMP_S past the year 2262.
fn split_seconds(unit: TimeUnit, value: i64) -> (i64, u32) {
    let per_second: i64 = match unit {
        TimeUnit::Second => 1,
        TimeUnit::Millisecond => 1_000,
        TimeUnit::Microsecond => 1_000_000,
        TimeUnit::Nanosecond => 1_000_000_000,
    };
    let nanos_per_unit = 1_000_000_000 / per_second;
    (
        value.div_euclid(per_second),
        (value.rem_euclid(per_second) * nanos_per_unit) as u32,
    )
}

fn moment(unit: TimeUnit, value: i64) -> Option<chrono::DateTime<chrono::Utc>> {
    let (seconds, nanos) = split_seconds(unit, value);
    chrono::DateTime::from_timestamp(seconds, nanos)
}

/// `.123` for 123 ms, `.123456789` for a nanosecond count: as many digits as
/// the value has, as DuckDB prints it.
fn fraction(prefix: String, nanos: u32) -> String {
    if nanos == 0 {
        return prefix;
    }
    let digits = format!("{nanos:09}");
    format!("{prefix}.{}", digits.trim_end_matches('0'))
}

/// The result as a Markdown table — the format for a document stream.
///
/// Two things a table cannot say are said under it instead: that the result had
/// no rows, and that it was cut short. A preview read as a complete answer is
/// the mistake worth spending a line on.
#[hotpath::measure]
pub fn format_markdown(result: &CliResult) -> String {
    use std::fmt::Write as _;

    if result.columns.is_empty() {
        return "_No columns were returned._\n".to_string();
    }
    let mut out = String::new();
    for column in &result.columns {
        let _ = write!(out, "| {} ", markdown_cell(&column.name));
    }
    out.push_str("|\n");
    for column in &result.columns {
        // Numbers right-aligned, so digits line up by place when rendered.
        out.push_str(if is_numeric_arrow(&column.arrow_type) {
            "| ---: "
        } else {
            "| --- "
        });
    }
    out.push_str("|\n");
    for row in &result.rows {
        for cell in row {
            let _ = write!(out, "| {} ", markdown_cell(&plain_text(cell)));
        }
        out.push_str("|\n");
    }
    if result.rows.is_empty() {
        out.push_str("_0 rows._\n");
    }
    if result.truncated {
        let at_least = if result.total_rows_exact {
            ""
        } else {
            "at least "
        };
        let _ = writeln!(
            out,
            "_Truncated at {} of {at_least}{} rows, so this is not the whole answer._",
            result.row_count, result.total_rows
        );
    }
    out
}

/// Whether a [`CliColumn`]'s Arrow type name is a number: `Int64`,
/// `UInt8`, `Float64`, `Decimal128(18, 2)`.
pub(crate) fn is_numeric_arrow(name: &str) -> bool {
    ["Int", "UInt", "Float", "Decimal"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

/// A cell as one line of a table.
///
/// `|` is escaped because an unescaped one ends the cell early and shifts every
/// column after it. A backslash is escaped only where it would otherwise be
/// read as escaping the pipe, so `C:\Users` stays as written.
fn write_markdown_str(out: &mut String, text: &str) {
    let mut start = 0;
    for (i, ch) in text.match_indices(['|', '\n', '\r']) {
        let part = &text[start..i];
        out.push_str(part);
        match ch {
            "|" => {
                let slashes = part.bytes().rev().take_while(|&b| b == b'\\').count();
                out.extend(std::iter::repeat_n('\\', slashes + 1));
                out.push('|');
            }
            "\n" => out.push_str("<br>"),
            _ => {}
        }
        start = i + 1;
    }
    out.push_str(&text[start..]);
}

pub(crate) fn markdown_cell(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    write_markdown_str(&mut out, text);
    out
}

fn format_scalar_ref(value: ValueRef<'_>) -> Option<String> {
    Some(match value {
        ValueRef::Null => "NULL".to_string(),
        ValueRef::Boolean(v) => v.to_string(),
        ValueRef::TinyInt(v) => v.to_string(),
        ValueRef::SmallInt(v) => v.to_string(),
        ValueRef::Int(v) => v.to_string(),
        ValueRef::BigInt(v) => v.to_string(),
        ValueRef::HugeInt(v) => v.to_string(),
        ValueRef::UHugeInt(v) => v.to_string(),
        ValueRef::UTinyInt(v) => v.to_string(),
        ValueRef::USmallInt(v) => v.to_string(),
        ValueRef::UInt(v) => v.to_string(),
        ValueRef::UBigInt(v) => v.to_string(),
        ValueRef::Float(v) => format_float(v as f64),
        ValueRef::Double(v) => format_float(v),
        ValueRef::Decimal(v) => v.to_string(),
        ValueRef::Text(v) => String::from_utf8_lossy(v).into_owned(),
        ValueRef::Blob(v) => format!("<blob {} bytes>", v.len()),
        ValueRef::Geometry(v) => {
            super::wkt::from_wkb(v).unwrap_or_else(|| format!("<geometry {} bytes>", v.len()))
        }
        ValueRef::Date32(days) => format_date(days),
        ValueRef::Time64(unit, v) => format_time(unit, v),
        ValueRef::Timestamp(unit, v) => format_timestamp(unit, v),
        ValueRef::Interval {
            months,
            days,
            nanos,
        } => format_interval(months, days, nanos),
        _ => return None,
    })
}

/// Render a borrowed cell value. Scalars format straight from the borrow so
/// materializing a result set costs one allocation per cell; container types
/// fall through to the owning path, keeping nested formatting in one place.
pub fn value_ref_to_string(value: ValueRef<'_>) -> String {
    format_scalar_ref(value).unwrap_or_else(|| value_to_string(&Value::from(value)))
}

pub fn value_to_string(value: &Value) -> String {
    match value {
        Value::Text(v) => v.clone(),
        Value::Enum(v) => v.clone(),
        Value::List(values) | Value::Array(values) => {
            let inner: Vec<String> = values.iter().map(value_to_string).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Struct(values) => {
            let inner: Vec<String> = values
                .iter()
                .map(|(k, v)| format!("{k}: {}", value_to_string(v)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
        Value::Map(values) => {
            let inner: Vec<String> = values
                .iter()
                .map(|(k, v)| format!("{}: {}", value_to_string(k), value_to_string(v)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
        Value::Union(v) => value_to_string(v),
        other => format_scalar_ref(ValueRef::from(other)).unwrap_or_else(|| format!("{other:?}")),
    }
}

// Dates and timestamps are written field by field rather than through
// chrono's `format("%Y-…")`, which parses the pattern and allocates on every
// call: one allocation per cell instead of three, a third of the time. Years
// outside 0..=9999 keep chrono's rendering (a sign, more digits).
fn format_date(days: i32) -> String {
    use chrono::Datelike as _;
    match chrono::NaiveDate::from_num_days_from_ce_opt(days + 719_163) {
        Some(d) if (0..=9999).contains(&d.year()) => {
            format!("{:04}-{:02}-{:02}", d.year(), d.month(), d.day())
        }
        Some(d) => d.format("%Y-%m-%d").to_string(),
        None => format!("{days} days"),
    }
}

fn format_float(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        format!("{v:.1}")
    } else {
        format!("{v}")
    }
}

fn format_moment(t: chrono::DateTime<chrono::Utc>, sep: char) -> String {
    use chrono::{Datelike as _, Timelike as _};
    let base = if (0..=9999).contains(&t.year()) {
        format!(
            "{:04}-{:02}-{:02}{sep}{:02}:{:02}:{:02}",
            t.year(),
            t.month(),
            t.day(),
            t.hour(),
            t.minute(),
            t.second()
        )
    } else if sep == 'T' {
        t.format("%Y-%m-%dT%H:%M:%S").to_string()
    } else {
        t.format("%Y-%m-%d %H:%M:%S").to_string()
    };
    fraction(base, t.timestamp_subsec_nanos())
}

// A fraction of a second shows when there is one, as DuckDB prints it: a
// cell is also what a dashboard filter compares against, and a timestamp cut
// to whole seconds matched no row that had a fraction.
fn format_timestamp(unit: TimeUnit, v: i64) -> String {
    match moment(unit, v) {
        Some(t) => format_moment(t, ' '),
        None => v.to_string(),
    }
}

fn format_time(unit: TimeUnit, v: i64) -> String {
    let (secs, nanos) = split_seconds(unit, v);
    let h = secs.div_euclid(3600);
    let m = secs.div_euclid(60) % 60;
    let s = secs % 60;
    fraction(format!("{h:02}:{m:02}:{s:02}"), nanos)
}

/// An interval as DuckDB writes one (`CAST(… AS VARCHAR)`): `1 year 2
/// months 3 days 04:05:06.789`, each part only when it is not zero, the
/// time unbounded in hours and its fraction trimmed, and `00:00:00` for
/// nothing at all. DuckDB keeps microseconds; Arrow hands over nanoseconds.
fn format_interval(months: i32, days: i32, nanos: i64) -> String {
    let unit = |n: i64, one: &str| {
        if n.abs() == 1 {
            format!("{n} {one}")
        } else {
            format!("{n} {one}s")
        }
    };
    let mut parts = Vec::new();
    let (years, months) = (months / 12, months % 12);
    for (n, one) in [
        (years as i64, "year"),
        (months as i64, "month"),
        (days as i64, "day"),
    ] {
        if n != 0 {
            parts.push(unit(n, one));
        }
    }
    let micros = nanos / 1_000;
    if micros != 0 || parts.is_empty() {
        let sign = if micros < 0 { "-" } else { "" };
        let micros = micros.unsigned_abs();
        let seconds = micros / 1_000_000;
        let mut time = format!(
            "{sign}{:02}:{:02}:{:02}",
            seconds / 3_600,
            seconds / 60 % 60,
            seconds % 60
        );
        let fraction = micros % 1_000_000;
        if fraction != 0 {
            time.push_str(format!(".{fraction:06}").trim_end_matches('0'));
        }
        parts.push(time);
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use duckdb::Connection;

    use super::*;
    use crate::compute::query::{run_cli_of, run_of, CliColumn, ColumnKind, QueryOutcome};

    fn mem() -> Connection {
        Connection::open_in_memory_with_flags(crate::storage::duckdb_file::config().unwrap())
            .unwrap()
    }

    #[test]
    fn borrowed_and_owned_cell_formatting_agree() {
        let conn = mem();
        let outcome = run_of(
            &conn,
            "SELECT NULL AS a,
                    true AS b,
                    CAST(-7 AS TINYINT) AS c,
                    CAST(2 AS UBIGINT) AS d,
                    CAST(2.5 AS DOUBLE) AS e,
                    CAST(3 AS DOUBLE) AS f,
                    CAST(1.25 AS DECIMAL(5,2)) AS g,
                    'héllo' AS h,
                    DATE '2024-10-04' AS i,
                    TIMESTAMP '2024-10-04 07:08:09' AS j,
                    TIME '07:08:09' AS k,
                    INTERVAL 3 DAY AS l,
                    [1, 2] AS m,
                    {'x': 1} AS n,
                    MAP {'x': 1} AS o,
                    'abc'::BLOB AS p",
        )
        .unwrap();
        let QueryOutcome::Rows(result) = outcome else {
            panic!("expected rows");
        };
        assert_eq!(
            result.rows[0],
            [
                "NULL",
                "true",
                "-7",
                "2",
                "2.5",
                "3.0",
                "1.25",
                "héllo",
                "2024-10-04",
                "2024-10-04 07:08:09",
                "07:08:09",
                "3 days",
                "[1, 2]",
                "{x: 1}",
                "{x: 1}",
                "<blob 3 bytes>",
            ]
        );
        // Classifying an INTERVAL column used to panic before it ever got to
        // formatting, taking the query thread with it.
        assert_eq!(result.columns[11].kind, ColumnKind::Temporal);
        assert_eq!(result.columns[8].kind, ColumnKind::Temporal);
        assert_eq!(result.columns[6].kind, ColumnKind::Numeric);
        assert_eq!(result.columns[7].kind, ColumnKind::Text);
        assert_eq!(result.columns[1].kind, ColumnKind::Boolean);
    }

    /// An interval reads the way DuckDB itself writes one (`CAST(… AS
    /// VARCHAR)`, what its own shell shows): years, months and days in words,
    /// the time as `HH:MM:SS`, and a fraction only when there is one.
    #[test]
    fn intervals_render_as_duckdb_writes_them() {
        let conn = mem();
        for literal in [
            "INTERVAL 3 DAY",
            "INTERVAL 1 DAY",
            "INTERVAL '1 day 2 hours'",
            "INTERVAL 0 SECOND",
            "INTERVAL 90 MINUTE",
            "INTERVAL 36 HOUR",
            "INTERVAL 1 MONTH",
            "INTERVAL 14 MONTH",
            "INTERVAL 12 MONTH",
            "INTERVAL 1 YEAR",
            "INTERVAL '1 year 2 months 3 days 04:05:06.789'",
            "INTERVAL 1500 MILLISECOND",
            "INTERVAL 1 MICROSECOND",
            "INTERVAL '-1 day'",
            "INTERVAL '-2 hours'",
            "INTERVAL '-1 day -02:30:00'",
            "INTERVAL '1 day -02:00:00'",
            "INTERVAL '-14 months'",
            "INTERVAL '-1 month'",
            "INTERVAL '-1 year'",
            "INTERVAL '-0.5 seconds'",
            "INTERVAL 1000 HOUR",
            "TIMESTAMP '2026-09-02 10:00' - TIMESTAMP '2026-09-01 08:30'",
        ] {
            let QueryOutcome::Rows(ours) = run_of(&conn, &format!("SELECT {literal}")).unwrap()
            else {
                panic!("expected rows");
            };
            let duckdb: String = conn
                .query_row(&format!("SELECT CAST({literal} AS VARCHAR)"), [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(ours.rows[0][0], duckdb, "{literal}");
        }
    }

    #[test]
    fn values_format_as_expected() {
        assert_eq!(value_to_string(&Value::Null), "NULL");
        assert_eq!(value_to_string(&Value::Date32(20_000)), "2024-10-04");
        assert_eq!(
            value_to_string(&Value::Timestamp(TimeUnit::Microsecond, 0)),
            "1970-01-01 00:00:00"
        );
        // A fraction shows when there is one, trailing zeros trimmed.
        assert_eq!(
            value_to_string(&Value::Timestamp(TimeUnit::Microsecond, 500_000)),
            "1970-01-01 00:00:00.5"
        );
        assert_eq!(
            value_to_string(&Value::Time64(TimeUnit::Microsecond, 3_723_000_120)),
            "01:02:03.00012"
        );
        // Nanoseconds keep all nine digits; before 1970 the fraction still
        // counts forward from the second.
        assert_eq!(
            value_to_string(&Value::Timestamp(TimeUnit::Nanosecond, 1_000_000_001)),
            "1970-01-01 00:00:01.000000001"
        );
        assert_eq!(
            value_to_string(&Value::Timestamp(TimeUnit::Nanosecond, -1)),
            "1969-12-31 23:59:59.999999999"
        );
        assert_eq!(
            value_to_string(&Value::Time64(TimeUnit::Nanosecond, 3_723_000_000_005)),
            "01:02:03.000000005"
        );
        // Seconds past the year 2262, where a count of nanoseconds overflows.
        assert_eq!(
            value_to_string(&Value::Timestamp(TimeUnit::Second, 253_402_300_799)),
            "9999-12-31 23:59:59"
        );
    }

    /// Read back, an encoded cell says what the grid says — the two renderings
    /// of one value, not two opinions about it.
    #[test]
    fn plain_text_reads_encoded_cells_the_way_the_grid_shows_them() {
        let conn = mem();
        let result = run_cli_of(
            &conn,
            "SELECT NULL AS a,
                    true AS b,
                    CAST(-7 AS TINYINT) AS c,
                    CAST(2.5 AS DOUBLE) AS d,
                    CAST(1.25 AS DECIMAL(5,2)) AS e,
                    'héllo' AS f,
                    DATE '2024-10-04' AS g,
                    TIMESTAMP '2024-10-04 07:08:09' AS h,
                    TIME '07:08:09' AS i,
                    INTERVAL 3 DAY AS j,
                    [1, 2] AS k,
                    {'x': 1} AS l,
                    MAP {'x': 1} AS m",
            10,
        )
        .unwrap();
        let row: Vec<String> = result.rows[0].iter().map(plain_text).collect();
        assert_eq!(
            row,
            [
                "NULL",
                "true",
                "-7",
                "2.5",
                "1.25",
                "héllo",
                "2024-10-04",
                "2024-10-04 07:08:09",
                "07:08:09",
                "3 days",
                "[1, 2]",
                "{x: 1}",
                "{x: 1}",
            ]
        );
    }

    /// The digits the JSON contract exists to protect survive the readable
    /// rendering; nothing is rounded into a neighbour on the way to a document.
    #[test]
    fn plain_text_keeps_digits_json_kept() {
        assert_eq!(
            plain_text(
                &serde_json::json!({"encoding": "integer", "value": "170141183460469231731687303715884105727"})
            ),
            "170141183460469231731687303715884105727"
        );
        assert_eq!(
            plain_text(
                &serde_json::json!({"encoding": "decimal", "value": "1234567890.1234567890"})
            ),
            "1234567890.1234567890"
        );
        assert_eq!(
            plain_text(&serde_json::json!({"encoding": "float", "value": "-inf"})),
            "-inf"
        );
        assert_eq!(
            plain_text(&serde_json::json!(9_007_199_254_740_991i64)),
            "9007199254740991"
        );
        // A date is stored as a count of days, and a document is read by
        // someone who wants the date.
        assert_eq!(
            plain_text(&serde_json::json!({"encoding": "date", "unit": "Day", "value": "19783"})),
            "2024-03-01"
        );
        assert_eq!(
            plain_text(
                &serde_json::json!({"encoding": "timestamp", "unit": "Nanosecond", "value": "1709296496123456000"})
            ),
            "2024-03-01 12:34:56.123456"
        );
        // No fraction, because there is none — not a `.000000` that reads like
        // precision nobody asked for.
        assert_eq!(
            plain_text(
                &serde_json::json!({"encoding": "timestamp", "unit": "Second", "value": "1709296496"})
            ),
            "2024-03-01 12:34:56"
        );
        assert_eq!(
            plain_text(
                &serde_json::json!({"encoding": "time", "unit": "Microsecond", "value": "25536123456"})
            ),
            "07:05:36.123456"
        );
        assert_eq!(
            plain_text(&serde_json::json!({"encoding": "hex", "value": "00ff"})),
            "0x00ff"
        );
    }

    #[test]
    fn plain_text_elides_a_wall_but_not_a_value() {
        let long = "x".repeat(500);
        assert_eq!(plain_text(&serde_json::json!(long.clone())), long);
        let list: Vec<i64> = (0..200).collect();
        let rendered = plain_text(&serde_json::json!(list));
        assert!(rendered.ends_with('…'), "{rendered}");
        assert!(rendered.chars().count() <= CELL_CAP + 1, "{rendered}");
    }

    fn cli_result(
        columns: &[&str],
        rows: Vec<Vec<serde_json::Value>>,
        truncated: bool,
    ) -> CliResult {
        CliResult {
            columns: columns
                .iter()
                .map(|name| CliColumn {
                    name: (*name).to_string(),
                    arrow_type: "Utf8".to_string(),
                })
                .collect(),
            row_count: rows.len(),
            total_rows: rows.len() + usize::from(truncated),
            total_rows_exact: true,
            rows,
            truncated,
            elapsed_ms: 1,
            execution: crate::compute::execution::Execution::local(),
        }
    }

    #[test]
    fn markdown_escapes_the_cells_that_would_break_the_table() {
        let result = cli_result(
            &["a|b"],
            vec![
                vec![serde_json::json!("x|y")],
                vec![serde_json::json!("C:\\Users")],
                vec![serde_json::json!("a\\|b")],
                vec![serde_json::json!("one\ntwo")],
            ],
            false,
        );
        let text = format_markdown(&result);
        assert_eq!(
            text,
            "| a\\|b |\n\
             | --- |\n\
             | x\\|y |\n\
             | C:\\Users |\n\
             | a\\\\\\|b |\n\
             | one<br>two |\n"
        );
    }

    #[test]
    fn markdown_right_aligns_numbers() {
        let conn = mem();
        let result = run_cli_of(
            &conn,
            "SELECT 'a' AS name, 1 AS n, 2.5::DOUBLE AS f, 1.25::DECIMAL(5,2) AS d,              170141183460469231731687303715884105727::HUGEINT AS h, DATE '2024-01-01' AS day",
            10,
        )
        .unwrap();
        let text = format_markdown(&result);
        assert_eq!(
            text.lines().nth(1),
            Some("| --- | ---: | ---: | ---: | ---: | --- |"),
            "{text}"
        );
    }

    #[test]
    fn markdown_says_when_the_answer_is_not_the_whole_answer() {
        let empty = format_markdown(&cli_result(&["n"], vec![], false));
        assert_eq!(empty, "| n |\n| --- |\n_0 rows._\n");

        let truncated =
            format_markdown(&cli_result(&["n"], vec![vec![serde_json::json!(1)]], true));
        assert!(
            truncated.starts_with("| n |\n| --- |\n| 1 |\n"),
            "{truncated}"
        );
        assert!(
            truncated.contains("_Truncated at 1 of 2 rows"),
            "{truncated}"
        );

        // A statement that returned nothing to tabulate says so rather than
        // printing an empty header.
        assert_eq!(
            format_markdown(&cli_result(&[], vec![], false)),
            "_No columns were returned._\n"
        );
    }
}
