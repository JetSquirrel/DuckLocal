//! Standalone, reproducible performance benchmark suite for DuckLocal hot paths.
//!
//! Run all benchmarks in release mode (recommended for honest timings):
//! ```text
//! cargo test --release --test perf_benchmarks bench_ -- --nocapture --test-threads=1
//! ```
//!
//! Or run a single benchmark group:
//! ```text
//! cargo test --release --test perf_benchmarks bench_03 -- --nocapture --test-threads=1
//! ```

#![allow(dead_code, unused_imports, unused_variables, clippy::all)]

#[path = "../src/app.rs"]
mod app;
#[path = "../src/assets.rs"]
mod assets;
#[path = "../src/cli.rs"]
mod cli;
#[path = "../src/crash.rs"]
mod crash;
#[path = "../src/db.rs"]
mod db;
#[path = "../src/excel.rs"]
mod excel;
#[path = "../src/extensions.rs"]
mod extensions;
#[path = "../src/history.rs"]
mod history;
#[path = "../src/i18n.rs"]
mod i18n;
#[path = "../src/overview.rs"]
mod overview;
#[path = "../src/profile.rs"]
mod profile;
#[path = "../src/query.rs"]
mod query;
#[path = "../src/query_tabs.rs"]
mod query_tabs;
#[path = "../src/recents.rs"]
mod recents;
#[path = "../src/remote.rs"]
mod remote;
#[path = "../src/s3.rs"]
mod s3;
#[path = "../src/schema.rs"]
mod schema;
#[path = "../src/schema_cli.rs"]
mod schema_cli;
#[path = "../src/script.rs"]
mod script;
#[path = "../src/setup.rs"]
mod setup;
#[path = "../src/sources.rs"]
mod sources;
#[path = "../src/spec/mod.rs"]
mod spec;
#[path = "../src/state.rs"]
mod state;
#[path = "../src/storage.rs"]
mod storage;
#[path = "../src/ui/mod.rs"]
mod ui;
#[cfg(windows)]
#[path = "../src/windows.rs"]
mod windows;

use std::collections::HashMap;
use std::hint::black_box;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use duckdb::Connection;
use gpui_kit::component::table::ColumnSort;

/// Deterministic timing helper: runs `warmup` iterations (unmeasured), then
/// `iters` measured iterations, and reports min / median / mean in milliseconds.
fn bench<T>(name: &str, warmup: usize, iters: usize, mut f: impl FnMut() -> T) -> Duration {
    for _ in 0..warmup {
        black_box(f());
    }
    let mut samples = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t0 = Instant::now();
        black_box(f());
        samples.push(t0.elapsed());
    }
    samples.sort();
    let min = samples[0];
    let median = samples[samples.len() / 2];
    let mean = samples.iter().sum::<Duration>() / (samples.len() as u32);
    println!(
        "[BENCH] {name:<54} median={:>9.3} ms  min={:>9.3} ms  mean={:>9.3} ms  (n={iters})",
        median.as_secs_f64() * 1000.0,
        min.as_secs_f64() * 1000.0,
        mean.as_secs_f64() * 1000.0,
    );
    median
}

fn mem_conn() -> Connection {
    Connection::open_in_memory_with_flags(db::config().unwrap()).unwrap()
}

fn make_col(name: &str, kind: query::ColumnKind) -> query::ColumnMeta {
    query::ColumnMeta {
        name: name.to_string(),
        duck_type: format!("{kind:?}"),
        kind,
    }
}

fn make_plot(kind: &str, x: &str, y: Option<&str>, series: Option<&str>) -> spec::model::Plot {
    spec::model::Plot {
        name: "p".into(),
        kind: kind.into(),
        query: "q".into(),
        x: x.into(),
        y: y.map(str::to_string),
        series: series.map(str::to_string),
        title: None,
        lat: None,
        lng: None,
        color: None,
        size: None,
        size_scale: None,
        tooltip: None,
        value: None,
        note: None,
        tone: None,
        format: None,
        delta: None,
        delta_format: None,
        down_is_good: false,
        text: None,
        width: None,
        line: 1,
        col: 1,
        span: (0, 4),
        name_span: (6, 9),
    }
}

