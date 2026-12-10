//! Where each panel of a dashboard stands, and how a drag writes it back.
//!
//! The grid is twelve columns wide and as tall as its panels. A panel spans
//! `width` columns from `left` and stands `height` grid rows of [`GRID_ROW`]
//! pixels. Panels are placed in order:
//!
//! * one that says its `left` drops to the top of its columns — just under
//!   the lowest panel already standing in any of them;
//! * one that does not follows the panel before it on its row, or starts a
//!   new row under everything when it no longer fits.
//!
//! A file that says neither keeps the rows it always had. A dashboard that has
//! been dragged says both for every panel, its blocks in the order the panels
//! stand — top to bottom, then left to right — so placing them again puts each
//! back where it was dropped: everything above a panel in its columns comes
//! before it, and the lowest of those is what it rests on.
//!
//! [`apply`] writes a layout into the spec's text: each plot block's `width`,
//! `left` and `height` set in place or added after its last attribute, and the
//! plot blocks put in the new order. Only plot blocks move, each with the
//! comment lines right above it; every other block and every blank line stays
//! where it was.

use std::collections::HashSet;

use super::model::GRID_COLUMNS;
use super::syntax::{self, Block, Value};

/// One grid row, in pixels: what a `height` of 1 stands.
pub(crate) const GRID_ROW: f32 = 30.;

/// How a panel asks to stand: its columns, and its height in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Slot {
    /// The column it starts at; `None` follows the panel before it.
    pub left: Option<u8>,
    pub width: u8,
    pub height: f32,
}

/// Where a panel stands: columns `x .. x + w`, pixels `y .. y + h` down from
/// the top of the grid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Rect {
    pub x: u8,
    pub w: u8,
    pub y: f32,
    pub h: f32,
}

impl Rect {
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
}

/// Where each of `slots` stands, in their order (see the module notes).
pub(crate) fn place(slots: &[Slot]) -> Vec<Rect> {
    // How far down each column is taken.
    let mut skyline = [0f32; GRID_COLUMNS as usize];
    // The top of the row a panel without a `left` joins, and where on it the
    // next one would start.
    let mut row_top = 0f32;
    let mut cursor = 0u8;
    let mut lowest = 0f32;
    slots
        .iter()
        .map(|slot| {
            let w = slot.width.clamp(1, GRID_COLUMNS);
            let (x, y) = match slot.left {
                Some(left) => {
                    let x = left.min(GRID_COLUMNS - w);
                    let y = top_of(&skyline, x, w);
                    row_top = y;
                    (x, y)
                }
                None => {
                    if cursor + w > GRID_COLUMNS {
                        row_top = lowest;
                        cursor = 0;
                    }
                    (cursor, row_top.max(top_of(&skyline, cursor, w)))
                }
            };
            cursor = x + w;
            let rect = Rect {
                x,
                w,
                y,
                h: slot.height.max(0.),
            };
            for column in &mut skyline[x as usize..(x + w) as usize] {
                *column = rect.bottom();
            }
            lowest = lowest.max(rect.bottom());
            rect
        })
        .collect()
}

/// The lowest any of columns `x .. x + w` is taken to.
fn top_of(skyline: &[f32], x: u8, w: u8) -> f32 {
    skyline[x as usize..(x + w) as usize]
        .iter()
        .copied()
        .fold(0., f32::max)
}

/// The order panels standing at `rects` are placed in to stand there again:
/// top to bottom, then left to right. Indices into `rects`.
pub(crate) fn reading_order(rects: &[Rect]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..rects.len()).collect();
    order.sort_by(|&a, &b| {
        rects[a]
            .y
            .total_cmp(&rects[b].y)
            .then(rects[a].x.cmp(&rects[b].x))
    });
    order
}

/// Where among `others` — panels standing at these rects, in placement
/// order — a panel dragged so its top is at `top` goes: before the first one
/// whose upper half is not above that top, so dragging a panel into another's
/// upper half puts it before that one.
pub(crate) fn insertion(others: &[Rect], top: f32) -> usize {
    others
        .iter()
        .position(|rect| rect.y + rect.h / 2. > top)
        .unwrap_or(others.len())
}

