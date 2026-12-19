//! Chart, card, text-panel and standalone plot builders for the dashboard view.

use std::sync::Arc;

use gpui_kit::component::alert::Alert;
use gpui_kit::component::chart::AreaChart;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme, Icon, IconName, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;

use crate::i18n::tr;
use crate::workspace::spec::format::{full_text, NumberFormat};
use crate::workspace::spec::plot::{heat_key, x_label_count, GroupedBars, Heatmap, SeriesPlot};
use crate::workspace::spec::prepare::{Mood, PlotPoint, PreparedPlot};
use crate::workspace::ui::chart::{legend_row, map_notes, pie_parts, PieLook};
use crate::workspace::ui::geo::GeoPlot;

use super::{PAGE_GAP, PANEL_RADIUS};

/// A pie ring's outer radius, as a share of its box's shorter side: room
/// left for the slice that lifts on hover.
pub(super) const PIE_RADIUS: f32 = 0.44;

/// A card's inset from its border, each side.
pub(super) const CARD_INSET: f32 = 14.;
/// What a card's share of the width loses before its value: the inset and
/// border on both sides, and the page gap around the card.
pub(super) const CARD_PADDING: f32 = 2. * (CARD_INSET + 1.) + PAGE_GAP;
/// A card value's font size: as large as this, and never smaller than the
/// floor — past that, a value that still does not fit is cut off.
pub(super) const CARD_VALUE_MAX: f32 = 32.;
pub(super) const CARD_VALUE_MIN: f32 = 14.;

/// How wide a description's tooltip grows before it wraps.
const INFO_WIDTH: f32 = 320.;

/// An area chart's value axis in the plot's `format`, each tick on its own;
/// unformatted, the chart's own labels.
fn with_value_axis<T: 'static>(
    chart: AreaChart<T, SharedString, f64>,
    format: Option<NumberFormat>,
) -> AreaChart<T, SharedString, f64> {
    match format {
        Some(format) => chart.y_tick_format(move |v| format.ticks(&[v]).remove(0)),
        None => chart,
    }
}

/// One plot's chart element, built from the prepared data on each frame;
/// cloning the `Arc`s is a refcount bump, not a copy of the row set.
pub(super) fn chart_element(plot_ix: usize, plot: &PreparedPlot, cx: &App) -> AnyElement {
    let palette = crate::workspace::ui::palette::series(cx);
    let format = plot.format;
    let id = ("dashboard-chart", plot_ix);
    // The hand-built plots key their hover state and path caches on the
    // plot's name — unique after validation — which survives reordering the
    // spec's blocks where the panel index would not.
    let named_id = || (ElementId::from("dashboard-chart"), plot.name.clone());
    // A label count the axis can fit, not a stride: wide labels (dates) get
    // few ticks, and the first and last value are always among them.
    let x_labels = x_label_count(&plot.points);
    let name = plot
        .series_names
        .first()
        .cloned()
        .unwrap_or_else(|| plot.title.clone());

    match plot.kind.as_str() {
        "pie" => {
            pie_parts(
                &plot.pie,
                name.into(),
                plot.format,
                PieLook::default(),
                named_id(),
                cx,
            )
            .0
        }
        "map" => match &plot.geo {
            Some(geo) => GeoPlot::new(named_id(), geo.clone()).into_any_element(),
            None => empty_chart(cx),
        },
        "timeline" => match &plot.timeline {
            Some(timeline) => crate::workspace::spec::timeline::render(&plot.name, timeline, cx),
            None => empty_chart(cx),
        },
        "shape" => match &plot.shapes {
            Some(shapes) => {
                crate::workspace::spec::shape::ShapePlot::new(named_id(), shapes.clone())
                    .into_any_element()
            }
            None => empty_chart(cx),
        },
        // Every bar draws on the hand-built chart, one series or several: it
        // colours by series, and lays a category axis on its side rather than
        // drop the labels that do not fit.
        "bar" | "stacked_bar" | "histogram" => {
            GroupedBars::new(named_id(), plot).into_any_element()
        }
        "heatmap" => Heatmap::new(named_id(), plot).into_any_element(),
        // A scatter's points are not connected, and its x is the band axis
        // `prepare` built — the hand-built plot draws it that way, one series
        // or many.
        "scatter" => SeriesPlot::scatter(named_id(), plot).into_any_element(),
        // The catalog's area chart fills under each series, one or several.
        "area" => {
            let mut chart = with_value_axis(
                AreaChart::new(plot.points.clone())
                    // A tool's chart shows its data at once: the kit's draw-in replays
                    // on every maximize, restore and tab switch, and only delays it.
                    .appear(false)
                    .x(|d: &Arc<PlotPoint>| d.band.clone())
                    .linear()
                    .id(id)
                    .x_tick_count(x_labels)
                    .tooltip_value(move |_: &Arc<PlotPoint>, _: usize, v: f64| {
                        full_text(format, v).into()
                    }),
                format,
            );
            let series: Vec<&str> = if plot.series_names.is_empty() {
                vec![plot.title.as_str()]
            } else {
                plot.series_names.iter().map(String::as_str).collect()
            };
            for (s, series_name) in series.into_iter().enumerate() {
                let color = palette[plot.slot(s) % palette.len()];
                chart = chart
                    .y(move |d: &Arc<PlotPoint>| d.values[s])
                    .stroke(color)
                    .fill(linear_gradient(
                        0.,
                        linear_color_stop(color.opacity(0.4), 1.),
                        linear_color_stop(color.opacity(0.05), 0.),
                    ))
                    .name(series_name.to_string());
            }
            chart.into_any_element()
        }
        // A line, one series or several, draws lines and no fill, straight
        // between points and over a labelled value axis.
        _ => SeriesPlot::lines(named_id(), plot).into_any_element(),
    }
}

