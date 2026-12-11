//! Performance probe harness (test-only).
//!
//! Reports wall time, allocation count, and allocated bytes for the paths that
//! scale with result-set size or catalog size. Allocation counts come from a
//! counting global allocator installed only in the test binary.
//!
//! Run one probe at a time so the numbers are not interleaved:
//!
//! ```text
//! cargo test --release perf_a -- --nocapture --test-threads=1
//! ```
//!
//! Probes: A row materialization, B result filter, C catalog load,
//! D chart data, E completion candidates, I chart paint (frames drawn in a
//! test window, as hovering a chart redraws it).

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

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

/// Time a closure and report allocations made inside it.
fn probe<T>(name: &str, f: impl FnOnce() -> T) -> T {
    let a0 = ALLOCS.load(Ordering::Relaxed);
    let b0 = BYTES.load(Ordering::Relaxed);
    let t = Instant::now();
    let out = f();
    let dt = t.elapsed();
    let allocs = ALLOCS.load(Ordering::Relaxed) - a0;
    let bytes = BYTES.load(Ordering::Relaxed) - b0;
    println!(
        "{name:<44} {:>9.2} ms  {:>12} allocs  {:>10.2} MB",
        dt.as_secs_f64() * 1000.0,
        allocs,
        bytes as f64 / 1e6
    );
    out
}

const ROWS: usize = 100_000;