/// `height` pixels as whole grid rows, at least one.
pub(crate) fn rows(height: f32) -> u8 {
    (height / GRID_ROW)
        .round()
        .clamp(1., super::model::GRID_HEIGHT_MAX as f32) as u8
}

/// A plot as a layout writes it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Placement {
    pub name: String,
    pub left: u8,
    pub width: u8,
    /// Grid rows.
    pub height: u8,
}

/// `source` with `layout` written into it (see the module notes): the plots
/// it names, in its order, then any it does not name in theirs. Why not,
/// when the text does not parse.
pub(crate) fn apply(source: &str, layout: &[Placement]) -> Result<String, String> {
    let file = syntax::parse(source).map_err(|e| format!("line {}: {}", e.line, e.message))?;
    let plots: Vec<&Block> = file.blocks.iter().filter(|b| b.kind == "plot").collect();
    // Each plot block's text, from its comment lines to its closing brace.
    let mut spans = Vec::with_capacity(plots.len());
    let mut floor = 0;
    for block in &file.blocks {
        if block.kind == "plot" {
            spans.push((
                block_start(source, block.kind_span.0, floor),
                block.close_span.1,
            ));
        }
        floor = block.close_span.1;
    }
    let texts: Vec<String> = plots
        .iter()
        .zip(&spans)
        .map(
            |(block, &(start, end))| match layout.iter().find(|p| p.name == block.name) {
                Some(placement) => with_placement(source, block, start, end, placement),
                None => source[start..end].to_string(),
            },
        )
        .collect();
    let mut order: Vec<usize> = layout
        .iter()
        .filter_map(|p| plots.iter().position(|b| b.name == p.name))
        .collect();
    order.dedup();
    for ix in 0..plots.len() {
        if !order.contains(&ix) {
            order.push(ix);
        }
    }
    let mut out = String::with_capacity(source.len() + 64 * plots.len());
    let mut at = 0;
    for (&(start, end), &ix) in spans.iter().zip(&order) {
        out.push_str(&source[at..start]);
        out.push_str(&texts[ix]);
        at = end;
    }
    out.push_str(&source[at..]);
    Ok(out)
}

/// Where a block's text starts: the start of its keyword's line when nothing
/// but indentation comes before it there, and then the start of the comment
/// lines right above — never before `floor`, the end of the block before.
fn block_start(source: &str, keyword: usize, floor: usize) -> usize {
    let line_start = source[..keyword].rfind('\n').map_or(0, |n| n + 1);
    if line_start < floor || !source[line_start..keyword].trim().is_empty() {
        return keyword;
    }
    let mut start = line_start;
    while start > floor {
        // The line above: from after the newline before it to `start - 1`.
        let above_end = start - 1;
        let above_start = source[..above_end].rfind('\n').map_or(0, |n| n + 1);
        if above_start < floor {
            break;
        }
        let line = source[above_start..above_end].trim();
        if line.starts_with('#') || line.starts_with("//") {
            start = above_start;
        } else {
            break;
        }
    }
    start
}