/// 1. SQL parse-only & read-only validation (`cli::validate_sql`, `spec::validate_query_sql`).
///
/// Called per query on every dashboard load, filter click, `ducklocal check`,
/// and `ducklocal lsp --database` keystroke.
#[test]
fn bench_01_sql_validation() {
    let queries: Vec<String> = (0..10)
        .map(|i| {
            format!(
                "SELECT date_trunc('day', ts) AS day, region, sum(amount) AS total_{i} \
                 FROM orders WHERE $region AND amount > {i} GROUP BY 1, 2 ORDER BY 1"
            )
        })
        .collect();
    let plain_queries: Vec<String> = (0..10)
        .map(|i| {
            format!(
                "SELECT date_trunc('day', ts) AS day, region, sum(amount) AS total_{i} \
                 FROM orders WHERE region = 'north' AND amount > {i} GROUP BY 1, 2 ORDER BY 1"
            )
        })
        .collect();

    bench("01a cli::validate_sql x10 queries", 1, 5, || {
        for q in &plain_queries {
            cli::validate_sql(q).unwrap();
        }
    });

    bench("01b spec::validate_query_sql x10 queries", 1, 5, || {
        for q in &queries {
            spec::validate_query_sql(q).unwrap();
        }
    });
}

/// 2. Column profiling (`profile::run`) on a wide 40-column x 50,000-row table.
#[test]
fn bench_02_profile_wide_table() {
    let conn = mem_conn();
    let mut cols = Vec::new();
    for c in 0..40 {
        let expr = match c % 4 {
            0 => format!("(i * {} + {}) AS int_{c}", c + 1, c),
            1 => format!("((i % 997) * 1.25 + {c}.5)::DOUBLE AS dbl_{c}"),
            2 => format!(
                "CASE WHEN i % 50 = 0 THEN 'NA' ELSE CAST((i % 200) AS VARCHAR) END AS txt_{c}"
            ),
            _ => format!("DATE '2024-01-01' + ((i + {c}) % 365)::INT AS dt_{c}"),
        };
        cols.push(expr);
    }
    conn.execute_batch(&format!(
        "CREATE TABLE wide_profile AS SELECT {} FROM range(50000) t(i)",
        cols.join(", ")
    ))
    .unwrap();

    bench("02a profile::run table (40 cols x 50k rows)", 1, 3, || {
        profile::run(&conn, "wide_profile", "wide_profile").unwrap()
    });

    // Also benchmark profiling a CSV file directly (`ducklocal schema file.csv --stats`):
    // each UNION ALL branch re-parses the CSV file on disk.
    let csv_path =
        std::env::temp_dir().join(format!("ducklocal_perf_profile_{}.csv", std::process::id()));
    let _ = std::fs::remove_file(&csv_path);
    let csv_escaped = csv_path.to_string_lossy().replace('\'', "''");
    conn.execute_batch(&format!(
        "COPY (SELECT * FROM wide_profile LIMIT 20000) TO '{csv_escaped}' (HEADER, DELIMITER ',')"
    ))
    .unwrap();
    let csv_rel = format!("read_csv_auto('{csv_escaped}')");
    bench("02b profile::run CSV (40 cols x 20k rows)", 0, 2, || {
        profile::run(&conn, &csv_escaped, &csv_rel).unwrap()
    });
    let _ = std::fs::remove_file(&csv_path);
}

/// 3. Results table sorting (`ui::results::sorted_rows`) on 100k rows.
#[test]
fn bench_03_results_sort() {
    let mut state: u64 = 0x1234_5678_9abc_def0;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let n = 100_000usize;
    let mut rows = Vec::with_capacity(n);
    for i in 0..n {
        let r = next_u64();
        let num = if i % 200 == 0 {
            "NULL".to_string()
        } else {
            format!("{:.2}", (r % 1_000_000) as f64 / 100.0)
        };
        let txt = format!("region_{:03}_item_{:06}", r % 50, (r >> 8) % 500_000);
        rows.push(vec![i.to_string(), num, txt]);
    }
    let result = query::QueryResult {
        columns: vec![
            make_col("id", query::ColumnKind::Numeric),
            make_col("amount", query::ColumnKind::Numeric),
            make_col("label", query::ColumnKind::Text),
        ],
        rows,
        elapsed_ms: 0,
        truncated: false,
    };

    bench("03a results::sorted_rows numeric (100k rows)", 1, 5, || {
        ui::results::sorted_rows(&result, 1, ColumnSort::Ascending)
    });

    bench("03b results::sorted_rows text (100k rows)", 1, 5, || {
        ui::results::sorted_rows(&result, 2, ColumnSort::Ascending)
    });
}

