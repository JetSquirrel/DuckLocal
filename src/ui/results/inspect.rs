use super::*;
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::table::TableEvent;

pub(super) struct ResultOrderChanged;
impl EventEmitter<ResultOrderChanged> for TableState<ResultTableDelegate> {}

pub(super) struct CellDetails {
    row: usize,
    column: ColumnMeta,
    text: Entity<TextareaState>,
}

fn selected_data_cell(table: &TableState<ResultTableDelegate>) -> Option<(usize, usize)> {
    let (row, col) = table.selected_cell()?;
    Some((row, col.checked_sub(LEADING_COLUMNS)?))
}

/// Indent only structural whitespace; round-tripping through a JSON map would
/// discard duplicate keys and can change field order or numeric precision.
fn detail_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.starts_with(['{', '['])
        || serde_json::from_str::<serde::de::IgnoredAny>(trimmed).is_err()
    {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    let mut previous = ' ';
    for ch in trimmed.chars() {
        if quoted {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                quoted = false;
            }
            continue;
        }
        if ch.is_ascii_whitespace() {
            continue;
        }
        let closing = matches!(ch, '}' | ']');
        if closing {
            depth -= 1;
        }
        let after_open = matches!(previous, '{' | '[');
        if (closing || after_open || previous == ',') && !(closing && after_open) {
            out.push('\n');
            out.extend(std::iter::repeat_n(' ', 2 * depth.min(64)));
        }
        out.push(ch);
        match ch {
            '{' | '[' => depth += 1,
            ':' => out.push(' '),
            '"' => quoted = true,
            _ => {}
        }
        previous = ch;
    }
    out
}

/// Results use visible coordinates throughout navigation and highlighting.
fn find_cells(result: &QueryResult, order: Option<&[usize]>, query: &str) -> Vec<(usize, usize)> {
    let needle = query.to_lowercase();
    let ascii = needle.is_ascii();
    let mut hits = Vec::new();
    for visible in 0..order.map_or(result.rows.len(), <[_]>::len) {
        let source = order.map_or(visible, |rows| rows[visible]);
        for (col, cell) in result.rows[source].iter().enumerate() {
            if cell_matches(cell, &needle, ascii) {
                hits.push((visible, col));
            }
        }
    }
    hits
}

