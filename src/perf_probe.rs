//! Performance probe harness (test-only).
//!
//! Reports wall time (and, with `--features perf-probe`, allocation count and
//! allocated bytes) for the paths that scale with result-set size or catalog
//! size. The counting global allocator is opt-in behind `--features perf-probe`
//! so regular `cargo test` runs do not replace the global allocator or race on
//! shared counters, and the heavy assertion-less benchmarks are `#[ignore]`.
//!
//! Run one probe at a time so the numbers are not interleaved:
//!
//! ```text
//! cargo test --release --features perf-probe perf_a -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Probes: A row materialization, B result filter, C catalog load,
//! D chart data, E completion candidates.

use std::time::Instant;

#[cfg(all(feature = "perf-probe", not(feature = "hotpath-alloc")))]
mod alloc_counter {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::sync::atomic::{AtomicU64, Ordering};

    static ALLOCS: AtomicU64 = AtomicU64::new(0);
    static BYTES: AtomicU64 = AtomicU64::new(0);

    struct Counting;

    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            ALLOCS.fetch_add(1, Ordering::Relaxed);
            BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            ALLOCS.fetch_add(1, Ordering::Relaxed);
            BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
            unsafe { System.realloc(ptr, layout, new_size) }
        }
    }

    #[global_allocator]
    static GLOBAL: Counting = Counting;

    pub fn snapshot() -> (u64, u64) {
        (
            ALLOCS.load(Ordering::Relaxed),
            BYTES.load(Ordering::Relaxed),
        )
    }
}

/// Time a closure and report allocations made inside it (when built with
/// `--features perf-probe`).
fn probe<T>(name: &str, f: impl FnOnce() -> T) -> T {
    #[cfg(all(feature = "perf-probe", not(feature = "hotpath-alloc")))]
    let (a0, b0) = alloc_counter::snapshot();
    let t = Instant::now();
    let out = f();
    let dt = t.elapsed();
    #[cfg(all(feature = "perf-probe", not(feature = "hotpath-alloc")))]
    {
        let (a1, b1) = alloc_counter::snapshot();
        let allocs = a1 - a0;
        let bytes = b1 - b0;
        println!(
            "{name:<44} {:>9.2} ms  {:>12} allocs  {:>10.2} MB",
            dt.as_secs_f64() * 1000.0,
            allocs,
            bytes as f64 / 1e6
        );
    }
    #[cfg(not(all(feature = "perf-probe", not(feature = "hotpath-alloc"))))]
    println!("{name:<44} {:>9.2} ms", dt.as_secs_f64() * 1000.0);
    out
}

const ROWS: usize = 100_000;

#[test]
fn perf_g_capped_chart_allocations() {
    let conn = duckdb::Connection::open_in_memory().unwrap();
    let crate::query::QueryOutcome::Rows(result) = crate::query::run_of(
        &conn,
        "SELECT 'city-' || i AS label, i AS value FROM range(100000) t(i)",
    )
    .unwrap() else {
        panic!()
    };
    let (baseline, old_count) = probe("G1 baseline: allocate every category", || {
        crate::ui::chart::collect_plot_rows(&result, &[1], usize::MAX)
    });
    let (capped, new_count) = probe("G2 capped: retain 200 categories", || {
        crate::ui::chart::collect_plot_rows(&result, &[1], 200)
    });
    assert_eq!(old_count, new_count);
    assert_eq!(capped.len(), 200);
    assert_eq!(baseline[..200], capped);
}

#[test]
fn perf_h_long_text_column_fit() {
    use unicode_width::UnicodeWidthStr;
    let rows = vec![vec!["x".repeat(100_000)]; 200];
    let baseline = probe("H1 baseline: measure all sampled cells", || {
        let cols = rows
            .iter()
            .map(|row| row[0].as_str().width())
            .max()
            .unwrap();
        (cols as f32 * 9.6 + 20.).clamp(80., 360.)
    });
    let fitted = probe("H2 capped: stop when column is full", || {
        crate::ui::results::fit_column_width("text", &rows, 0, 0.)
    });
    assert_eq!(baseline, fitted);
}