/// 4. Results table filtering (`ui::results::filter_row_indices_probe`) on 100k x 8 rows.
#[test]
fn bench_04_results_filter() {
    let n = 100_000usize;
    let ascii_rows: Vec<Vec<String>> = (0..n)
        .map(|i| {
            vec![
                i.to_string(),
                format!("label_{}", i % 997),
                format!("{:.2}", i as f64 * 1.5),
                if i % 7 == 0 { "true" } else { "false" }.to_string(),
                format!("2024-01-{:02}", (i % 28) + 1),
                format!("city_{}", i % 31),
                (i % 1000).to_string(),
                format!("note text for row {i}"),
            ]
        })
        .collect();

    let unicode_rows: Vec<Vec<String>> = (0..n)
        .map(|i| {
            let city = match i % 5 {
                0 => "北京",
                1 => "上海",
                2 => "深圳",
                3 => "杭州",
                _ => "成都",
            };
            vec![
                i.to_string(),
                format!("商品_编号_{}", i % 997),
                format!("{:.2}", i as f64 * 1.5),
                if i % 7 == 0 { "true" } else { "false" }.to_string(),
                format!("2024-01-{:02}", (i % 28) + 1),
                format!("{city}_仓库_{}", i % 31),
                (i % 1000).to_string(),
                format!("订单备注_order_{i}_详情"),
            ]
        })
        .collect();

    bench(
        "04a results::filter ASCII table (100k x 8, 'city_7')",
        1,
        5,
        || {
            let hits = ui::results::filter_row_indices_probe(&ascii_rows, "city_7").unwrap();
            assert!(!hits.is_empty());
            hits.len()
        },
    );

    bench(
        "04b results::filter Unicode table (100k x 8, 'order_999')",
        1,
        5,
        || {
            let hits = ui::results::filter_row_indices_probe(&unicode_rows, "order_999").unwrap();
            assert!(!hits.is_empty());
            hits.len()
        },
    );

    bench(
        "04c results::filter Unicode table (100k x 8, '上海_仓库_7')",
        1,
        5,
        || {
            let hits = ui::results::filter_row_indices_probe(&unicode_rows, "上海_仓库_7").unwrap();
            assert!(!hits.is_empty());
            hits.len()
        },
    );
}

/// 5. Query row materialization, CLI JSON encoding, and Markdown formatting.
#[test]
fn bench_05_query_materialization_and_export() {
    let conn = mem_conn();
    conn.execute_batch(
        "CREATE TABLE mixed_100k AS
         SELECT i AS id,
                'label_' || (i % 997) AS name,
                i * 1.5 AS amount,
                (i % 7 = 0) AS flag,
                DATE '2020-01-01' + (i % 2000)::INT AS d,
                TIMESTAMP '2020-01-01 00:00:00' + to_microseconds(i * 1_000_123) AS ts,
                'city_' || (i % 31) AS city,
                'note | text for row ' || i AS note
         FROM range(100000) t(i)",
    )
    .unwrap();

    bench("05a query::run_of mixed (100k x 8)", 1, 3, || {
        query::run_of(&conn, "SELECT * FROM mixed_100k").unwrap()
    });

    bench(
        "05b query::run_of temporal w/ frac (100k x 6)",
        1,
        3,
        || {
            query::run_of(
            &conn,
            "SELECT d, ts, TIME '00:00:00' + to_microseconds((id % 86400) * 1_000_000 + 123456) AS tm,
                    d AS d2, ts AS ts2, tm AS tm2
             FROM mixed_100k",
        )
        .unwrap()
        },
    );

    let cli_res = {
        let mut last = None;
        bench(
            "05c query::run_cli_of mixed+frac ts (20k x 8)",
            1,
            5,
            || {
                let r = query::run_cli_of(&conn, "SELECT * FROM mixed_100k", 20_000).unwrap();
                let count = r.row_count;
                last = Some(r);
                count
            },
        );
        last.unwrap()
    };

    bench("05d query::format_markdown (20k x 8)", 1, 5, || {
        query::format_markdown(&cli_res).len()
    });
}