/// The font size at which `value` fits across `room` pixels. Digits and
/// separators are about 0.6em wide in the UI font; a wide (CJK) character
/// counts double.
pub(super) fn card_value_size(value: &str, room: Option<f32>) -> f32 {
    use unicode_width::UnicodeWidthStr;
    let Some(room) = room.filter(|room| *room > 0.) else {
        return CARD_VALUE_MAX;
    };
    let ems = value.width().max(1) as f32 * 0.6;
    (room / ems).clamp(CARD_VALUE_MIN, CARD_VALUE_MAX)
}

/// A card: its title over its one value, large. What was dropped to get to
/// one value — the rows past the first — is said under it, small.
pub(super) fn render_card(plot: &PreparedPlot, size: f32, cx: &App) -> AnyElement {
    let value = plot.card.clone().unwrap_or_default();
    let tone = plot
        .tone
        .as_deref()
        .and_then(|name| crate::workspace::ui::palette::tone(name, cx));
    v_flex()
        .size_full()
        .px(px(CARD_INSET))
        .py_3()
        .gap_1()
        .justify_center()
        .overflow_hidden()
        // A toned card says so across its top, the way a status strip does;
        // the label underneath says what the colour means. The strip bends
        // with the card's corners — just inside its 1px border — since the
        // card clips its content to a rectangle, not to its rounded shape.
        .when_some(tone, |this, (rule, _)| {
            this.border_t_3()
                .border_color(rule)
                .rounded_t(px(PANEL_RADIUS - 1.))
        })
        .child(
            h_flex()
                .gap_1p5()
                .min_w_0()
                .child(
                    div()
                        .min_w_0()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .text_ellipsis()
                        .child(plot.title.clone()),
                )
                .children(info_mark(plot, cx)),
        )
        .child(
            // A number is never ellipsized while a smaller size fits it:
            // `11,439,7…` reads as a different number.
            div()
                .text_size(px(size))
                .line_height(px(size * 1.25))
                // Regular weight: the size already makes it the headline, and
                // a row of bold numbers shouts over the charts below it.
                .font_weight(FontWeight::NORMAL)
                .whitespace_nowrap()
                .text_ellipsis()
                .when_some(tone, |this, (_, ink)| this.text_color(ink))
                .child(value),
        )
        // The change leads its line, the note after it says against what:
        // `▲ 12.3%  vs last week`.
        .when(plot.delta.is_some() || plot.note.is_some(), |this| {
            let muted = cx.theme().muted_foreground;
            let delta = plot.delta.clone().map(|delta| {
                let color = match delta.mood {
                    Mood::Good => {
                        crate::workspace::ui::palette::tone("good", cx).map(|(_, ink)| ink)
                    }
                    Mood::Bad => {
                        crate::workspace::ui::palette::tone("critical", cx).map(|(_, ink)| ink)
                    }
                    Mood::Flat => None,
                };
                div()
                    .flex_none()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color.unwrap_or(muted))
                    .child(delta.text)
            });
            this.child(
                h_flex()
                    .gap_2()
                    .min_w_0()
                    .text_xs()
                    .children(delta)
                    .when_some(plot.note.clone(), |this, note| {
                        this.child(
                            div()
                                .min_w_0()
                                .text_color(muted)
                                .text_ellipsis()
                                .child(note),
                        )
                    }),
            )
        })
        .when_some(plot.notice.clone(), |this, notice| {
            this.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .text_ellipsis()
                    .child(notice),
            )
        })
        .into_any_element()
}

