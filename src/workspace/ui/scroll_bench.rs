//! Results-grid scroll benchmark: `ducklocal __scroll-bench`, built only with
//! `--features scroll-bench`.
//!
//! Opens a real window on a `ResultsPanel`, feeds it one wheel event per
//! display frame, and reads back GPUI's own frame trace: the time spent in
//! `Window::draw` (element build, layout, prepaint, paint — the CPU half of a
//! frame) and the interval between presented frames (what the user sees,
//! including Metal). A frame that misses the display's refresh shows up as a
//! long present interval.
//!
//! ```text
//! cargo run --release --features scroll-bench -- __scroll-bench
//! ```
//!
//! The window must stay on screen and unobscured while it runs: a hidden
//! window is not drawn, so its frames would not be counted. If no frame comes
//! for [`STALL`], the bench gives up and exits with status 2.
//!
//! Each frame redraws only what the wheel event changed, as a real scroll
//! does: the bench never forces a full refresh, which would turn off the
//! reuse of unchanged views and layers that the numbers are meant to show.
//! It runs on whichever GPUI backend the build uses (Zed's GPUI by default).
//!
//! The language and interface size are fixed, not the person's saved ones,
//! so runs on different machines lay the grid out the same way.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::component::{Theme, ThemeMode, TitleBar};
use gpui_kit::profiler::{set_trace_enabled, FrameEvent, FrameTimingCollector};
use gpui_kit::*;

use crate::compute::query::QueryOutcome;
use crate::workspace::ui::results::ResultsPanel;

const WARMUP_FRAMES: usize = 30;
const FRAMES: usize = 300;
/// Inside the grid for the panel at this window size: below the tab strip,
/// above the filter bar.
const POINTER: (f32, f32) = (720., 420.);
/// How long without a frame before the bench gives up.
const STALL: Duration = Duration::from_secs(10);
/// The refresh interval assumed when the platform does not report one.
const FALLBACK_REFRESH: Duration = Duration::from_micros(16_667);

struct Scenario {
    name: &'static str,
    sql: String,
    /// Wheel delta per frame, in pixels; positive scrolls down/right.
    step: (f32, f32),
}

fn narrow() -> String {
    "SELECT i AS id, 'label_' || (i % 997) AS name, i * 1.5 AS amount,
            (i % 7 = 0) AS flag, DATE '2020-01-01' + (i % 900)::INT AS d,
            'city_' || (i % 31) AS city, i % 1000 AS bucket,
            'note text for row ' || i AS note
     FROM range(100000) t(i)"
        .to_string()
}

fn wide() -> String {
    let columns: Vec<String> = (0..30)
        .map(|c| match c % 3 {
            0 => format!("i * {c} AS n{c}"),
            1 => format!("'text_' || (i % {}) AS s{c}", 50 + c),
            _ => format!("(i * {c}) / 7.0 AS f{c}"),
        })
        .collect();
    format!("SELECT {} FROM range(60000) t(i)", columns.join(", "))
}

fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            name: "100k x 8, 40 px/frame",
            sql: narrow(),
            step: (0., 40.),
        },
        Scenario {
            name: "100k x 8, 800 px/frame",
            sql: narrow(),
            step: (0., 800.),
        },
        Scenario {
            name: "60k x 30, 40 px/frame",
            sql: wide(),
            step: (0., 40.),
        },
        Scenario {
            name: "60k x 30, 800 px/frame",
            sql: wide(),
            step: (0., 800.),
        },
        Scenario {
            name: "60k x 30, diagonal 40/40",
            sql: wide(),
            step: (40., 40.),
        },
    ]
}

struct Run {
    panel: Entity<ResultsPanel>,
    scenarios: Vec<Scenario>,
    ix: usize,
    frame: usize,
    collector: FrameTimingCollector,
    /// Draw time of the frame that first showed the scenario's result.
    first_draw: Option<Duration>,
    /// Time to handle each wheel event, which happens outside `draw`.
    dispatch: Vec<Duration>,
    /// Measured frames whose wheel event moved the grid.
    moved: usize,
    /// When the last frame came, for the stall watchdog.
    last_frame: Rc<Cell<Instant>>,
}