/// 6. `.dash` lexer, parser, validator, filter placeholders, and completion.
#[test]
fn bench_06_dash_spec_pipeline() {
    // 6a: Long single-line list (exposes O(L^2) `col_at` in `syntax::lex`).
    let mut long_line =
        String::from("plot \"wide\" {\n  type = \"map\"\n  query = query.q\n  tooltip = [");
    for i in 0..2_500 {
        if i > 0 {
            long_line.push_str(", ");
        }
        long_line.push_str(&format!("col_{i}"));
    }
    long_line.push_str("]\n}\n");

    bench(
        "06a spec::syntax::lex long line (2500 list items)",
        1,
        5,
        || spec::syntax::lex(&long_line).unwrap().len(),
    );

    // 6b: Large realistic multi-block dashboard (50 queries, 50 plots, 10 filters).
    let mut dash = String::new();
    for s in 0..5 {
        dash.push_str(&format!(
            "source \"src_{s}\" {{\n  path = \"data/part_{s}.parquet\"\n}}\n\n"
        ));
    }
    for i in 0..50 {
        let f = i % 10;
        let s = i % 5;
        dash.push_str(&format!(
            "query \"q_{i}\" {{\n  sql = <<SQL\n    SELECT day, region, sum(val) AS metric_{i}\n    FROM src_{s}\n    WHERE $f_{f} AND val > {i}\n    GROUP BY 1, 2\n    ORDER BY 1\n  SQL\n}}\n\n"
        ));
        dash.push_str(&format!(
            "plot \"p_{i}\" {{\n  type = \"bar\"\n  query = query.q_{i}\n  x = day\n  y = metric_{i}\n  series = region\n  title = \"Metric {i}\"\n}}\n\n"
        ));
    }
    for f in 0..10 {
        dash.push_str(&format!(
            "filter \"f_{f}\" {{\n  plot = plot.p_{f}\n  column = region\n}}\n\n"
        ));
    }
    let total_lines = dash.lines().count();

    bench("06b spec::syntax::parse (50q/50p/10f)", 2, 20, || {
        spec::syntax::parse(&dash).unwrap().blocks.len()
    });

    let parsed = spec::syntax::parse(&dash).unwrap();
    bench("06c spec::model::validate (50q/50p/10f)", 2, 20, || {
        spec::model::validate(&parsed).unwrap().plots.len()
    });

    bench(
        "06d spec::complete::complete at end of large file",
        2,
        20,
        || spec::complete::complete(&dash, total_lines.saturating_sub(2), 12).len(),
    );

    let big_sql = "SELECT a, b, 'ignored $x', /* /* nested $y */ */ c FROM src_0 WHERE $f_0 AND $f_1 AND d = 'ok'\n"
        .repeat(500);
    bench("06e spec::filter::placeholders (45KB SQL)", 2, 20, || {
        spec::filter::placeholders(&big_sql).len()
    });
}