#[test]
fn perf_g_capped_chart_allocations() {
    let conn = duckdb::Connection::open_in_memory().unwrap();
    let crate::compute::query::QueryOutcome::Rows(result) = crate::compute::query::run_of(
        &conn,
        "SELECT 'city-' || i AS label, i AS value FROM range(100000) t(i)",
    )
    .unwrap() else {
        panic!()
    };
    let (baseline, old_count) = probe("G1 baseline: allocate every category", || {
        let (rows, total, _) =
            crate::workspace::ui::chart::collect_plot_rows(&result, &[1], usize::MAX);
        (rows, total)
    });
    let (capped, new_count) = probe("G2 capped: retain 200 categories", || {
        let (rows, total, _) = crate::workspace::ui::chart::collect_plot_rows(&result, &[1], 200);
        (rows, total)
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
        crate::workspace::ui::results::fit_column_width("text", &rows, 0, 0.)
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
fn perf_a_row_materialization() {
    let conn = duckdb::Connection::open_in_memory().unwrap();
    probe("A0 create 100k x 8 table", || wide_table(&conn));
    let outcome = probe("A1 run_of: materialize 100k x 8", || {
        crate::compute::query::run_of(&conn, "SELECT * FROM wide").unwrap()
    });
    let crate::compute::query::QueryOutcome::Rows(result) = outcome else {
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
fn perf_a_temporal_cells() {
    // Dates and timestamps are formatted per cell; at the cell cap that is
    // up to 2M calls, so the formatter's own cost shows directly.
    let conn = duckdb::Connection::open_in_memory().unwrap();
    probe("A4 run_of: 100k x (date, timestamp, time) x 4", || {
        crate::compute::query::run_of(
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
fn perf_b_filter() {
    let conn = duckdb::Connection::open_in_memory().unwrap();
    wide_table(&conn);
    let crate::compute::query::QueryOutcome::Rows(result) =
        crate::compute::query::run_of(&conn, "SELECT * FROM wide").unwrap()
    else {
        panic!()
    };
    let hits = probe("B1 filter_row_indices('city_7')", || {
        crate::workspace::ui::results::filter_row_indices_probe(&result.rows, "city_7")
    });
    println!("   -> {:?} matches", hits.map(|h| h.len()));
}

#[test]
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
        crate::context::catalog::schema::load_catalog_of(&conn).unwrap()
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
fn perf_d_chart_build() {
    let conn = duckdb::Connection::open_in_memory().unwrap();
    wide_table(&conn);
    let crate::compute::query::QueryOutcome::Rows(result) =
        crate::compute::query::run_of(&conn, "SELECT d, amount, bucket FROM wide").unwrap()
    else {
        panic!()
    };
    let data = probe("D1 ChartData::prepare (once per result)", || {
        crate::workspace::ui::chart::ChartData::prepare(&result)
    });
    // Repeated to show what each frame in the chart tab actually costs now.
    for _ in 0..3 {
        probe("D2 per-frame handoff to the chart", || {
            data.clone_rows_for_probe()
        });
    }
}

#[test]
fn perf_e_completion_candidates() {
    let conn = duckdb::Connection::open_in_memory().unwrap();
    for i in 0..300 {
        conn.execute_batch(&format!(
            "CREATE TABLE t{i}(a INT, b VARCHAR, c DOUBLE, d BOOLEAN, e DATE, f VARCHAR, g INT, h VARCHAR)"
        ))
        .unwrap();
    }
    let catalog = crate::context::catalog::schema::load_catalog_of(&conn).unwrap();
    let n = probe("E1 completion candidates per keystroke", || {
        crate::workspace::ui::completion::collect_candidates(&catalog, "t1").len()
    });
    println!("   -> {n} items offered");
}

/// Reproduces the reported hang: a wide PIVOT of node metrics, as used for
/// "one line per node" charting.
#[test]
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
            crate::compute::query::run_of(&conn, sql).unwrap()
        });
        let crate::compute::query::QueryOutcome::Rows(result) = outcome else {
            panic!()
        };
        println!(
            "   -> {} rows x {} cols = {} cells",
            result.rows.len(),
            result.columns.len(),
            result.rows.len() * result.columns.len()
        );

        let data = probe("F2 ChartData::prepare", || {
            crate::workspace::ui::chart::ChartData::prepare(&result)
        });
        println!(
            "   -> {} series x {} points = {} plotted values",
            data.series_count_for_probe(),
            data.clone_rows_for_probe().len(),
            data.series_count_for_probe() * data.clone_rows_for_probe().len()
        );
    }
}

/// Paints the results panel's chart in a test window, frame after frame, the
/// way hovering a chart repaints it: every pointer move draws the plot again
/// from the cached `ChartData`.
mod paint {
    use crate::test_support::Opened as _;
    use std::rc::Rc;

    use gpui_kit::component::{Theme, ThemeMode};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::{
        px, size, AppContext, Bounds, Context, IntoElement, ParentElement, Point, Render, Styled,
        TestAppContext, Window, WindowBounds, WindowOptions,
    };

    use crate::workspace::ui::chart::{ChartData, ChartKind, ChartPanel};

    const FRAMES: usize = 60;

    struct Harness {
        data: Rc<ChartData>,
        kind: ChartKind,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            gpui_kit::div()
                .size_full()
                .child(ChartPanel::new(self.data.clone(), self.kind))
        }
    }

    fn frames(cx: &mut TestAppContext, name: &str, sql: &str, kind: ChartKind) {
        let conn = duckdb::Connection::open_in_memory().unwrap();
        let crate::compute::query::QueryOutcome::Rows(result) =
            crate::compute::query::run_of(&conn, sql).unwrap()
        else {
            panic!()
        };
        let data = Rc::new(ChartData::prepare(&result));
        let (window, _view) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: Point::default(),
                            size: size(px(1400.), px(800.)),
                        })),
                        ..Default::default()
                    },
                    cx,
                    move |_, cx| cx.new(|_| Harness { data, kind }),
                )
            })
            .opened(cx)
            .unwrap();
        cx.update_window(window, |_, window, cx| {
            // Warm the text and path caches, as a chart on screen has.
            window.render_frame(cx);
            super::probe(&format!("{name} x{FRAMES} frames"), || {
                for _ in 0..FRAMES {
                    window.refresh();
                    window.render_frame(cx);
                }
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn perf_i_chart_paint(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::workspace::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
        });
        let series: String = (0..12)
            .map(|s| format!(", sin(i / 40.0 + {s}) * 100 + {s} * 10 AS s{s}"))
            .collect();
        let time = format!(
            "SELECT TIMESTAMP '2026-01-01' + INTERVAL (i) MINUTE AS t{series} FROM range(1500) r(i)"
        );
        frames(cx, "I1 line 12 x 1500", &time, ChartKind::Line);
        frames(cx, "I2 scatter 12 x 1500", &time, ChartKind::Scatter);
        frames(cx, "I3 area 12 x 1500", &time, ChartKind::Area);
        frames(
            cx,
            "I4 bars 200 x 3",
            "SELECT 'category-' || i AS c, i AS a, i * 2 AS b, 300 - i AS d FROM range(200) r(i)",
            ChartKind::Bar,
        );
        frames(
            cx,
            "I5 map 20k points, 5 categories",
            "SELECT 30 + (i % 200) / 10.0 AS lat, 100 + (i // 200) / 10.0 AS lng,
                    'k' || (i % 7) AS kind FROM range(20000) r(i)",
            ChartKind::Map,
        );
    }
}

/// Profile the audit's 50,000-row in-memory table without timing its construction.
#[test]
#[ignore = "run separately to avoid competing with other probes"]
fn wide_profile_in_memory() {
    let conn = duckdb::Connection::open_in_memory_with_flags(
        crate::storage::duckdb_file::config().unwrap(),
    )
    .unwrap();
    conn.execute_batch(include_str!("../scripts/bench-wide-profile.sql"))
        .unwrap();
    let columns = crate::compute::profile::describe(&conn, "wide").unwrap();
    let run = || crate::compute::profile::run(&conn, "wide", "wide", &columns, None).unwrap();
    run();
    let mut samples: Vec<_> = (0..9)
        .map(|_| {
            let start = Instant::now();
            let result = run();
            let elapsed = start.elapsed();
            assert_eq!(result["row_count"], 50_000);
            elapsed
        })
        .collect();
    samples.sort_unstable();
    eprintln!(
        "In-memory wide profile median {:0.2} ms",
        samples[4].as_secs_f64() * 1_000.0
    );
}