fn wide_table(conn: &duckdb::Connection) {
    conn.execute_batch(&format!(
        "CREATE TABLE wide AS
         SELECT i AS id,
                'label_' || (i % 997) AS name,
                i * 1.5 AS amount,
                (i % 7 = 0) AS flag,
                DATE '2020-01-01' + INTERVAL (i % 900) DAY AS d,
                'city_' || (i % 31) AS city,
                i % 1000 AS bucket,
                'note text for row ' || i AS note
         FROM range({ROWS}) t(i)"
    ))
    .unwrap();
}

#[test]
#[ignore = "perf probe benchmark; run with --features perf-probe -- --ignored --nocapture --test-threads=1"]
fn perf_a_row_materialization() {
    let conn = duckdb::Connection::open_in_memory().unwrap();
    probe("A0 create 100k x 8 table", || wide_table(&conn));
    let outcome = probe("A1 run_of: materialize 100k x 8", || {
        crate::query::run_of(&conn, "SELECT * FROM wide").unwrap()
    });
    let crate::query::QueryOutcome::Rows(result) = outcome else {
        panic!()
    };
    println!(
        "   -> {} rows x {} cols",
        result.rows.len(),
        result.columns.len()
    );

    // Baselines, kept for reference: the row-set copies that the delegate and
    // the chart panel used to make. Both are now `Rc` handles, so nothing in
    // the app pays these any more.
    probe("A2 baseline: rows.clone() (was per result)", || {
        result.rows.clone()
    });
    probe("A3 baseline: QueryResult.clone() (was per frame)", || {
        result.clone()
    });
}

#[test]
#[ignore = "perf probe benchmark; run with --features perf-probe -- --ignored --nocapture --test-threads=1"]
fn perf_a_temporal_cells() {
    // Dates and timestamps are formatted per cell; at the cell cap that is
    // up to 2M calls, so the formatter's own cost shows directly.
    let conn = duckdb::Connection::open_in_memory().unwrap();
    probe("A4 run_of: 100k x (date, timestamp, time) x 4", || {
        crate::query::run_of(
            &conn,
            "SELECT DATE '2020-01-01' + (i % 2000)::INT AS d1,
                    TIMESTAMP '2020-01-01' + to_seconds(i) AS t1,
                    TIME '00:00:00' + to_seconds(i % 86400) AS h1,
                    d1 AS d2, t1 AS t2, h1 AS h2, d1 AS d3, t1 AS t3,
                    h1 AS h3, d1 AS d4, t1 AS t4, h1 AS h4
             FROM range(100000) t(i)",
        )
        .unwrap()
    });
}

#[test]
#[ignore = "perf probe benchmark; run with --features perf-probe -- --ignored --nocapture --test-threads=1"]
fn perf_b_filter() {
    let conn = duckdb::Connection::open_in_memory().unwrap();
    wide_table(&conn);
    let crate::query::QueryOutcome::Rows(result) =
        crate::query::run_of(&conn, "SELECT * FROM wide").unwrap()
    else {
        panic!()
    };
    let hits = probe("B1 filter_row_indices('city_7')", || {
        crate::ui::results::filter_row_indices_probe(&result.rows, "city_7")
    });
    println!("   -> {:?} matches", hits.map(|h| h.len()));
}

#[test]
#[ignore = "perf probe benchmark; run with --features perf-probe -- --ignored --nocapture --test-threads=1"]
fn perf_c_catalog() {
    let conn = duckdb::Connection::open_in_memory().unwrap();
    probe("C0 create 300 tables x 8 cols", || {
        for i in 0..300 {
            conn.execute_batch(&format!(
                "CREATE TABLE t{i}(a INT, b VARCHAR, c DOUBLE, d BOOLEAN, e DATE, f VARCHAR, g INT, h VARCHAR)"
            ))
            .unwrap();
        }
    });
    let catalog = probe("C1 load_catalog_of", || {
        crate::schema::load_catalog_of(&conn).unwrap()
    });
    let tables: usize = catalog.iter().map(|d| d.tables.len()).sum();
    let cols: usize = catalog
        .iter()
        .flat_map(|d| d.tables.iter())
        .map(|t| t.columns.len())
        .sum();
    println!("   -> {tables} tables, {cols} columns");
    probe("C2 catalog.clone() (rebuild_tree)", || catalog.clone());
}

