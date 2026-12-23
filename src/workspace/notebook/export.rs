//! A notebook written out the way Jupyter's "Save and Export As" does: one
//! HTML page with its code and results, the same page with the results
//! alone (a report), a Jupyter notebook (`.ipynb`), or Markdown.
//!
//! What is written is the notebook as it stands in the window: each cell's
//! text and the result it shows now, cached ones included. Nothing runs.

use std::fmt::Write as _;
use std::rc::Rc;

use serde_json::{json, Value};

use super::CellKind;
use crate::compute::query::QueryResult;
use crate::i18n::{tr, trf};
use crate::workspace::html_page::escape;
use crate::workspace::spec::html::{page_styled, panel_html, standalone_svg, table_html};
use crate::workspace::spec::prepare::PreparedPlot;

/// A result written into Markdown or a Jupyter cell's text stops here; the
/// HTML table keeps the dashboard page's own limit.
const TEXT_ROWS: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    /// Code and results, as the notebook reads.
    Html,
    /// Results alone: Markdown, tables and charts, no SQL.
    Report,
    Ipynb,
    Markdown,
}

impl Format {
    pub(crate) fn extension(self) -> &'static str {
        match self {
            Format::Html | Format::Report => "html",
            Format::Ipynb => "ipynb",
            Format::Markdown => "md",
        }
    }
}

/// One cell as it is exported.
pub(crate) struct ExportCell<'a> {
    pub kind: CellKind,
    pub source: String,
    /// The run of the notebook its result came from, `[3]`.
    pub run: Option<u64>,
    pub output: Output<'a>,
}

pub(crate) enum Output<'a> {
    /// Not run, or nothing to show (Markdown).
    Nothing,
    Rows(Rc<QueryResult>),
    Affected(u64),
    Failed(String),
    /// A chart, and the rows of the cell it draws (a `table` plot shows them).
    Plot(&'a PreparedPlot, Option<Rc<QueryResult>>),
    /// Why a plot or dashboard shows nothing yet.
    Note(String),
    /// A dashboard cell, as the dashboard page's body.
    Dashboard(String),
    /// Multiple outputs from a multi-statement SQL script, in order.
    Many(Vec<Output<'a>>),
}

/// The notebook titled `title` as `format`.
pub(crate) fn export(format: Format, title: &str, cells: &[ExportCell]) -> String {
    match format {
        Format::Html => html(title, cells, true),
        Format::Report => html(title, cells, false),
        Format::Ipynb => ipynb(title, cells),
        Format::Markdown => markdown(title, cells),
    }
}

fn html(title: &str, cells: &[ExportCell], code: bool) -> String {
    let mut body = format!(
        "<header class=\"nb\"><h1>{}</h1></header><main class=\"nb\">",
        escape(title)
    );
    for cell in cells {
        match cell.kind {
            CellKind::Markdown => {
                let _ = write!(
                    body,
                    "<section class=\"md\">{}</section>",
                    markdown_html(&cell.source)
                );
            }
            CellKind::Sql | CellKind::Plot | CellKind::Dash => {
                let out = output_html(&cell.output);
                if !code && out.is_empty() {
                    continue;
                }
                body.push_str("<section class=\"cell\">");
                if code && !cell.source.trim().is_empty() {
                    let prompt = cell
                        .run
                        .map(|n| format!("[{n}]"))
                        .unwrap_or_else(|| "[ ]".to_string());
                    let _ = write!(
                        body,
                        "<div class=\"in\"><span class=\"prompt\">{prompt}</span>\
                         <pre class=\"{}\"><code>{}</code></pre></div>",
                        kind_class(cell.kind),
                        escape(cell.source.trim_end())
                    );
                }
                if !out.is_empty() {
                    let _ = write!(body, "<div class=\"out\">{out}</div>");
                }
                body.push_str("</section>");
            }
        }
    }
    body.push_str("</main>");
    page_styled(title, &body, NOTEBOOK_STYLE)
}

fn kind_class(kind: CellKind) -> &'static str {
    match kind {
        CellKind::Sql => "sql",
        CellKind::Plot => "plot",
        CellKind::Dash => "dash",
        CellKind::Markdown => "md",
    }
}

