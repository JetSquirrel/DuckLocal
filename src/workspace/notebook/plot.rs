//! A notebook's plot cell, read with the `.dash` format's own rules.
//!
//! A plot cell holds the attributes of a `.dash` plot block, one a line —
//! `type = "bar"`, `x = "channel"`, `y = "revenue"`, and the rest the format
//! knows — plus `data`, which names the SQL cell it draws. Rather than a
//! second reader with its own idea of what a plot is, the cell is wrapped
//! into a one-plot spec and handed to `spec::model`, so a notebook plot and
//! a dashboard plot accept the same types and attributes and fail with the
//! same words.

use crate::workspace::spec::model::{self, Plot};

/// What the wrapper puts in front of the cell's lines: a query block for the
/// plot to name, standing for the data cell, and the plot block's opening.
/// The query's SQL is never run — the cell's own result is what is drawn.
const QUERY: &str = "query \"data\" {\n  sql = \"SELECT 1\"\n}\n";

/// A plot cell, read.
#[derive(Debug, Clone)]
pub(crate) struct PlotCell {
    /// The SQL cell `data` names; `None` is the nearest one above.
    pub data: Option<String>,
    /// The plot, or what is wrong with the cell, one message a line, each
    /// with the cell's own line number.
    pub plot: Result<Plot, Vec<String>>,
}

/// Read a plot cell's text. `key` makes the plot's name — which the chart
/// keys its hover state on — unique among the window's plots.
pub(crate) fn read(source: &str, key: u64) -> PlotCell {
    let mut data = None;
    let mut kept = Vec::new();
    let mut text_panel = false;
    for line in source.lines() {
        match line.split_once('=') {
            Some((name, value)) if name.trim() == "data" => {
                // `data = sales`, `data = "sales"`, or as a `.dash` query
                // reference is written, `data = query.sales`.
                let value = value.trim().trim_matches('"');
                let value = value.strip_prefix("query.").unwrap_or(value);
                data = Some(value.to_string());
                // Kept as a blank so line numbers still match the cell's.
                kept.push("");
            }
            Some((name, value)) if name.trim() == "type" => {
                text_panel = value.trim().trim_matches('"') == "text";
                kept.push(line);
            }
            _ => kept.push(line),
        }
    }
    if let Some(name) = &data {
        if !super::is_cell_name(name) {
            return PlotCell {
                plot: Err(vec![crate::i18n::trf("notebook.plot.bad_data", &[name])]),
                data,
            };
        }
    }
    // A text panel draws no query; every other type draws the data cell.
    let query = if text_panel {
        ""
    } else {
        "  query = query.data\n"
    };
    let head = format!("{QUERY}plot \"cell_{key}\" {{\n{query}");
    let offset = head.lines().count();
    let wrapped = format!("{head}{}\n}}\n", kept.join("\n"));
    let at = |line: usize, message: &str| {
        // A line inside the cell is numbered as the cell numbers it; one in
        // the wrapper (a missing `}`, say) is said without a number.
        match line
            .checked_sub(offset)
            .filter(|line| *line >= 1 && *line <= kept.len())
        {
            Some(line) => crate::i18n::trf("notebook.plot.at_line", &[&line.to_string(), message]),
            None => message.to_string(),
        }
    };
    let file = match model::parse(&wrapped) {
        Ok(file) => file,
        Err(error) => {
            return PlotCell {
                data,
                plot: Err(vec![at(error.line, &error.message)]),
            }
        }
    };
    let (mut spec, diagnostics) = model::validate_partial(&file);
    let plot = if !diagnostics.is_empty() {
        Err(diagnostics
            .iter()
            .map(|diagnostic| at(diagnostic.line, &diagnostic.message))
            .collect())
    } else if spec.plots.len() == 1 {
        let plot = spec.plots.remove(0);
        if plot.kind == "table" {
            Err(vec![crate::i18n::tr("notebook.plot.table").to_string()])
        } else {
            Ok(plot)
        }
    } else {
        Err(vec![crate::i18n::tr("notebook.plot.empty").to_string()])
    };
    PlotCell { data, plot }
}