#[test]
#[ignore = "perf probe benchmark; run with --features perf-probe -- --ignored --nocapture --test-threads=1"]
fn perf_d_chart_build() {
    let conn = duckdb::Connection::open_in_memory().unwrap();
    wide_table(&conn);
    let crate::query::QueryOutcome::Rows(result) =
        crate::query::run_of(&conn, "SELECT d, amount, bucket FROM wide").unwrap()
    else {
        panic!()
    };
    let data = probe("D1 ChartData::prepare (once per result)", || {
        crate::ui::chart::ChartData::prepare(&result)
    });
    // Repeated to show what each frame in the chart tab actually costs now.
    for _ in 0..3 {
        probe("D2 per-frame handoff to the chart", || {
            data.clone_rows_for_probe()
        });
    }
}

#[test]
#[ignore = "perf probe benchmark; run with --features perf-probe -- --ignored --nocapture --test-threads=1"]
fn perf_e_completion_candidates() {
    let conn = duckdb::Connection::open_in_memory().unwrap();
    for i in 0..300 {
        conn.execute_batch(&format!(
            "CREATE TABLE t{i}(a INT, b VARCHAR, c DOUBLE, d BOOLEAN, e DATE, f VARCHAR, g INT, h VARCHAR)"
        ))
        .unwrap();
    }
    let catalog = crate::schema::load_catalog_of(&conn).unwrap();
    let n = probe("E1 completion candidates per keystroke", || {
        crate::ui::completion::collect_candidates(&catalog, "t1").len()
    });
    println!("   -> {n} items offered");
}

/// Reproduces the reported hang: a wide PIVOT of node metrics, as used for
/// "one line per node" charting.
#[test]
#[ignore = "perf probe benchmark; run with --features perf-probe -- --ignored --nocapture --test-threads=1"]
fn perf_f_wide_pivot() {
    for (nodes, minutes) in [(20usize, 20_160usize), (100, 20_160), (500, 20_160)] {
        println!("\n--- {nodes} nodes x {minutes} timestamps ---");
        let conn = duckdb::Connection::open_in_memory().unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE node_metrics AS
             SELECT TIMESTAMP '2026-08-19 04:00:00' + INTERVAL (m) MINUTE AS timestamp,
                    'node-' || n AS node,
                    CAST(30 + (m % 50) + n AS VARCHAR) AS cpu_usage
             FROM range({minutes}) t(m), range({nodes}) u(n)"
        ))
        .unwrap();

        let sql = "PIVOT (
                       SELECT timestamp AS ts, node, TRY_CAST(cpu_usage AS DOUBLE) AS value
                       FROM node_metrics
                   ) ON node USING avg(value) GROUP BY ts ORDER BY ts";

        let outcome = probe("F1 run_of (materialize pivot)", || {
            crate::query::run_of(&conn, sql).unwrap()
        });
        let crate::query::QueryOutcome::Rows(result) = outcome else {
            panic!()
        };
        println!(
            "   -> {} rows x {} cols = {} cells",
            result.rows.len(),
            result.columns.len(),
            result.rows.len() * result.columns.len()
        );

        let data = probe("F2 ChartData::prepare", || {
            crate::ui::chart::ChartData::prepare(&result)
        });
        println!(
            "   -> {} series x {} points = {} plotted values",
            data.series_count_for_probe(),
            data.clone_rows_for_probe().len(),
            data.series_count_for_probe() * data.clone_rows_for_probe().len()
        );
    }
}