/// The mark beside a plot's title that holds its `description`, shown on
/// hover the way a Grafana panel's is: the words take no room on the card
/// until asked for.
pub(super) fn info_mark(plot: &PreparedPlot, cx: &App) -> Option<AnyElement> {
    let description = plot.description.clone()?;
    Some(
        div()
            .id(SharedString::from(format!("plot-info-{}", plot.name)))
            .flex_none()
            .text_color(cx.theme().muted_foreground)
            .hover(|style| style.text_color(cx.theme().foreground))
            .child(Icon::new(IconName::Info).xsmall())
            .tooltip(move |window, cx| {
                let description = description.clone();
                // A paragraph wraps at a reading width rather than running
                // the tooltip across the window.
                gpui_kit::component::tooltip::Tooltip::element(move |_, _| {
                    div()
                        .max_w(px(INFO_WIDTH))
                        .whitespace_normal()
                        .child(description.clone())
                })
                .build(window, cx)
            })
            .into_any_element(),
    )
}

/// A `text` panel: a heading and the words under it, left-aligned like the
/// cards' labels so a dashboard's sections read down one edge.
pub(super) fn render_text(plot: &PreparedPlot, cx: &App) -> AnyElement {
    v_flex()
        .size_full()
        // Inset to the cards' content, so the heading and the card labels
        // under it start on one edge.
        .px(px(CARD_INSET + 1.))
        .py_3()
        .gap_1()
        .justify_center()
        .overflow_hidden()
        .when(!plot.title.is_empty(), |this| {
            this.child(
                div()
                    .text_2xl()
                    .font_weight(FontWeight::MEDIUM)
                    .text_ellipsis()
                    .child(plot.title.clone()),
            )
        })
        .when_some(plot.text.clone(), |this, text| {
            this.child(
                div()
                    .text_base()
                    .text_color(cx.theme().muted_foreground)
                    .child(text),
            )
        })
        .into_any_element()
}

/// The plot body when nothing parsed: the same medium-over-muted message the
/// results chart's empty state uses.
pub(super) fn empty_chart(cx: &App) -> AnyElement {
    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .p_4()
        .gap_2()
        .child(
            Icon::new(IconName::ChartPie)
                .large()
                .text_color(cx.theme().muted_foreground.alpha(0.5)),
        )
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .text_center()
                .child(tr("chart.empty.no_rows")),
        )
        .into_any_element()
}

/// How tall a plot drawn on its own stands, by type: a card is a number, a
/// text panel a few lines, everything else a chart.
pub(crate) fn standalone_plot_height(kind: &str) -> f32 {
    match kind {
        "card" => 120.,
        "text" => 110.,
        _ => 300.,
    }
}