/// A new plot cell's text, for a result with `columns`: its first column
/// across and its first number up, as a bar — something to see at once and
/// edit from. `None` without a result to look at.
pub(crate) fn starter(columns: &[(String, bool)]) -> String {
    let x = columns.first().map(|(name, _)| name.as_str());
    let y = columns
        .iter()
        .skip(1)
        .find(|(_, numeric)| *numeric)
        .map(|(name, _)| name.as_str());
    match (x, y) {
        (Some(x), Some(y)) => format!("type = \"bar\"\nx = \"{x}\"\ny = \"{y}\""),
        (Some(x), None) => format!("type = \"bar\"\nx = \"{x}\""),
        _ => "type = \"bar\"\nx = \"\"\ny = \"\"".to_string(),
    }
}

/// A new dash cell's text: a dashboard of `sql` — the statement above it —
/// with a bar of its first column by its first number, ready to run and
/// grow. Without SQL to start from, a placeholder query to replace.
pub(crate) fn dash_starter(sql: Option<&str>, columns: &[(String, bool)]) -> String {
    let (sql, x, y) = match sql {
        Some(sql) => {
            let x = columns.first().map(|(name, _)| name.clone());
            let y = columns
                .iter()
                .skip(1)
                .find(|(_, numeric)| *numeric)
                .map(|(name, _)| name.clone());
            (sql.to_string(), x, y)
        }
        None => (
            "SELECT 'a' AS label, 1 AS value UNION ALL SELECT 'b', 2".to_string(),
            Some("label".to_string()),
            Some("value".to_string()),
        ),
    };
    let body: Vec<String> = sql.lines().map(|line| format!("    {line}")).collect();
    let mut plot = String::from("plot \"chart\" {\n  type  = \"bar\"\n  query = query.data\n");
    if let Some(x) = x {
        plot.push_str(&format!("  x     = \"{x}\"\n"));
    }
    if let Some(y) = y {
        plot.push_str(&format!("  y     = \"{y}\"\n"));
    }
    plot.push('}');
    format!(
        "query \"data\" {{\n  sql = <<SQL\n{}\n  SQL\n}}\n\n{plot}",
        body.join("\n")
    )
}

/// A dashboard's plot block as a plot cell drawing the SQL cell `data`: its
/// attributes as written, less what only a dashboard has — `query`, which
/// `data` stands for, and `width`, a grid's. A plot left untitled takes
/// `title`, the name the dashboard showed it under: a cell has no name to
/// fall back on. `None` when `block` does not read as one block.
pub(crate) fn from_dash_block(block: &str, data: &str, title: &str) -> Option<String> {
    let file = model::parse(block).ok()?;
    let parsed = file.blocks.first()?;
    // Where the block's closing brace sits: the last on its line.
    let close = {
        let line_start = block
            .split_inclusive('\n')
            .take(parsed.end_line.saturating_sub(1))
            .map(str::len)
            .sum::<usize>();
        let line_end = block[line_start..]
            .find('\n')
            .map_or(block.len(), |n| line_start + n);
        block[line_start..line_end].rfind('}')? + line_start
    };
    let starts: Vec<usize> = parsed.attrs.iter().map(|attr| attr.name_span.0).collect();
    let mut lines = vec![format!("data = {data}")];
    for (ix, attr) in parsed.attrs.iter().enumerate() {
        if matches!(attr.name.as_str(), "query" | "width") {
            continue;
        }
        let end = starts.get(ix + 1).copied().unwrap_or(close);
        lines.push(block.get(attr.name_span.0..end)?.trim_end().to_string());
    }
    if !parsed.attrs.iter().any(|attr| attr.name == "title") {
        lines.push(format!(
            "title = {}",
            crate::workspace::ui::encoding::dash_string(title)
        ));
    }
    Some(lines.join("\n"))
}

