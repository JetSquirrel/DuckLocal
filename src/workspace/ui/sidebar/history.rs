//! The 查询历史 page: recent runs, a line for each tab that ran them. The tab
//! that ran last comes first, and so does the latest run on its line, so what
//! was just done is at the top. A click goes back to a run
//! ([`Workspace::open_history_run`](crate::workspace::ui::workspace::Workspace::open_history_run)).

use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::component::{h_flex, v_flex, ActiveTheme, Icon, IconName, Sizable};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::TestSupportExt as _;
use gpui_kit::*;

use super::Sidebar;
use crate::i18n::{tr, trf};
use crate::storage::history::HistoryEntry;
use crate::workspace::state::format_rows;

/// The runs of one tab, latest first.
struct Line<'a> {
    /// The tab's thread id; empty for the runs from before tabs had one.
    id: &'a str,
    /// What the tab was called at its latest run.
    title: &'a str,
    runs: Vec<&'a HistoryEntry>,
}

/// `history`, latest first, as a line for each tab. The runs that name no tab
/// share one, which comes last: they are older than any that does.
fn lines(history: &[HistoryEntry]) -> Vec<Line<'_>> {
    let mut lines: Vec<Line> = Vec::new();
    let mut places: HashMap<&str, usize> = HashMap::new();
    for entry in history {
        let (id, title) = entry
            .thread
            .as_ref()
            .map_or(("", ""), |thread| (&thread.id, &thread.title));
        let place = *places.entry(id).or_insert_with(|| {
            lines.push(Line {
                id,
                title,
                runs: Vec::new(),
            });
            lines.len() - 1
        });
        lines[place].runs.push(entry);
    }
    lines
}

/// The first line of `sql` that says something: not blank, not a comment.
fn heading(sql: &str) -> &str {
    let mut said = sql.lines().map(str::trim).filter(|line| !line.is_empty());
    let first = said.clone().next().unwrap_or("");
    said.find(|line| !line.starts_with("--")).unwrap_or(first)
}

fn history_time(started_at: &str, today: &str) -> String {
    match started_at.split_once(' ') {
        Some((date, clock)) if date == today => clock.to_string(),
        Some((date, clock)) if date.len() >= 10 => match date.get(5..) {
            Some(short) => format!("{short} {}", clock.get(..5).unwrap_or(clock)),
            None => started_at.to_owned(),
        },
        _ => started_at.to_owned(),
    }
}

impl Sidebar {
    #[cfg(test)]
    pub(crate) fn show_history(&self, history: Vec<HistoryEntry>, cx: &mut Context<Self>) {
        self.state
            .update(cx, |state, cx| state.set_history(history, cx));
    }