/// The block at `start .. end` of `source` with `placement`'s attributes set:
/// each written value replaced, each missing one added after the last
/// attribute — on a line of its own, lined up with the others, when the
/// block keeps one attribute to a line. A width the plot's kind already
/// takes by default is not added.
fn with_placement(
    source: &str,
    block: &Block,
    start: usize,
    end: usize,
    placement: &Placement,
) -> String {
    let card = block
        .attrs
        .iter()
        .any(|a| a.name == "type" && a.value == Value::Str("card".into()));
    let default_width = if card { 3 } else { GRID_COLUMNS };
    let wanted = [
        ("width", placement.width),
        ("left", placement.left),
        ("height", placement.height),
    ];
    // (from, to, text), absolute in `source`.
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut missing = Vec::new();
    for (name, value) in wanted {
        match block.attrs.iter().find(|a| a.name == name) {
            Some(attr) => edits.push((attr.value_span.0, attr.value_span.1, value.to_string())),
            None if name == "width" && value == default_width => {}
            None => missing.push((name, value)),
        }
    }
    if !missing.is_empty() {
        let (at, text) = match block.attrs.last() {
            Some(last) if last.line != block.end_line => {
                let line_start = source[..last.name_span.0].rfind('\n').map_or(0, |n| n + 1);
                let indent = &source[line_start..last.name_span.0];
                let pad = aligned_names(source, block).unwrap_or(0);
                let text: String = missing
                    .iter()
                    .map(|(name, value)| format!("\n{indent}{name:<pad$} = {value}"))
                    .collect();
                (last.value_span.1, text)
            }
            Some(last) => {
                let text: String = missing
                    .iter()
                    .map(|(name, value)| format!(" {name} = {value}"))
                    .collect();
                (last.value_span.1, text)
            }
            None => {
                let text: String = missing
                    .iter()
                    .map(|(name, value)| format!(" {name} = {value}"))
                    .collect();
                (block.close_span.0, format!("{text} "))
            }
        };
        edits.push((at, at, text));
    }
    edits.sort_by_key(|&(from, _, _)| std::cmp::Reverse(from));
    let mut text = source[start..end].to_string();
    for (from, to, value) in edits {
        text.replace_range(from - start..to - start, &value);
    }
    text
}

/// The width the block pads its attribute names to, when it keeps one
/// attribute to a line and lines up their `=` at one column — so an added
/// attribute lines up too. `None` when they do not line up, or when one name
/// already fills the padding (the block is not padded, just written tightly).
fn aligned_names(source: &str, block: &Block) -> Option<usize> {
    let mut pad = None;
    let mut lines = HashSet::new();
    for attr in &block.attrs {
        if !lines.insert(attr.line) {
            return None;
        }
        let gap = source[attr.name_span.1..attr.value_span.0].find('=')?;
        let width = attr.name.len() + gap;
        match pad {
            None => pad = Some(width),
            Some(p) if p == width => {}
            Some(_) => return None,
        }
    }
    // `name = value` written tightly is padded to nothing in particular.
    let pad = pad?.checked_sub(1)?;
    block
        .attrs
        .iter()
        .any(|a| a.name.len() < pad)
        .then_some(pad)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(left: Option<u8>, width: u8, height: f32) -> Slot {
        Slot {
            left,
            width,
            height,
        }
    }

    fn at(rects: &[Rect]) -> Vec<(u8, u8, f32, f32)> {
        rects.iter().map(|r| (r.x, r.w, r.y, r.h)).collect()
    }

    #[test]
    fn panels_that_say_nothing_keep_their_rows() {
        let rects = place(&[
            slot(None, 6, 100.),
            slot(None, 6, 100.),
            slot(None, 3, 50.),
            slot(None, 12, 80.),
        ]);
        assert_eq!(
            at(&rects),
            [
                (0, 6, 0., 100.),
                (6, 6, 0., 100.),
                (0, 3, 100., 50.),
                (0, 12, 150., 80.)
            ]
        );
    }

    #[test]
    fn a_panel_with_a_left_drops_to_the_top_of_its_columns() {
        // A tall panel on the left and a short one on the right: the next,
        // on the right, rises under the short one, not under the tall one.
        let rects = place(&[
            slot(Some(0), 6, 300.),
            slot(Some(6), 6, 100.),
            slot(Some(6), 6, 100.),
            slot(Some(0), 12, 50.),
        ]);
        assert_eq!(
            at(&rects),
            [
                (0, 6, 0., 300.),
                (6, 6, 0., 100.),
                (6, 6, 100., 100.),
                (0, 12, 300., 50.)
            ]
        );
    }

    #[test]
    fn a_left_too_far_right_is_pulled_back_onto_the_grid() {
        let rects = place(&[slot(Some(10), 6, 10.)]);
        assert_eq!(at(&rects), [(6, 6, 0., 10.)]);
    }

    #[test]
    fn panels_placed_again_in_reading_order_stand_where_they_were() {
        let rects = place(&[
            slot(Some(0), 4, 90.),
            slot(Some(4), 8, 300.),
            slot(Some(0), 4, 120.),
            slot(Some(0), 4, 60.),
            slot(Some(0), 12, 30.),
        ]);
        let order = reading_order(&rects);
        let again: Vec<Slot> = order
            .iter()
            .map(|&i| slot(Some(rects[i].x), rects[i].w, rects[i].h))
            .collect();
        let placed = place(&again);
        for (k, &i) in order.iter().enumerate() {
            assert_eq!(placed[k], rects[i], "panel {i}");
        }
    }

    #[test]
    fn a_drag_into_a_panels_upper_half_goes_before_it() {
        let others = [
            Rect {
                x: 0,
                w: 12,
                y: 0.,
                h: 100.,
            },
            Rect {
                x: 0,
                w: 12,
                y: 100.,
                h: 100.,
            },
        ];
        assert_eq!(insertion(&others, -20.), 0);
        assert_eq!(insertion(&others, 40.), 0);
        assert_eq!(insertion(&others, 60.), 1);
        assert_eq!(insertion(&others, 160.), 2);
    }

    #[test]
    fn heights_round_to_whole_rows() {
        assert_eq!(rows(304.), 10);
        assert_eq!(rows(108.), 4);
        assert_eq!(rows(3.), 1);
    }

    fn placement(name: &str, left: u8, width: u8, height: u8) -> Placement {
        Placement {
            name: name.into(),
            left,
            width,
            height,
        }
    }

    #[test]
    fn a_layout_adds_lined_up_attributes_and_replaces_written_ones() {
        let source = "\
query \"q\" {
  sql = \"SELECT 1 AS n\"
}

plot \"a\" {
  type  = \"bar\"
  query = query.q
  x     = n
  y     = n
  width = 6
}
";
        let out = apply(source, &[placement("a", 6, 4, 10)]).unwrap();
        assert_eq!(
            out,
            "\
query \"q\" {
  sql = \"SELECT 1 AS n\"
}