/// A plot cell's text with its `data` line naming the cell's new name, when
/// the cell it drew was given another in `renamed` (old, new) on its way in.
pub(crate) fn redirect(source: &str, renamed: &[(String, String)]) -> String {
    source
        .lines()
        .map(|line| match line.split_once('=') {
            Some((key, value)) if key.trim() == "data" => {
                let value = value.trim().trim_matches('"');
                let value = value.strip_prefix("query.").unwrap_or(value);
                match renamed.iter().find(|(old, _)| old == value) {
                    Some((_, new)) => format!("data = {new}"),
                    None => line.to_string(),
                }
            }
            _ => line.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_renamed_cell_takes_its_plots_data_along() {
        let renamed = [("monthly".to_string(), "monthly_2".to_string())];
        assert_eq!(
            redirect("data = monthly\ntype = \"bar\"", &renamed),
            "data = monthly_2\ntype = \"bar\""
        );
        assert_eq!(
            redirect("data = other\nx = a", &renamed),
            "data = other\nx = a"
        );
        assert_eq!(
            crate::workspace::notebook::free_name(
                "monthly",
                &["monthly".into(), "monthly_2".into()]
            ),
            "monthly_3"
        );
    }

    #[test]
    fn a_dash_plot_becomes_a_cell_drawing_the_sql_cell_named() {
        let block = "plot \"by_month\" {\n  type  = \"line\"\n  query = query.monthly\n  \
                     x     = month\n  y     = revenue\n  width = 6\n}\n\n# trailing\n";
        let cell = from_dash_block(block, "monthly", "by_month").unwrap();
        assert_eq!(
            cell,
            "data = monthly\ntype  = \"line\"\nx     = month\ny     = revenue\ntitle = \"by_month\""
        );
        let read = read(&cell, 1);
        assert_eq!(read.data.as_deref(), Some("monthly"));
        let plot = read.plot.unwrap();
        assert_eq!((plot.kind.as_str(), plot.x.as_str()), ("line", "month"));
        assert_eq!(plot.title.as_deref(), Some("by_month"));
    }

    #[test]
    fn a_titled_plot_keeps_its_title_and_its_text_runs_over_lines() {
        let block = "plot \"a\" { type = \"text\"\n  title = \"Notes\"\n  text = <<EOT\n    one\n    two\n    EOT\n}";
        let cell = from_dash_block(block, "q", "a").unwrap();
        assert!(!cell.contains("title = \"a\""), "{cell}");
        assert!(cell.contains("one\n    two"), "{cell}");
        assert!(read(&cell, 1).plot.is_ok(), "{cell}");
    }

    #[test]
    fn a_plot_cell_reads_as_a_dash_plot_with_its_data() {
        let cell = read(
            "type = \"line\"\ndata = sales\nx = \"day\"\ny = \"revenue\"",
            7,
        );
        assert_eq!(cell.data.as_deref(), Some("sales"));
        let plot = cell.plot.unwrap();
        assert_eq!(plot.kind, "line");
        assert_eq!(plot.x, "day");
        assert_eq!(plot.y.as_deref(), Some("revenue"));
        assert_eq!(plot.name, "cell_7");
    }

    #[test]
    fn data_may_be_quoted_or_a_query_reference_or_left_out() {
        assert_eq!(read("data = \"s\"", 1).data.as_deref(), Some("s"));
        assert_eq!(read("data = query.s", 1).data.as_deref(), Some("s"));
        assert_eq!(read("type = \"bar\"\nx = a\ny = b", 1).data, None);
        assert!(read("data = \"a b\"", 1).plot.is_err());
    }

    #[test]
    fn a_mistake_is_said_as_dash_says_it_at_the_cells_own_line() {
        let errors = read("type = \"bar\"\nx = \"a\"\ny = \"b\"\ncolour = \"red\"", 1)
            .plot
            .unwrap_err();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains('4'), "{errors:?}");
        let errors = read("type = \"pyramid\"\nx = \"a\"", 1).plot.unwrap_err();
        assert!(errors[0].contains("pyramid"), "{errors:?}");
    }

    #[test]
    fn a_text_panel_needs_no_data_and_a_table_is_the_cells_own() {
        let plot = read("type = \"text\"\ntitle = \"Note\"\ntext = \"Hi\"", 1)
            .plot
            .unwrap();
        assert_eq!(plot.kind, "text");
        assert!(read("type = \"table\"", 1).plot.is_err());
    }

    #[test]
    fn a_starter_plots_the_first_column_by_the_first_number() {
        let columns = [
            ("channel".to_string(), false),
            ("region".to_string(), false),
            ("revenue".to_string(), true),
        ];
        assert_eq!(
            starter(&columns),
            "type = \"bar\"\nx = \"channel\"\ny = \"revenue\""
        );
    }

    #[test]
    fn a_dash_starter_is_a_spec_that_validates() {
        let columns = [
            ("channel".to_string(), false),
            ("revenue".to_string(), true),
        ];
        for sql in [Some("SELECT channel, revenue\nFROM t"), None] {
            let text = dash_starter(sql, &columns);
            let file = model::parse(&text).unwrap();
            let (spec, diagnostics) = model::validate_partial(&file);
            assert!(diagnostics.is_empty(), "{text}\n{diagnostics:?}");
            assert_eq!(spec.plots.len(), 1);
            assert_eq!(spec.queries.len(), 1);
        }
        assert!(dash_starter(Some("SELECT 1"), &columns).contains("x     = \"channel\""));
    }
}