/// 7. Dashboard `spec::prepare::prepare` and results `ChartData::prepare` / `pie_slices`.
#[test]
fn bench_07_plot_and_chart_prepare() {
    // 7a: Bar plot over 100k unique categories (truncates to MAX_BARS = 200).
    let bar_result = query::QueryResult {
        columns: vec![
            make_col("x", query::ColumnKind::Text),
            make_col("y", query::ColumnKind::Numeric),
        ],
        rows: (0..100_000)
            .map(|i| vec![format!("category_{i:06}"), format!("{}.5", i % 1000)])
            .collect(),
        elapsed_ms: 0,
        truncated: false,
    };
    let bar_plot = make_plot("bar", "x", Some("y"), None);
    bench(
        "07a spec::prepare bar (100k unique bands -> 200)",
        1,
        5,
        || {
            let p = spec::prepare::prepare(&bar_plot, Some(&Ok::<_, String>(&bar_result)));
            assert_eq!(p.points.len(), 200);
            p.points.len()
        },
    );

    // 7b: Multi-series line plot (100k rows = 10k timestamps x 10 series -> downsampled to 1500).
    let line_result = query::QueryResult {
        columns: vec![
            make_col("ts", query::ColumnKind::Temporal),
            make_col("svc", query::ColumnKind::Text),
            make_col("val", query::ColumnKind::Numeric),
        ],
        rows: (0..100_000)
            .map(|i| {
                let t = i / 10;
                let s = i % 10;
                vec![
                    format!(
                        "2026-08-{:02} {:02}:{:02}:00",
                        1 + (t / 1440) % 28,
                        (t / 60) % 24,
                        t % 60
                    ),
                    format!("service_{s}"),
                    format!("{:.2}", (i % 500) as f64 * 1.1),
                ]
            })
            .collect(),
        elapsed_ms: 0,
        truncated: false,
    };
    let line_plot = make_plot("line", "ts", Some("val"), Some("svc"));
    bench(
        "07b spec::prepare line (100k rows, 10 series)",
        1,
        5,
        || {
            let p = spec::prepare::prepare(&line_plot, Some(&Ok::<_, String>(&line_result)));
            assert!(p.points.len() <= 1500);
            p.points.len()
        },
    );

    // 7c: Numeric scatter plot (100k rows, 6 series -> thinned to 4000).
    let scatter_result = query::QueryResult {
        columns: vec![
            make_col("x", query::ColumnKind::Numeric),
            make_col("y", query::ColumnKind::Numeric),
            make_col("grp", query::ColumnKind::Text),
        ],
        rows: (0..100_000)
            .map(|i| {
                vec![
                    format!("{:.2}", ((i * 7919) % 100_000) as f64 * 0.1),
                    format!("{:.2}", ((i * 6271) % 100_000) as f64 * 0.2),
                    format!("group_{}", i % 6),
                ]
            })
            .collect(),
        elapsed_ms: 0,
        truncated: false,
    };
    let scatter_plot = make_plot("scatter", "x", Some("y"), Some("grp"));
    bench(
        "07c spec::prepare scatter (100k rows, 6 series)",
        1,
        5,
        || {
            let p = spec::prepare::prepare(&scatter_plot, Some(&Ok::<_, String>(&scatter_result)));
            assert!(p.points.len() <= 4000);
            p.points.len()
        },
    );

    // 7d: Results ChartData::prepare on 100k x 8 time series.
    let ts_result = query::QueryResult {
        columns: vec![
            make_col("ts", query::ColumnKind::Temporal),
            make_col("m0", query::ColumnKind::Numeric),
            make_col("m1", query::ColumnKind::Numeric),
            make_col("m2", query::ColumnKind::Numeric),
            make_col("m3", query::ColumnKind::Numeric),
            make_col("m4", query::ColumnKind::Numeric),
            make_col("m5", query::ColumnKind::Numeric),
            make_col("m6", query::ColumnKind::Numeric),
            make_col("m7", query::ColumnKind::Numeric),
        ],
        rows: (0..100_000)
            .map(|i| {
                vec![
                    format!(
                        "2026-08-19 {:02}:{:02}:{:02}",
                        (i / 3600) % 24,
                        (i / 60) % 60,
                        i % 60
                    ),
                    format!("{:.1}", (i % 100) as f64),
                    format!("{:.1}", ((i + 10) % 100) as f64),
                    format!("{:.1}", ((i + 20) % 100) as f64),
                    format!("{:.1}", ((i + 30) % 100) as f64),
                    format!("{:.1}", ((i + 40) % 100) as f64),
                    format!("{:.1}", ((i + 50) % 100) as f64),
                    format!("{:.1}", ((i + 60) % 100) as f64),
                    format!("{:.1}", ((i + 70) % 100) as f64),
                ]
            })
            .collect(),
        elapsed_ms: 0,
        truncated: false,
    };
    bench(
        "07d ChartData::prepare time series (100k x 8)",
        1,
        5,
        || ui::chart::ChartData::prepare(&ts_result).is_plottable(),
    );

    // 7e: pie_slices over 50,000 points.
    let pie_points: Vec<Arc<spec::prepare::PlotPoint>> = (0..50_000)
        .map(|i| {
            Arc::new(spec::prepare::PlotPoint {
                band: format!("slice_{i:05}").into(),
                label: "".into(),
                values: vec![((i * 7919) % 50_000 + 1) as f64],
                present: vec![true],
                ix: i,
            })
        })
        .collect();
    bench("07e chart::pie_slices (50k points -> top 8)", 1, 10, || {
        let (slices, _) = ui::chart::pie_slices(&pie_points);
        assert_eq!(slices.len(), 8);
        slices.len()
    });
}