plot \"a\" {
  type  = \"bar\"
  query = query.q
  x     = n
  y     = n
  width = 4
  left  = 6
  height = 10
}
"
        );
        assert!(super::super::model::parse(&out).is_ok());
    }

    #[test]
    fn a_one_line_block_takes_its_attributes_on_its_line() {
        let source = "plot \"c\" { type = \"card\" query = query.q }\n";
        let out = apply(source, &[placement("c", 3, 3, 4)]).unwrap();
        // A card is three columns wide by default: no width is added.
        assert_eq!(
            out,
            "plot \"c\" { type = \"card\" query = query.q left = 3 height = 4 }\n"
        );
    }

    #[test]
    fn a_layout_reorders_plot_blocks_with_their_comments_and_leaves_the_rest() {
        let source = "\
# First
plot \"a\" {
  type = \"text\"
  title = \"A\"
}

query \"q\" {
  sql = \"SELECT 1\"
}

// Second
plot \"b\" {
  type = \"text\"
  title = \"B\"
}
";
        let out = apply(
            source,
            &[placement("b", 0, 12, 2), placement("a", 0, 12, 3)],
        )
        .unwrap();
        assert_eq!(
            out,
            "\
// Second
plot \"b\" {
  type = \"text\"
  title = \"B\"
  left = 0
  height = 2
}

query \"q\" {
  sql = \"SELECT 1\"
}

# First
plot \"a\" {
  type = \"text\"
  title = \"A\"
  left = 0
  height = 3
}
"
        );
    }

    #[test]
    fn plots_a_layout_leaves_out_keep_their_text_and_come_last() {
        let source = "plot \"a\" { type = \"text\" title = \"A\" }\nplot \"b\" { type = \"text\" title = \"B\" }\nplot \"c\" { type = \"text\" title = \"C\" }\n";
        let out = apply(source, &[placement("c", 0, 12, 2)]).unwrap();
        assert_eq!(
            out,
            "plot \"c\" { type = \"text\" title = \"C\" left = 0 height = 2 }\nplot \"a\" { type = \"text\" title = \"A\" }\nplot \"b\" { type = \"text\" title = \"B\" }\n"
        );
    }

    #[test]
    fn a_source_that_does_not_parse_is_refused() {
        assert!(apply("plot \"a\" {", &[placement("a", 0, 12, 2)]).is_err());
    }
}