impl ResultsPanel {
    pub(super) fn on_table_selection(
        &mut self,
        _: &Entity<TableState<ResultTableDelegate>>,
        event: &TableEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            event,
            TableEvent::SelectCell(..)
                | TableEvent::ClearSelection
                | TableEvent::SelectColumn(_)
                | TableEvent::SelectRow(_)
        ) {
            self.update_details(window, cx);
        }
    }

    pub(super) fn update_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let table = self.table.read(cx);
        let selection = selected_data_cell(table).and_then(|(row, col)| {
            let data = table.delegate();
            let column = (row < data.visible_count())
                .then(|| data.result.as_ref()?.columns.get(col).cloned())??;
            Some((row, column, detail_text(data.cell(row, col))))
        });
        self.details = selection.map(|(row, column, value)| CellDetails {
            row,
            column,
            text: cx.new(|cx| TextareaState::new(window, cx).default_value(value)),
        });
        cx.notify();
    }

    pub(super) fn render_details(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let details = self.details.as_ref()?;
        Some(
            v_flex()
                .w(relative(0.42))
                .max_w(px(520.))
                .min_w_0()
                .h_full()
                .border_l_1()
                .border_color(cx.theme().border)
                .child(
                    h_flex()
                        .px_2()
                        .py_1()
                        .justify_between()
                        .child(div().text_sm().child(tr("results.cell.details")))
                        .child(
                            Button::new("close-cell-details")
                                .xsmall()
                                .ghost()
                                .icon(IconName::Close)
                                .tooltip(tr("results.cell.close"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.table.update(cx, |table, cx| table.clear_selection(cx));
                                    this.table.read(cx).focus_handle(cx).focus(window, cx);
                                })),
                        ),
                )
                .child(
                    crate::ui::muted_xs(
                        trf(
                            "results.cell.location",
                            &[
                                &(details.row + 1).to_string(),
                                &format!("{} · {}", details.column.name, details.column.duck_type),
                            ],
                        ),
                        cx,
                    )
                    .px_2(),
                )
                .child(
                    div().flex_1().min_h_0().child(
                        Textarea::new(&details.text)
                            .small()
                            .readonly(true)
                            .aria_label(tr("results.cell.details"))
                            .bordered(false)
                            .h(relative(1.)),
                    ),
                )
                .into_any_element(),
        )
    }

    fn clear_hits(&mut self, cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| {
            table.delegate_mut().hits.clear();
            cx.notify();
        });
        cx.notify();
    }

    pub(super) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_open = true;
        self.find_input
            .update(cx, |input, cx| input.focus(window, cx));
        self.search(cx);
    }

    fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_open = false;
        self.find_task = None;
        self.clear_hits(cx);
        self.table.read(cx).focus_handle(cx).focus(window, cx);
    }

    pub(super) fn search(&mut self, cx: &mut Context<Self>) {
        self.find_task = None;
        if !self.find_open {
            return;
        }
        let query = self.find_input.read(cx).value().to_string();
        self.clear_hits(cx);
        if query.is_empty() {
            return;
        }
        let data = self.table.read(cx).delegate();
        let Some(result) = data.result.clone() else {
            return;
        };
        let order = data.sorted.as_ref().or(data.filtered.as_ref());
        if data.visible_count().saturating_mul(result.columns.len()) <= 2048 {
            self.show_hits(find_cells(&result, order.map(Vec::as_slice), &query), cx);
            return;
        }
        let order = order.cloned();
        let delay = cx
            .background_executor()
            .timer(std::time::Duration::from_millis(120));
        self.find_task = Some(cx.spawn(async move |this, cx| {
            delay.await;
            let hits = smol::unblock(move || find_cells(&result, order.as_deref(), &query)).await;
            this.update(cx, |this, cx| {
                this.find_task = None;
                this.show_hits(hits, cx);
            })
            .ok();
        }));
    }

    fn show_hits(&mut self, hits: Vec<(usize, usize)>, cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| {
            let first = hits.first().copied();
            table.delegate_mut().hits = hits;
            if let Some((row, col)) = first {
                table.set_selected_cell(row, col + LEADING_COLUMNS, cx);
            }
            cx.notify();
        });
        cx.notify();
    }

    pub(super) fn step_hit(&mut self, backwards: bool, cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| {
            let hits = &table.delegate().hits;
            let n = hits.len();
            if n == 0 {
                return;
            }
            let next = match selected_data_cell(table).map(|cell| hits.binary_search(&cell)) {
                Some(Ok(i) | Err(i)) if backwards => (i + n - 1) % n,
                Some(Ok(i)) => (i + 1) % n,
                Some(Err(i)) => i % n,
                None if backwards => n - 1,
                None => 0,
            };
            let (row, col) = hits[next];
            table.set_selected_cell(row, col + LEADING_COLUMNS, cx);
        });
    }

    pub(super) fn render_find_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let table = self.table.read(cx);
        let hits = &table.delegate().hits;
        let empty = hits.is_empty();
        let count = if self.find_task.is_some() {
            tr("results.find.scanning").to_string()
        } else if empty && !self.find_input.read(cx).value().is_empty() {
            tr("results.find.none").to_string()
        } else if empty {
            String::new()
        } else if let Some(i) =
            selected_data_cell(table).and_then(|cell| hits.binary_search(&cell).ok())
        {
            format!("{} / {}", i + 1, hits.len())
        } else {
            trf("results.find.total", &[&hits.len().to_string()])
        };
        let btn = |id, icon, tip| Button::new(id).small().ghost().icon(icon).tooltip(tr(tip));
        h_flex()
            .id("result-find-bar")
            .w_full()
            .px_3()
            .py_2()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.close_find(window, cx);
                    cx.stop_propagation();
                    window.prevent_default();
                }
            }))
            .child(
                Input::new(&self.find_input)
                    .small()
                    .w(px(180.))
                    .aria_label(tr("results.find")),
            )
            .child(div().text_xs().child(count))
            .child(
                btn(
                    "find-previous",
                    IconName::ChevronUp,
                    "results.find.previous",
                )
                .disabled(empty)
                .on_click(cx.listener(|this, _, _, cx| this.step_hit(true, cx))),
            )
            .child(
                btn("find-next", IconName::ChevronDown, "results.find.next")
                    .disabled(empty)
                    .on_click(cx.listener(|this, _, _, cx| this.step_hit(false, cx))),
            )
            .child(
                btn("close-result-find", IconName::Close, "results.find.close")
                    .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx))),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{detail_text, find_cells};
    use crate::query::{ColumnKind, ColumnMeta, QueryOutcome, QueryResult};
    use gpui_kit::component::{Theme, ThemeMode};
    use gpui_kit::test::TestWindowExt;
    use gpui_kit::AppContext;

    fn sample() -> QueryResult {
        QueryResult {
            rows: vec![
                vec!["Error".into(), r#"{"k":[1,2]}"#.into()],
                vec!["info".into(), "long\ntext".repeat(300)],
                vec!["error".into(), "last error".into()],
            ],
            columns: ["level", "payload"]
                .map(|name| ColumnMeta {
                    name: name.into(),
                    duck_type: "VARCHAR".into(),
                    kind: ColumnKind::Text,
                })
                .into(),
            truncated: false,
            elapsed_ms: 0,
        }
    }

    #[test]
    fn details_keep_json_tokens_and_full_plain_text() {
        let raw = r#"{"z":1.234567890123456789,"z":[{},{"a":"\",]"}]}"#;
        assert_eq!(detail_text(raw), "{\n  \"z\": 1.234567890123456789,\n  \"z\": [\n    {},\n    {\n      \"a\": \"\\\",]\"\n    }\n  ]\n}");
        for raw in ["{broken", "[] trailing", "  text\n\n", "", "NULL"] {
            assert_eq!(detail_text(raw), raw);
        }
    }

    #[test]
    fn search_uses_filtered_sorted_display_coordinates() {
        assert_eq!(
            find_cells(&sample(), Some(&[2, 0]), "ERROR"),
            [(0, 0), (0, 1), (1, 0)]
        );
        assert!(find_cells(&sample(), Some(&[1]), "error").is_empty());
    }

    #[gpui_kit::test]
    fn selection_and_find_follow_the_grid(cx: &mut gpui_kit::TestAppContext) {
        let (window, panel) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| super::ResultsPanel::new(window, cx))
            })
            .unwrap()
        });
        let details = |cx: &gpui_kit::App| {
            panel.read(cx).details.as_ref().map(|d| {
                (
                    d.row,
                    d.column.name.clone(),
                    d.text.read(cx).value().to_string(),
                )
            })
        };
        cx.update_window(window, |_, window, cx| {
            panel.update(cx, |panel, cx| {
                panel.set_outcome(
                    Ok(QueryOutcome::Rows(sample())),
                    "select * from data".into(),
                    window,
                    cx,
                )
            });
            window.render_frame(cx);
            window.click("table-cell-0:2", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            assert_eq!(
                details(cx).unwrap().2,
                "{\n  \"k\": [\n    1,\n    2\n  ]\n}"
            );
            window.render_frame(cx);
            window.press("down", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            assert_eq!(details(cx).unwrap().2, "long\ntext".repeat(300));
            window.render_frame(cx);
            window.press(
                if cfg!(target_os = "macos") {
                    "cmd-f"
                } else {
                    "ctrl-f"
                },
                cx,
            );
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            assert!(panel.read(cx).find_open);
            window.render_frame(cx);
            window.input("error", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            assert_eq!(details(cx).unwrap().2, "Error");
            assert_eq!(panel.read(cx).table.read(cx).delegate().hits.len(), 3);
            window.render_frame(cx);
            window.press("shift-enter", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            assert_eq!(details(cx).unwrap().2, "last error");
            window.render_frame(cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            assert_eq!(details(cx).unwrap().2, "Error");
            window.render_frame(cx);
            window.press("escape", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            assert!(!panel.read(cx).find_open);
            window.render_frame(cx);
            window.click("close-cell-details", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            assert!(details(cx).is_none());
            window.render_frame(cx);
            window.right_click("table-cell-0:1", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("popup-menu").is_some(), "cell copy menu");
        })
        .unwrap();
    }
}