fn output_html(output: &Output) -> String {
    match output {
        Output::Nothing => String::new(),
        Output::Rows(result) => {
            let mut out = format!(
                "<p class=\"meta\">{}</p>",
                escape(&rows_said(result.rows.len(), result.truncated))
            );
            out.push_str(&table_html(result));
            out
        }
        Output::Affected(count) => format!(
            "<p class=\"meta\">{}</p>",
            escape(&trf("notebook.export.affected", &[&count.to_string()]))
        ),
        Output::Failed(message) => format!("<pre class=\"error\">{}</pre>", escape(message)),
        Output::Plot(plot, rows) => panel_html(plot, rows.as_deref()),
        Output::Note(note) => format!("<p class=\"meta\">{}</p>", escape(note)),
        Output::Dashboard(body) => format!("<div class=\"dash\">{body}</div>"),
        Output::Many(items) => items.iter().map(output_html).collect::<Vec<_>>().join(""),
    }
}

fn rows_said(rows: usize, truncated: bool) -> String {
    if truncated {
        trf("notebook.export.rows_more", &[&rows.to_string()])
    } else {
        trf("notebook.export.rows", &[&rows.to_string()])
    }
}

/// Markdown as HTML, with GitHub's tables and lists; HTML written in it is
/// shown as text, not run.
fn markdown_html(source: &str) -> String {
    markdown::to_html_with_options(source, &markdown::Options::gfm())
        .unwrap_or_else(|_| format!("<pre>{}</pre>", escape(source)))
}

const NOTEBOOK_STYLE: &str = "
.nb { max-width: 1000px; margin: 0 auto; }
main.nb { display: flex; flex-direction: column; gap: 14px; }
.md { line-height: 1.55; }
.md h1, .md h2, .md h3 { margin: 12px 0 6px; }
.md p { margin: 0 0 8px; }
.md code { font: 12px ui-monospace, Menlo, monospace; background: var(--head);
  padding: 1px 4px; border-radius: 4px; }
.cell { display: flex; flex-direction: column; gap: 8px; }
.in { display: flex; gap: 8px; align-items: flex-start; }
.prompt { flex: none; width: 40px; color: var(--muted); font: 12px ui-monospace, Menlo, monospace;
  padding-top: 9px; text-align: right; }
.in pre { flex: 1; min-width: 0; margin: 0; padding: 8px 10px; background: var(--panel);
  border: 1px solid var(--line); border-radius: 8px; overflow: auto;
  font: 12.5px/1.5 ui-monospace, Menlo, monospace; }
.out { margin-left: 48px; min-width: 0; }
pre.error { margin: 0; padding: 8px 10px; border-radius: 8px; white-space: pre-wrap;
  color: var(--critical-ink); background: var(--panel); border: 1px solid var(--line);
  font: 12px/1.5 ui-monospace, Menlo, monospace; }
.dash header { margin: 0 0 8px; }
.dash h1 { font-size: 15px; }
";

fn ipynb(title: &str, cells: &[ExportCell]) -> String {
    let cells: Vec<Value> = cells
        .iter()
        .enumerate()
        .map(|(ix, cell)| {
            let id = format!("cell-{ix}");
            match cell.kind {
                CellKind::Markdown => json!({
                    "cell_type": "markdown",
                    "id": id,
                    "metadata": {},
                    "source": lines(&cell.source),
                }),
                kind => {
                    // A plot's or dashboard's text is `.dash`, not SQL: kept
                    // as SQL comments, as the notebook file keeps it, so the
                    // cell stays harmless to a SQL kernel.
                    let source = match kind {
                        CellKind::Sql => cell.source.clone(),
                        _ => commented(kind, &cell.source),
                    };
                    json!({
                        "cell_type": "code",
                        "id": id,
                        "execution_count": cell.run,
                        "metadata": {"ducklocal": {"kind": kind_class(kind)}},
                        "source": lines(&source),
                        "outputs": outputs(cell),
                    })
                }
            }
        })
        .collect();
    let notebook = json!({
        "nbformat": 4,
        "nbformat_minor": 5,
        "metadata": {
            "title": title,
            "kernelspec": {"name": "duckdb", "display_name": "DuckDB (SQL)", "language": "sql"},
            "language_info": {"name": "sql", "file_extension": ".sql"},
            "ducklocal": {"version": env!("CARGO_PKG_VERSION")},
        },
        "cells": cells,
    });
    let mut text = serde_json::to_string_pretty(&notebook).unwrap_or_default();
    text.push('\n');
    text
}

fn outputs(cell: &ExportCell) -> Vec<Value> {
    output_items(cell, &cell.output)
}