/// One scenario's frame trace, split by where the time went.
#[derive(Default)]
struct Trace {
    draw: Vec<Duration>,
    present: Vec<Duration>,
    interval: Vec<Duration>,
    /// The display's refresh interval, as the draws reported it.
    refresh: Option<Duration>,
}

pub fn run() {
    crate::storage::history::init().ok();
    crate::i18n::set_current(crate::i18n::Language::En);

    let application = gpui_kit::application().with_assets(crate::assets::AppAssets);
    application.run(move |cx| {
        gpui_kit::init(cx);
        crate::workspace::ui::init(cx);
        Theme::change(ThemeMode::Light, None, cx);
        crate::workspace::ui::scale::apply(cx);
        set_trace_enabled(true);
        // Launched from a terminal, the app is not frontmost; a window that
        // is not on screen is not drawn and its frame loop never ticks.
        cx.activate(true);

        let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            focus: true,
            ..TitleBar::window_options()
        };
        let last_frame = Rc::new(Cell::new(Instant::now()));
        watch_for_stalls(last_frame.clone(), cx);
        let opening = gpui_kit::open_window(options, cx, move |window, cx| {
            let panel = cx.new(|cx| ResultsPanel::new(window, cx));
            let state = Rc::new(RefCell::new(Run {
                panel: panel.clone(),
                scenarios: scenarios(),
                ix: 0,
                frame: 0,
                collector: FrameTimingCollector::new(),
                first_draw: None,
                dispatch: Vec::new(),
                moved: 0,
                last_frame,
            }));
            show_scenario(&state, window, cx);
            window.on_next_frame(move |window, cx| step(state, window, cx));
            panel
        });
        cx.spawn(async move |_| {
            opening.await.expect("open bench window");
        })
        .detach();
    });
}

/// Exit with status 2 when no frame has come for [`STALL`]: a hidden or
/// covered window is not drawn, and the bench would otherwise wait forever.
fn watch_for_stalls(last_frame: Rc<Cell<Instant>>, cx: &mut App) {
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(Duration::from_secs(1)).await;
        if last_frame.get().elapsed() > STALL {
            eprintln!(
                "no frame for {}s: keep the bench window on screen and uncovered",
                STALL.as_secs()
            );
            std::process::exit(2);
        }
    })
    .detach();
}

fn show_scenario(state: &Rc<RefCell<Run>>, window: &mut Window, cx: &mut App) {
    let s = state.borrow();
    let scenario = &s.scenarios[s.ix];
    let outcome = crate::compute::query::run_alone(&scenario.sql);
    if let Ok(QueryOutcome::Rows(result)) = &outcome {
        eprintln!(
            "-- {}: {} rows x {} columns",
            scenario.name,
            result.rows.len(),
            result.columns.len()
        );
    }
    let sql = scenario.sql.clone();
    let panel = s.panel.clone();
    drop(s);
    panel.update(cx, |panel, cx| panel.set_outcome(outcome, sql, window, cx));
}