/// 8. Geo detection and build (`ui::geo::GeoData::detect`, `from_columns`).
#[test]
fn bench_08_geo_build() {
    let n = 50_000usize;
    let mut rows = Vec::with_capacity(n);
    for i in 0..n {
        let (lat, lng) = if i < 5 {
            (-80.0 - i as f64 * 0.2, 170.0)
        } else {
            (
                35.0 + ((i * 7919) % 10_000) as f64 / 1000.0,
                110.0 + ((i * 6271) % 10_000) as f64 / 1000.0,
            )
        };
        rows.push(vec![
            format!("station_{i}"),
            format!("cat_{}", i % 10),
            format!("{lat:.5}"),
            format!("{lng:.5}"),
            format!("{}", (i % 10_000) + 1),
            format!("{:.2}", (i % 500) as f64 * 1.3),
        ]);
    }
    let result = query::QueryResult {
        columns: vec![
            make_col("name", query::ColumnKind::Text),
            make_col("category", query::ColumnKind::Text),
            make_col("lat", query::ColumnKind::Numeric),
            make_col("lng", query::ColumnKind::Numeric),
            make_col("volume", query::ColumnKind::Numeric),
            make_col("score", query::ColumnKind::Numeric),
        ],
        rows,
        elapsed_ms: 0,
        truncated: false,
    };

    bench("08a GeoData::detect (50k rows -> 20k cap)", 1, 5, || {
        ui::geo::GeoData::detect(&result).unwrap().point_count()
    });

    let style = ui::geo::MapStyle {
        color: Some(1),
        size: Some((4, ui::geo::SizeScale::Sqrt)),
        tooltip: None,
    };
    bench("08b GeoData::from_columns sized (50k rows)", 1, 5, || {
        ui::geo::GeoData::from_columns(&result, 2, 3, &style).point_count()
    });
}

/// 9. Excel workbook multi-sheet import (`db::attach_data_file_of` / `excel::attach_sheet`).
#[test]
fn bench_09_excel_import() {
    let path =
        std::env::temp_dir().join(format!("ducklocal_perf_bench_{}.xlsx", std::process::id()));
    let _ = std::fs::remove_file(&path);
    {
        let mut book = rust_xlsxwriter::Workbook::new();
        for s in 0..4 {
            let sheet = book.add_worksheet().set_name(&format!("Sheet{s}")).unwrap();
            for (c, h) in ["id", "amount", "flag", "name", "city", "score"]
                .iter()
                .enumerate()
            {
                sheet.write_string(0, c as u16, *h).unwrap();
            }
            for r in 1..=5_000u32 {
                sheet.write_number(r, 0, r as f64).unwrap();
                sheet.write_number(r, 1, (r as f64) * 1.25).unwrap();
                sheet.write_boolean(r, 2, r % 2 == 0).unwrap();
                sheet.write_string(r, 3, &format!("item_{r}")).unwrap();
                sheet
                    .write_string(r, 4, &format!("city_{}", r % 20))
                    .unwrap();
                sheet.write_number(r, 5, (r % 100) as f64).unwrap();
            }
        }
        book.save(&path).unwrap();
    }
    let path_str = path.to_string_lossy().to_string();

    bench(
        "09a db::attach_data_file_of (4 sheets x 5k rows)",
        0,
        3,
        || {
            let conn = mem_conn();
            db::attach_data_file_of(&conn, &path_str).unwrap().len()
        },
    );

    let _ = std::fs::remove_file(&path);
}