fn output_items(cell: &ExportCell, output: &Output) -> Vec<Value> {
    let display = |data: Value| {
        if cell.kind == CellKind::Sql {
            json!({"output_type": "execute_result", "execution_count": cell.run,
                   "metadata": {}, "data": data})
        } else {
            json!({"output_type": "display_data", "metadata": {}, "data": data})
        }
    };
    match output {
        Output::Nothing => Vec::new(),
        Output::Rows(result) => vec![display(json!({
            "text/html": lines(&table_html(result)),
            "text/plain": lines(&plain_table(result)),
        }))],
        Output::Affected(count) => vec![json!({
            "output_type": "stream",
            "name": "stdout",
            "text": [trf("notebook.export.affected", &[&count.to_string()])],
        })],
        Output::Failed(message) => vec![json!({
            "output_type": "error",
            "ename": "Error",
            "evalue": message,
            "traceback": message.lines().collect::<Vec<_>>(),
        })],
        Output::Plot(plot, rows) => {
            let mut data = json!({"text/plain": [plot.title.clone()]});
            match standalone_svg(plot) {
                Some(svg) => data["image/svg+xml"] = json!(lines(&svg)),
                None => data["text/html"] = json!(lines(&panel_html(plot, rows.as_deref()))),
            }
            vec![display(data)]
        }
        Output::Note(note) => vec![json!({
            "output_type": "stream",
            "name": "stdout",
            "text": [note],
        })],
        Output::Dashboard(body) => vec![display(json!({"text/html": lines(body)}))],
        Output::Many(items) => items
            .iter()
            .flat_map(|item| output_items(cell, item))
            .collect(),
    }
}

/// Jupyter's way of storing text: its lines, each but the last ending `\n`.
fn lines(text: &str) -> Vec<String> {
    let mut out: Vec<String> = text.split_inclusive('\n').map(str::to_string).collect();
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn commented(kind: CellKind, source: &str) -> String {
    let mut out = format!("-- %% [{}]\n", kind_class(kind));
    for line in source.lines() {
        if line.is_empty() {
            out.push_str("--\n");
        } else {
            let _ = writeln!(out, "-- {line}");
        }
    }
    out
}

/// Replace newlines, tabs, and other control chars so plain-text table rows
/// stay single-line and aligned.
fn sanitize_plain_cell(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(' ');
            }
            '\n' | '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn fit_display_width(text: &str, max_width: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    let w = text.width();
    if w <= max_width {
        return format!("{text}{}", " ".repeat(max_width - w));
    }
    let mut out = String::new();
    let mut used = 0usize;
    for c in text.chars() {
        let cw = c.width().unwrap_or(0);
        if used + cw > max_width {
            break;
        }
        out.push(c);
        used += cw;
    }
    format!("{out}{}", " ".repeat(max_width.saturating_sub(used)))
}

/// A result as aligned text, for where HTML is not shown.
fn plain_table(result: &QueryResult) -> String {
    use unicode_width::UnicodeWidthStr;
    let headers: Vec<String> = result
        .columns
        .iter()
        .map(|c| sanitize_plain_cell(&c.name))
        .collect();
    let rows: Vec<Vec<String>> = result
        .rows
        .iter()
        .take(TEXT_ROWS)
        .map(|row| row.iter().map(|c| sanitize_plain_cell(c)).collect())
        .collect();
    let widths: Vec<usize> = headers
        .iter()
        .enumerate()
        .map(|(c, header)| {
            rows.iter()
                .filter_map(|row| row.get(c))
                .map(|cell| cell.width())
                .chain([header.width()])
                .max()
                .unwrap_or(0)
                .min(40)
        })
        .collect();
    let line = |cells: &[String]| {
        cells
            .iter()
            .zip(&widths)
            .map(|(cell, width)| fit_display_width(cell, *width))
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_string()
    };
    let mut out = line(&headers);
    for row in &rows {
        out.push('\n');
        out.push_str(&line(row));
    }
    if result.rows.len() > rows.len() || result.truncated {
        out.push('\n');
        out.push_str(&rows_said(rows.len(), true));
    }
    out
}

fn backtick_fence(source: &str) -> String {
    let mut max_run = 0usize;
    let mut run = 0usize;
    for b in source.bytes() {
        if b == b'`' {
            run += 1;
            max_run = max_run.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat((max_run + 1).max(3))
}

fn output_markdown(output: &Output) -> Option<String> {
    match output {
        Output::Nothing => None,
        Output::Rows(result) => Some(markdown_table(result)),
        Output::Affected(count) => Some(trf("notebook.export.affected", &[&count.to_string()])),
        Output::Failed(message) => Some(format!(
            "> {}",
            message.lines().collect::<Vec<_>>().join("\n> ")
        )),
        Output::Plot(plot, _) => Some(format!(
            "*{}*",
            trf("notebook.export.chart", &[&plot.title])
        )),
        Output::Note(note) => Some(format!("*{note}*")),
        Output::Dashboard(_) => Some(format!("*{}*", tr("notebook.export.dashboard"))),
        Output::Many(items) => {
            let parts: Vec<String> = items.iter().filter_map(output_markdown).collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join("\n\n"))
            }
        }
    }
}