    pub(super) fn render_history(&self, cx: &mut Context<Self>) -> AnyElement {
        // An `Rc` handle: the list is read while `cx` is borrowed mutably for
        // rendering, and copying 200 entries every frame is not the way to do it.
        let history: Rc<Vec<HistoryEntry>> = self.state.read(cx).history.clone();
        if history.is_empty() {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .p_4()
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .text_center()
                        .child(tr("sidebar.history.empty")),
                )
                .into_any_element();
        }
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let mut page = v_flex()
            .id("history-list")
            .size_full()
            .pb_2()
            .overflow_y_scroll();
        for line in lines(&history) {
            let folded = self.history_folded.contains(line.id);
            page = page.child(self.render_history_heading(&line, folded, cx));
            if !folded {
                let last = line.runs.len() - 1;
                for (ix, entry) in line.runs.iter().enumerate() {
                    page = page.child(self.render_history_run(entry, &today, ix == last, cx));
                }
            }
        }
        page.into_any_element()
    }

    /// The tab's name and how many runs are on its line; a click folds it.
    fn render_history_heading(
        &self,
        line: &Line,
        folded: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = line.id.to_string();
        let title = if line.id.is_empty() {
            tr("sidebar.history.earlier").to_string()
        } else {
            line.title.to_string()
        };
        h_flex()
            .id(SharedString::from(format!("history-line-{id}")))
            .test_support()
            .role(Role::Button)
            .aria_label(title.clone())
            .flex_none()
            .w_full()
            .px_2()
            .pt_3()
            .pb_1()
            .gap_2()
            .cursor_pointer()
            .text_sm()
            .child(
                Icon::new(if folded {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .xsmall()
                .text_color(cx.theme().muted_foreground),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(title),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(line.runs.len().to_string()),
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                if !this.history_folded.remove(&id) {
                    this.history_folded.insert(id.clone());
                }
                cx.notify();
            }))
    }

    /// One run, as a point on its tab's line.
    fn render_history_run(
        &self,
        entry: &HistoryEntry,
        today: &str,
        is_last: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let color = if entry.ok {
            theme.foreground
        } else {
            theme.danger
        };
        let dot = if entry.ok {
            theme.primary
        } else {
            theme.danger
        };
        let rows = entry
            .row_count
            .map(|n| trf("sidebar.history.rows", &[&format_rows(n)]))
            .unwrap_or_else(|| "—".to_string());
        let workspace = self.workspace.clone();
        let run = entry.clone();
        div()
            .id(("history", entry.id as usize))
            .test_support()
            .role(Role::Button)
            .aria_label(heading(&entry.sql).to_string())
            .relative()
            .flex_none()
            .w_full()
            .pl_8()
            .pr_3()
            .py_1p5()
            .cursor_pointer()
            .hover(|this| this.bg(theme.accent))
            .active(|this| this.bg(theme.accent.opacity(0.7)))
            // The line runs on to the next point, and ends at the last.
            .child(
                div()
                    .absolute()
                    .left_4()
                    .top_0()
                    .w(px(1.))
                    .map(|this| if is_last { this.h_3() } else { this.h_full() })
                    .bg(theme.border),
            )
            .child(
                div()
                    .absolute()
                    .left_4()
                    .top_3()
                    .ml(rems(-0.21875))
                    .size(rems(0.4375))
                    .rounded_full()
                    .bg(dot),
            )
            .child(
                div()
                    .text_sm()
                    .truncate()
                    .text_color(color)
                    .child(heading(&entry.sql).to_string()),
            )
            .child(
                h_flex()
                    .gap_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(history_time(&entry.started_at, today))
                    .child(crate::workspace::state::format_duration(entry.duration_ms))
                    .child(rows)
                    .when(!entry.ok, |this| {
                        this.child(
                            div()
                                .text_color(theme.danger)
                                .child(tr("sidebar.history.failed")),
                        )
                    }),
            )
            .on_click(move |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.open_history_run(&run, window, cx)
                });
            })
    }
}

#[cfg(test)]
mod tests {
    // No glob here: it brings in gpui's `test` macro, which shadows `#[test]`.
    use super::{heading, history_time, lines};
    use crate::storage::history::{HistoryEntry, Thread};

    fn entry(id: i64, thread: Option<(&str, &str)>) -> HistoryEntry {
        HistoryEntry {
            id,
            sql: format!("SELECT {id}"),
            started_at: "2026-12-24 10:00:00".into(),
            duration_ms: 1,
            row_count: Some(1),
            ok: true,
            error: None,
            thread: thread.map(|(id, title)| Thread {
                id: id.into(),
                title: title.into(),
            }),
        }
    }

    #[test]
    fn a_line_holds_one_tabs_runs_and_the_last_used_tab_comes_first() {
        let history = [
            entry(6, Some(("a", "Revenue"))),
            entry(5, Some(("b", "Query 2"))),
            entry(4, Some(("a", "Query 1"))),
            entry(2, None),
            entry(1, None),
        ];
        let lines: Vec<(&str, Vec<i64>)> = lines(&history)
            .iter()
            .map(|line| (line.title, line.runs.iter().map(|run| run.id).collect()))
            .collect();
        // Renamed between its runs, the tab goes by its latest name.
        assert_eq!(
            lines,
            [
                ("Revenue", vec![6, 4]),
                ("Query 2", vec![5]),
                ("", vec![2, 1])
            ]
        );
    }

    #[test]
    fn a_run_goes_by_its_first_line_that_is_not_a_comment() {
        assert_eq!(heading("\n-- by month\n  SELECT 1\nFROM t"), "SELECT 1");
        assert_eq!(heading("-- only this"), "-- only this");
        assert_eq!(heading(""), "");
    }

    #[test]
    fn imported_history_dates_remain_readable() {
        let date = "中文日期时间 12:00:00";
        assert_eq!(history_time(date, "2026-12-07"), date);
    }
}
