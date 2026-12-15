//! Table delegate and `.dash` source-editor completion for the dashboard view.

use std::sync::Arc;

use gpui_kit::component::input::{CompletionProvider, Rope, RopeExt};
use gpui_kit::component::label::Label;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableState};
use gpui_kit::component::{h_flex, ActiveTheme, IconName, StyledExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    TextEdit,
};

use crate::compute::query::{ColumnKind, QueryResult};
use crate::i18n::tr;
use crate::workspace::spec::complete::{self, CompletionKind};
use crate::workspace::ui::completion::starts_with_ignore_case;
use crate::workspace::ui::results::{fit_column_width, sorted_rows};

/// What a sortable header's arrow takes beside the column name.
const SORT_ICON_WIDTH: f32 = 20.;

/// Compact cell padding shared by header and body cells.
fn cell_paddings() -> Edges<Pixels> {
    Edges {
        top: px(2.),
        bottom: px(2.),
        left: px(10.),
        right: px(10.),
    }
}

/// The table a `table` plot draws: the query's own columns, numeric ones
/// right-aligned, no row numbers or per-cell actions — the results panel's
/// table minus everything a dashboard does not need.
pub(super) struct SpecTableDelegate {
    columns: Vec<Column>,
    pub(super) result: Arc<QueryResult>,
    /// The result's rows in the order shown: `order[shown]` is the row of
    /// `result`. The query's own order until a header sorts it.
    pub(super) order: Vec<usize>,
    /// The order before the last sort, until the view has moved the selected
    /// row along with it: the table keeps a selection by position, and a
    /// pick is a row, not a position.
    pub(super) resorted: Option<Vec<usize>>,
    /// The column of the cell last right-clicked, for the menu's copies: the
    /// table tells the menu only the row.
    menu_col: Option<usize>,
}

impl SpecTableDelegate {
    pub(super) fn new(result: Arc<QueryResult>) -> Self {
        let columns = result
            .columns
            .iter()
            .enumerate()
            .map(|(ix, column)| {
                // The header also holds the sort arrow beside its name.
                let width = fit_column_width(&column.name, &result.rows, ix, SORT_ICON_WIDTH);
                let mut spec = Column::new(format!("c{ix}"), column.name.clone())
                    .width(width)
                    .sortable();
                if column.kind == ColumnKind::Numeric {
                    spec = spec.text_right();
                }
                spec.paddings = Some(cell_paddings());
                spec
            })
            .collect();
        let order = (0..result.rows.len()).collect();
        Self {
            columns,
            result,
            order,
            resorted: None,
            menu_col: None,
        }
    }

    /// The cell at `col` of the row shown at `shown`.
    pub(super) fn cell(&self, shown: usize, col: usize) -> &str {
        self.result
            .rows
            .get(self.source_row(shown))
            .and_then(|row| row.get(col))
            .map_or("", String::as_str)
    }

    /// The row shown at `shown`, its cells tab-separated, as a spreadsheet
    /// pastes a row.
    pub(super) fn row_text(&self, shown: usize) -> String {
        (0..self.columns.len())
            .map(|col| self.cell(shown, col))
            .collect::<Vec<_>>()
            .join("\t")
    }

    /// Column `col`'s cells in the order shown, one per line, as a
    /// spreadsheet pastes a column.
    pub(super) fn column_text(&self, col: usize) -> String {
        (0..self.order.len())
            .map(|shown| self.cell(shown, col))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The row of the result shown at `shown`.
    pub(super) fn source_row(&self, shown: usize) -> usize {
        self.order.get(shown).copied().unwrap_or(shown)
    }
}

impl TableDelegate for SpecTableDelegate {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.result.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        self.columns[col_ix].clone()
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        _window: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) {
        let order = sorted_rows(&self.result, col_ix, sort);
        self.resorted = Some(std::mem::replace(&mut self.order, order));
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _window: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let copy = |label: &'static str, text: String| {
            PopupMenuItem::new(tr(label))
                .icon(IconName::Copy)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                })
        };
        let mut menu = menu;
        if let Some(col) = self.menu_col.filter(|&col| col < self.columns.len()) {
            menu = menu.item(copy(
                "dashboard.table.copy_cell",
                self.cell(row_ix, col).to_string(),
            ));
        }
        menu = menu.item(copy("dashboard.table.copy_row", self.row_text(row_ix)));
        if let Some(col) = self.menu_col.filter(|&col| col < self.columns.len()) {
            menu = menu.item(copy("dashboard.table.copy_column", self.column_text(col)));
        }
        menu
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let column = &self.columns[col_ix];
        h_flex()
            .size_full()
            .when_some(column.paddings, |this, paddings| this.paddings(paddings))
            .child(
                Label::new(column.name.clone())
                    .text_align(column.align)
                    .text_sm()
                    .font_family(cx.theme().mono_font_family.clone())
                    .font_weight(FontWeight::BOLD)
                    .flex_1(),
            )
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let column = &self.columns[col_ix];
        let source_row = self.source_row(row_ix);
        let text = self.cell(row_ix, col_ix).to_string();
        let is_null = self.result.is_sql_null(source_row, col_ix);
        h_flex()
            .size_full()
            // Before the row's own right-click, which opens the menu: the
            // menu then knows which cell it is for.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |table, _, _, _| table.delegate_mut().menu_col = Some(col_ix)),
            )
            .when_some(column.paddings, |this, paddings| this.paddings(paddings))
            .overflow_hidden()
            .child(
                Label::new(text)
                    .text_align(column.align)
                    .text_ellipsis()
                    .font_family(cx.theme().mono_font_family.clone())
                    .when(is_null, |this| this.text_color(cx.theme().muted_foreground))
                    .flex_1()
                    .min_w_0(),
            )
    }
}