fn step(state: Rc<RefCell<Run>>, window: &mut Window, cx: &mut App) {
    let mut s = state.borrow_mut();
    s.last_frame.set(Instant::now());
    if std::env::var_os("SCROLL_BENCH_TRACE").is_some() && s.frame.is_multiple_of(50) {
        eprintln!("   scenario {} frame {}", s.ix, s.frame);
    }
    if s.frame == 1 {
        // Frame 0 was the one that laid the new result out.
        s.first_draw = trace(s.collector.collect_unseen()).draw.first().copied();
    }
    if s.frame == WARMUP_FRAMES {
        s.collector = FrameTimingCollector::new();
        s.dispatch.clear();
        s.moved = 0;
    }
    if s.frame == WARMUP_FRAMES + FRAMES {
        let trace = trace(s.collector.collect_unseen());
        let dispatch = std::mem::take(&mut s.dispatch);
        let first = s.first_draw.filter(|_| s.ix > 0);
        report(s.scenarios[s.ix].name, first, trace, dispatch, s.moved);
        s.ix += 1;
        s.frame = 0;
        s.moved = 0;
        if s.ix == s.scenarios.len() {
            cx.quit();
            return;
        }
        drop(s);
        show_scenario(&state, window, cx);
        s = state.borrow_mut();
        s.collector = FrameTimingCollector::new();
    } else if s.frame > 0 {
        // Frame 0 laid the new result out; before it there is no grid under
        // the pointer to scroll.
        let (dx, dy) = s.scenarios[s.ix].step;
        let before = s.panel.read(cx).scroll_position(cx);
        // GPUI's wheel delta is negative for content moving up, as a
        // trackpad reports it.
        let started = Instant::now();
        window.dispatch_event(
            PlatformInput::Scroll(ScrollEvent {
                position: point(px(POINTER.0), px(POINTER.1)),
                delta: ScrollDelta::Pixels(point(px(-dx), px(-dy))),
                ..Default::default()
            }),
            cx,
        );
        s.dispatch.push(started.elapsed());
        let after = s.panel.read(cx).scroll_position(cx);
        if after != before {
            s.moved += 1;
        }
        // At an end the grid stops moving and a frame would show nothing
        // new: go back to the start on the axis that stopped, so every
        // measured frame scrolls on every axis it is meant to.
        let wrap_x = dx != 0. && after.1 == before.1;
        let wrap_y = dy != 0. && after.0 == before.0;
        if wrap_x || wrap_y {
            s.panel
                .update(cx, |panel, cx| panel.scroll_back(wrap_x, wrap_y, cx));
        }
    }
    s.frame += 1;
    drop(s);
    window.on_next_frame(move |window, cx| step(state, window, cx));
}

fn trace(events: Vec<FrameEvent>) -> Trace {
    let mut trace = Trace::default();
    let mut presented: Vec<Instant> = Vec::new();
    for event in events {
        match event {
            FrameEvent::Draw(timing) => {
                trace.draw.push(timing.draw_duration());
                trace.refresh = trace.refresh.or(timing.refresh_interval);
            }
            FrameEvent::Present(timing) => {
                trace.present.push(timing.present_duration());
                presented.push(timing.present_end);
            }
        }
    }
    trace.interval = presented.windows(2).map(|w| w[1] - w[0]).collect();
    trace
}

fn report(
    name: &str,
    first: Option<Duration>,
    trace: Trace,
    dispatch: Vec<Duration>,
    moved: usize,
) {
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    let stats = |mut v: Vec<Duration>| -> String {
        if v.is_empty() {
            return "no samples".to_string();
        }
        v.sort();
        let pct = |p: f64| ms(v[((v.len() - 1) as f64 * p).round() as usize]);
        let mean = ms(v.iter().sum::<Duration>() / v.len() as u32);
        format!(
            "mean {mean:>6.2}  p50 {:>6.2}  p95 {:>6.2}  max {:>7.2}",
            pct(0.5),
            pct(0.95),
            ms(*v.last().unwrap())
        )
    };
    // Late: shown at least half a refresh after it was due.
    let refresh = trace.refresh.unwrap_or(FALLBACK_REFRESH);
    let late = trace
        .interval
        .iter()
        .filter(|d| **d > refresh.mul_f64(1.5))
        .count();
    let frames = trace.interval.len();
    let scrolled = dispatch.len();
    println!("{name}");
    println!(
        "  first frame draw   {}",
        first.map_or("- (first scenario: cold start)".to_string(), |d| format!(
            "{:.2} ms",
            ms(d)
        ))
    );
    println!("  scrolled           {moved}/{scrolled} frames moved the grid");
    if moved < scrolled {
        eprintln!(
            "  warning: {} frames did not scroll; is the pointer over the grid?",
            scrolled - moved
        );
    }
    println!("  wheel dispatch     {}", stats(dispatch));
    println!("  draw (CPU)         {}", stats(trace.draw));
    println!("  present (submit)   {}", stats(trace.present));
    println!(
        "  frame interval     {}   late {late}/{frames} (refresh {:.2} ms)",
        stats(trace.interval),
        ms(refresh)
    );
}
