//! A rectangle of cells selected in a table, as a spreadsheet selects one:
//! where it began, and where it reaches to.

use std::ops::RangeInclusive;

/// A cell as the table shows it: (row, column).
pub type Cell = (usize, usize);

/// One step of the keyboard through the cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
pub enum Step {
    Up,
    Down,
    Left,
    Right,
    RowStart,
    RowEnd,
    PageUp,
    PageDown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellRange {
    anchor: Cell,
    head: Cell,
}

impl CellRange {
    pub fn new(anchor: Cell, head: Cell) -> Self {
        Self { anchor, head }
    }

    pub fn one(cell: Cell) -> Self {
        Self::new(cell, cell)
    }

    /// The cell the keyboard moves from, and the one outlined.
    pub fn head(&self) -> Cell {
        self.head
    }

    pub fn anchor(&self) -> Cell {
        self.anchor
    }

    pub fn rows(&self) -> RangeInclusive<usize> {
        self.anchor.0.min(self.head.0)..=self.anchor.0.max(self.head.0)
    }

    pub fn columns(&self) -> RangeInclusive<usize> {
        self.anchor.1.min(self.head.1)..=self.anchor.1.max(self.head.1)
    }

    pub fn contains(&self, (row, col): Cell) -> bool {
        self.rows().contains(&row) && self.columns().contains(&col)
    }

    pub fn is_one(&self) -> bool {
        self.anchor == self.head
    }

    /// (rows, columns) it covers.
    pub fn size(&self) -> (usize, usize) {
        (self.rows().count(), self.columns().count())
    }

    /// Moves the head one `step`, kept inside `rows` by `columns`, and the
    /// anchor with it unless the range is being extended.
    pub fn step(
        &self,
        step: Step,
        extend: bool,
        rows: usize,
        columns: RangeInclusive<usize>,
        page: usize,
    ) -> Self {
        let (row, col) = self.head;
        let last = rows.saturating_sub(1);
        let head = match step {
            Step::Up => (row.saturating_sub(1), col),
            Step::Down => (row + 1, col),
            Step::Left => (row, col.saturating_sub(1)),
            Step::Right => (row, col + 1),
            Step::RowStart => (row, *columns.start()),
            Step::RowEnd => (row, *columns.end()),
            Step::PageUp => (row.saturating_sub(page.max(1)), col),
            Step::PageDown => (row + page.max(1), col),
        };
        let head = (
            head.0.min(last),
            head.1.clamp(*columns.start(), *columns.end()),
        );
        Self::new(if extend { self.anchor } else { head }, head)
    }
}

/// Cells as a spreadsheet pastes them: tabs between columns, a line a row,
/// and quotes round a cell that holds either, which would otherwise be pasted
/// as several. One cell is its own text, as it is meant to be read.
pub fn as_tsv<'a>(range: &CellRange, cell: impl Fn(usize, usize) -> &'a str) -> String {
    if range.is_one() {
        let (row, col) = range.head();
        return cell(row, col).to_string();
    }
    let quoted = |text: &str| {
        if text.contains(['\t', '\n', '\r', '"']) {
            format!("\"{}\"", text.replace('"', "\"\""))
        } else {
            text.to_string()
        }
    };
    range
        .rows()
        .map(|row| {
            range
                .columns()
                .map(|col| quoted(cell(row, col)))
                .collect::<Vec<_>>()
                .join("\t")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_covers_the_same_cells_dragged_from_any_corner() {
        for (a, b) in [
            ((1, 2), (3, 4)),
            ((3, 4), (1, 2)),
            ((1, 4), (3, 2)),
            ((3, 2), (1, 4)),
        ] {
            let range = CellRange::new(a, b);
            assert_eq!((range.rows(), range.columns()), (1..=3, 2..=4));
            assert_eq!(range.size(), (3, 3));
            assert!(range.contains((2, 3)) && !range.contains((0, 3)));
        }
    }

    #[test]
    fn the_keyboard_moves_or_extends_and_stays_in_the_table() {
        let at = |range: CellRange, step, extend| range.step(step, extend, 5, 1..=3, 2);
        let one = CellRange::one((0, 1));
        assert_eq!(at(one, Step::Up, false), one);
        assert_eq!(at(one, Step::Left, false), one);
        assert_eq!(at(one, Step::Down, false), CellRange::one((1, 1)));
        let wide = at(at(one, Step::RowEnd, true), Step::PageDown, true);
        assert_eq!(wide, CellRange::new((0, 1), (2, 3)));
        assert_eq!(at(wide, Step::PageDown, true).head(), (4, 3));
        assert_eq!(at(wide, Step::Right, false), CellRange::one((2, 3)));
    }

    #[test]
    fn copied_cells_paste_one_to_a_cell() {
        let rows = [["a", "x\ty"], ["say \"hi\"", "two\nlines"]];
        let copy = |range: CellRange| as_tsv(&range, |row, col| rows[row][col]);
        assert_eq!(
            copy(CellRange::new((0, 0), (1, 1))),
            "a\t\"x\ty\"\n\"say \"\"hi\"\"\"\t\"two\nlines\""
        );
        assert_eq!(copy(CellRange::one((1, 1))), "two\nlines");
    }
}