fn markdown(title: &str, cells: &[ExportCell]) -> String {
    let mut out = format!("# {title}\n");
    for cell in cells {
        out.push('\n');
        match cell.kind {
            CellKind::Markdown => {
                out.push_str(cell.source.trim_end());
                out.push('\n');
            }
            kind => {
                let lang = if kind == CellKind::Sql { "sql" } else { "hcl" };
                let source = cell.source.trim_end();
                let fence = backtick_fence(source);
                let _ = writeln!(out, "{fence}{lang}\n{source}\n{fence}");
                if let Some(said) = output_markdown(&cell.output) {
                    out.push('\n');
                    out.push_str(&said);
                    out.push('\n');
                }
            }
        }
    }
    out
}

fn markdown_table(result: &QueryResult) -> String {
    let cell = |text: &str| text.replace('|', "\\|").replace('\n', " ");
    let mut out = format!(
        "| {} |\n|{}|\n",
        result
            .columns
            .iter()
            .map(|c| cell(&c.name))
            .collect::<Vec<_>>()
            .join(" | "),
        result
            .columns
            .iter()
            .map(|_| " --- ")
            .collect::<Vec<_>>()
            .join("|")
    );
    for row in result.rows.iter().take(TEXT_ROWS) {
        let _ = writeln!(
            out,
            "| {} |",
            row.iter().map(|c| cell(c)).collect::<Vec<_>>().join(" | ")
        );
    }
    let shown = result.rows.len().min(TEXT_ROWS);
    if shown < result.rows.len() || result.truncated {
        let _ = write!(out, "\n*{}*", rows_said(shown, true));
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compute::query::{ColumnKind, ColumnMeta};

    fn rows() -> Rc<QueryResult> {
        Rc::new(QueryResult {
            columns: vec![
                ColumnMeta {
                    name: "month".into(),
                    duck_type: "VARCHAR".into(),
                    kind: ColumnKind::Text,
                },
                ColumnMeta {
                    name: "revenue".into(),
                    duck_type: "BIGINT".into(),
                    kind: ColumnKind::Numeric,
                },
            ],
            rows: vec![
                vec!["2026-01".into(), "120".into()],
                vec!["2026-02 | x".into(), "NULL".into()],
            ],
            elapsed_ms: 3,
            truncated: false,
            text_nulls: Default::default(),
        })
    }

    fn cells() -> Vec<ExportCell<'static>> {
        vec![
            ExportCell {
                kind: CellKind::Markdown,
                source: "# Orders\n\nRevenue <b>by</b> month.".into(),
                run: None,
                output: Output::Nothing,
            },
            ExportCell {
                kind: CellKind::Sql,
                source: "SELECT month, revenue FROM orders".into(),
                run: Some(2),
                output: Output::Rows(rows()),
            },
            ExportCell {
                kind: CellKind::Sql,
                source: "SELECT nope".into(),
                run: Some(3),
                output: Output::Failed("Binder Error: nope".into()),
            },
            ExportCell {
                kind: CellKind::Sql,
                source: "SELECT 1 -- not run".into(),
                run: None,
                output: Output::Nothing,
            },
        ]
    }

    #[test]
    fn the_page_has_code_and_results_and_the_report_results_alone() {
        let page = export(Format::Html, "review", &cells());
        assert!(page.contains("<h1>Orders</h1>"), "Markdown is rendered");
        assert!(page.contains("&lt;b&gt;by&lt;/b&gt;"), "its HTML is text");
        assert!(page.contains("SELECT month, revenue FROM orders"));
        assert!(page.contains("[2]"));
        assert!(page.contains("<td class=\"num\">120</td>"));
        assert!(page.contains("Binder Error: nope"));
        assert!(
            page.contains("SELECT 1 -- not run"),
            "an unrun cell keeps its code"
        );

        let report = export(Format::Report, "review", &cells());
        assert!(!report.contains("SELECT month"), "no code in a report");
        assert!(
            !report.contains("not run"),
            "nor a cell with nothing to show"
        );
        assert!(report.contains("<td class=\"num\">120</td>"));
    }

    #[test]
    fn the_jupyter_notebook_reads_as_nbformat_4() {
        let text = export(Format::Ipynb, "review", &cells());
        let nb: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(nb["nbformat"], 4);
        let cells = nb["cells"].as_array().unwrap();
        assert_eq!(cells.len(), 4);
        assert_eq!(cells[0]["cell_type"], "markdown");
        assert_eq!(cells[0]["source"][0], "# Orders\n");
        assert_eq!(cells[1]["cell_type"], "code");
        assert_eq!(cells[1]["execution_count"], 2);
        let result = &cells[1]["outputs"][0];
        assert_eq!(result["output_type"], "execute_result");
        assert!(result["data"]["text/plain"][0]
            .as_str()
            .unwrap()
            .starts_with("month"));
        assert_eq!(cells[2]["outputs"][0]["output_type"], "error");
        assert_eq!(cells[3]["execution_count"], Value::Null);
        assert_eq!(cells[3]["outputs"], json!([]));
        for cell in cells {
            assert!(cell["id"].is_string(), "nbformat 4.5 wants an id");
        }
    }

    #[test]
    fn markdown_keeps_the_code_fenced_and_the_rows_as_a_table() {
        let text = export(Format::Markdown, "review", &cells());
        assert!(text.starts_with("# review\n"));
        assert!(text.contains("```sql\nSELECT month, revenue FROM orders\n```"));
        assert!(text.contains("| month | revenue |"));
        assert!(
            text.contains("| 2026-02 \\| x | NULL |"),
            "a pipe is escaped"
        );
        assert!(text.contains("> Binder Error: nope"));
    }

    #[test]
    fn markdown_uses_longer_fence_when_source_has_backticks() {
        let cells = [ExportCell {
            kind: CellKind::Sql,
            source: "SELECT '```' AS fence".into(),
            run: Some(1),
            output: Output::Nothing,
        }];
        let text = export(Format::Markdown, "fences", &cells);
        assert!(text.contains("````sql\nSELECT '```' AS fence\n````"));
    }

    #[test]
    fn plain_table_sanitizes_control_chars_and_aligns_wide_text() {
        let result = QueryResult {
            columns: vec![
                ColumnMeta {
                    name: "城市".into(),
                    duck_type: "VARCHAR".into(),
                    kind: ColumnKind::Text,
                },
                ColumnMeta {
                    name: "note".into(),
                    duck_type: "VARCHAR".into(),
                    kind: ColumnKind::Text,
                },
            ],
            rows: vec![
                vec!["上海".into(), "a\nb\tc".into()],
                vec!["AB".into(), "ok".into()],
            ],
            truncated: false,
            elapsed_ms: 1,
            text_nulls: Default::default(),
        };
        let table = plain_table(&result);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(!lines[1].contains('\t'));
        assert!(lines[1].contains("a b c"));
        // "城市" (width 4) + 2 spaces + "note", "上海" (width 4) + 2 spaces + "a b c", "AB" + 2 pad + 2 spaces + "ok"
        assert_eq!(lines[0], "城市  note");
        assert_eq!(lines[1], "上海  a b c");
        assert_eq!(lines[2], "AB    ok");
    }

    #[test]
    fn many_outputs_are_all_exported() {
        let r1 = Rc::new(QueryResult {
            columns: vec![ColumnMeta {
                name: "a".into(),
                duck_type: "INTEGER".into(),
                kind: ColumnKind::Numeric,
            }],
            rows: vec![vec!["1".into()]],
            truncated: false,
            elapsed_ms: 1,
            text_nulls: Default::default(),
        });
        let r2 = Rc::new(QueryResult {
            columns: vec![ColumnMeta {
                name: "b".into(),
                duck_type: "INTEGER".into(),
                kind: ColumnKind::Numeric,
            }],
            rows: vec![vec!["2".into()]],
            truncated: false,
            elapsed_ms: 1,
            text_nulls: Default::default(),
        });
        let cells = [ExportCell {
            kind: CellKind::Sql,
            source: "SELECT 1; SELECT 2".into(),
            run: Some(1),
            output: Output::Many(vec![Output::Rows(r1), Output::Rows(r2)]),
        }];
        let md = export(Format::Markdown, "multi", &cells);
        assert!(md.contains("| a |\n| --- |\n| 1 |"));
        assert!(md.contains("| b |\n| --- |\n| 2 |"));

        let nb: Value = serde_json::from_str(&export(Format::Ipynb, "multi", &cells)).unwrap();
        assert_eq!(nb["cells"][0]["outputs"].as_array().unwrap().len(), 2);
    }
}