/// Spec completion for the source editor: a thin gpui shell over
/// [`complete::complete`], wired exactly like the SQL provider — the rope
/// gives the prefix and the replace range, the pure function gives the
/// candidates.
pub(crate) struct SpecCompletionProvider;

/// Don't pop the menu up before an identifier character or a `.` exists.
const MAX_PREFIX_SCAN: usize = 64;

impl CompletionProvider for SpecCompletionProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _trigger: CompletionContext,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<anyhow::Result<CompletionResponse>> {
        Task::ready(Ok(completion_response(text, offset, complete::complete)))
    }

    fn is_completion_trigger(&self, offset: usize, new_text: &str, cx: &mut App) -> bool {
        is_spec_completion_trigger(offset, new_text, cx)
    }
}

/// Whether typing `new_text` opens `.dash` completion: after a word
/// character, or the `.` of `query.`.
pub(crate) fn is_spec_completion_trigger(_offset: usize, new_text: &str, _cx: &mut App) -> bool {
    new_text
        .chars()
        .last()
        .map(|c| c.is_alphanumeric() || c == '_' || c == '.')
        .unwrap_or(false)
}

/// The editor's completion menu for `.dash`-shaped text: what `complete`
/// offers at the cursor (1-based line and column), kept to the word being
/// typed, each replacing that word.
pub(crate) fn completion_response(
    text: &Rope,
    offset: usize,
    complete: impl FnOnce(&str, usize, usize) -> Vec<complete::Completion>,
) -> CompletionResponse {
    // Identifier prefix immediately before the cursor, as in the SQL
    // provider; after `query.` it is empty and every name matches.
    let mut prefix_len = 0usize;
    while prefix_len < MAX_PREFIX_SCAN {
        let pos = offset.saturating_sub(prefix_len + 1);
        match text.get_char(pos).ok() {
            Some(c) if c.is_alphanumeric() || c == '_' => prefix_len += 1,
            _ => break,
        }
        if pos == 0 {
            break;
        }
    }
    let start = offset - prefix_len;
    let prefix_lower = text.slice(start..offset).to_string().to_lowercase();

    // Columns count characters here and in `complete` alike: the rope's
    // own position conversion keeps the two sides agreeing.
    let position = text.offset_to_position(offset);
    let candidates = complete(
        &text.to_string(),
        position.line as usize + 1,
        position.character as usize + 1,
    );

    let replace_range = lsp_types::Range {
        start: text.offset_to_position(start),
        end: position,
    };
    let items: Vec<CompletionItem> = candidates
        .into_iter()
        .filter(|candidate| starts_with_ignore_case(&candidate.label, &prefix_lower))
        .enumerate()
        .map(|(index, candidate)| {
            let kind = match candidate.kind {
                CompletionKind::Block => CompletionItemKind::KEYWORD,
                CompletionKind::Attribute => CompletionItemKind::PROPERTY,
                CompletionKind::Value => CompletionItemKind::ENUM_MEMBER,
                CompletionKind::Reference => CompletionItemKind::REFERENCE,
            };
            CompletionItem {
                label: candidate.label,
                kind: Some(kind),
                detail: candidate.detail,
                sort_text: Some(format!("{index:02}")),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range: replace_range,
                    new_text: candidate.insert_text,
                })),
                ..Default::default()
            }
        })
        .collect();

    CompletionResponse::Array(items)
}