/// One plot drawn on its own, outside a dashboard: a notebook's plot cell.
/// The dashboard's face — title, the data's own warnings, a key for several
/// series, then the chart, card or text — without what needs a whole
/// dashboard: picking bands, sizing cards across a row, or a table grid.
/// `key` keeps one cell's chart apart from another's.
pub(crate) fn standalone_plot(key: usize, plot: &PreparedPlot, cx: &App) -> AnyElement {
    if plot.kind == "card" && plot.failure.is_none() {
        return render_card(plot, CARD_VALUE_MAX, cx);
    }
    if plot.kind == "text" {
        return render_text(plot, cx);
    }
    let is_empty = match plot.kind.as_str() {
        "map" => plot.geo.as_ref().is_none_or(|geo| geo.point_count() == 0),
        "shape" => plot.shapes.as_ref().is_none_or(|shapes| shapes.is_empty()),
        "timeline" => plot
            .timeline
            .as_ref()
            .is_none_or(|timeline| timeline.events.is_empty()),
        "pie" => plot.pie.is_empty(),
        _ => plot.points.is_empty(),
    };
    let drawn = plot.failure.is_none() && !is_empty;
    let mut notice = plot.notice.clone();
    let mut legend = Vec::new();
    if drawn {
        match plot.kind.as_str() {
            "map" => {
                if let Some(geo) = &plot.geo {
                    let (notes, key) = map_notes(geo, cx);
                    notice = match (notice.take(), notes) {
                        (Some(a), Some(b)) => Some(crate::i18n::join(&a, &b)),
                        (a, b) => a.or(b),
                    };
                    legend = key;
                }
            }
            "pie" => {
                legend = pie_parts(
                    &plot.pie,
                    plot.series_names.join(", ").into(),
                    plot.format,
                    PieLook::default(),
                    ("notebook-pie-key", key),
                    cx,
                )
                .1;
            }
            "heatmap" => legend = heat_key(&plot.points, plot.format, cx),
            "shape" => {
                if let Some(shapes) = &plot.shapes {
                    legend = crate::workspace::spec::shape::legend(shapes, cx);
                }
            }
            _ if plot.series_names.len() > 1 => {
                legend = plot
                    .series_names
                    .iter()
                    .enumerate()
                    .map(|(s, name)| {
                        (
                            crate::workspace::ui::palette::color(plot.slot(s), cx),
                            SharedString::from(name.clone()),
                        )
                    })
                    .collect();
            }
            _ => {}
        }
    }
    let body = if let Some(message) = plot.failure.clone() {
        div()
            .size_full()
            .p_3()
            .child(
                Alert::error(("notebook-plot-error", key), message)
                    .title(tr("dashboard.plot_failed")),
            )
            .into_any_element()
    } else if is_empty {
        empty_chart(cx)
    } else {
        div()
            .size_full()
            .px_2()
            .pb_2()
            .child(chart_element(key, plot, cx))
            .into_any_element()
    };
    let header = !plot.title.is_empty() || notice.is_some() || !legend.is_empty();
    v_flex()
        .size_full()
        .when(header, |this| {
            this.child(
                v_flex()
                    .w_full()
                    .flex_none()
                    .px(px(CARD_INSET))
                    .pt_3()
                    .pb_2()
                    .gap_1()
                    .when(!plot.title.is_empty(), |this| {
                        this.child(
                            h_flex()
                                .gap_1p5()
                                .min_w_0()
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_base()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_ellipsis()
                                        .child(plot.title.clone()),
                                )
                                .children(info_mark(plot, cx)),
                        )
                    })
                    .when_some(notice, |this, notice| {
                        this.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .text_ellipsis()
                                .child(notice),
                        )
                    })
                    .when(!legend.is_empty(), |this| {
                        this.child(legend_row(legend, cx))
                    }),
            )
        })
        .child(div().flex_1().min_h_0().child(body))
        .into_any_element()
}