/// 10. SQL script splitting, completion, duplicate_titles, and catalog load.
#[test]
fn bench_10_script_completion_and_misc() {
    // 10a: SQL script splitting on 5,000 statements (~350 KB).
    let mut big_script = String::with_capacity(400_000);
    for i in 0..5_000 {
        big_script.push_str(&format!(
            "-- comment {i}\nSELECT 'a;b''c', E'x\\'y;z', /* /* nested; */ */ {i} AS col_{i} FROM t_{};\n",
            i % 50
        ));
    }
    bench("10a script::split (5k statements, ~350KB)", 2, 20, || {
        let pieces = script::split(&big_script);
        assert_eq!(pieces.len(), 5_000);
        pieces.len()
    });

    // 10b: SQL completion over a 1,000-table x 10-column catalog.
    let catalog = vec![schema::DatabaseInfo {
        name: "warehouse".into(),
        path: None,
        kind: "duckdb".into(),
        read_only: false,
        tables: (0..1_000)
            .map(|t| schema::TableInfo {
                database: "warehouse".into(),
                schema: "main".into(),
                name: format!("table_{t:04}"),
                kind: schema::NodeKind::Table,
                estimated_rows: Some(1000),
                columns: (0..10)
                    .map(|c| schema::ColumnInfo {
                        name: format!("col_{t:04}_{c}"),
                        data_type: "BIGINT".into(),
                    })
                    .collect(),
            })
            .collect(),
    }];
    bench(
        "10b completion::collect_candidates (1k tbls, miss)",
        2,
        50,
        || ui::completion::collect_candidates(&catalog, "zzz").len(),
    );
    bench(
        "10c completion::collect_candidates (1k tbls, hit)",
        2,
        50,
        || ui::completion::collect_candidates(&catalog, "table_09").len(),
    );

    // 10d: workspace::duplicate_titles (O(N^2) Vec::contains on 5,000 items).
    let titles: Vec<String> = (0..5_000)
        .map(|i| format!("dashboard_{}", i % 4_500))
        .collect();
    bench("10d workspace::duplicate_titles (5k items)", 1, 10, || {
        ui::workspace::duplicate_titles(titles.iter().map(String::as_str)).len()
    });

    // 10e: SQL source expansion with 20 sources on large SQL.
    let sources: Vec<spec::model::Source> = (0..20)
        .map(|i| spec::model::Source {
            name: format!("source_table_{i}"),
            path: format!("data/part_{i}.parquet"),
            line: i + 1,
            name_span: (0, 5),
        })
        .collect();
    let sql = format!(
        "SELECT * FROM source_table_19 WHERE {}",
        (0..500)
            .map(|i| format!("col_{i} > {i}"))
            .collect::<Vec<_>>()
            .join(" AND ")
    );
    bench(
        "10e spec::source::expand (20 sources, 500 predicates)",
        2,
        50,
        || spec::source::expand(&sql, &sources, Path::new(".")).len(),
    );
}

/// 11. Secondary UI & LSP hot paths: LineIndex position lookup, LSP diagnose,
/// and `spec::plot::one_year`.
#[test]
fn bench_11_secondary_ui_and_lsp() {
    // Build a 1,500-line `.dash` file with 50 queries & 50 plots.
    let mut big_dash = String::with_capacity(64_000);
    for i in 0..50 {
        big_dash.push_str(&format!(
            "query \"q_{i}\" {{\n  sql = <<SQL\n    SELECT i, i * 2 AS v FROM range(100) t(i)\n  SQL\n}}\n"
        ));
    }
    for i in 0..50 {
        big_dash.push_str(&format!(
            "plot \"p_{i}\" {{\n  type = \"line\"\n  query = query.q_{i}\n  x = i\n  y = v\n}}\n"
        ));
    }
    let offsets: Vec<usize> = (0..500)
        .map(|i| (i * (big_dash.len() / 500)).min(big_dash.len()))
        .collect();
    bench(
        "11a spec::lsp::LineIndex::position_of (500 offsets)",
        2,
        50,
        || {
            let index = spec::lsp::LineIndex::new(&big_dash);
            offsets
                .iter()
                .map(|&off| index.position_of(&big_dash, off).line as usize)
                .sum::<usize>()
        },
    );

    let lines = spec::lsp::LineIndex::new(&big_dash);
    bench(
        "11b spec::lsp::diagnose (50q/50p w/ SQL check)",
        1,
        5,
        || spec::lsp::diagnose(&big_dash, &lines, Some(Path::new("dummy.duckdb"))).len(),
    );

    let points: Vec<Arc<spec::prepare::PlotPoint>> = (0..1_500)
        .map(|i| {
            Arc::new(spec::prepare::PlotPoint {
                band: format!("2026-{:02}-{:02}", (i % 12) + 1, (i % 28) + 1).into(),
                label: "1".into(),
                values: vec![i as f64],
                present: vec![true],
                ix: i,
            })
        })
        .collect();
    bench(
        "11c spec::plot::one_year (1500 date points)",
        5,
        100,
        || spec::plot::one_year(&points),
    );
}
