//! A compact store for old scrollback lines.
//!
//! The terminal's grid spends a full cell (24 bytes) on every column of
//! every line, blank or not. That is right for the screen, which programs
//! change all the time, and wasteful for history, which nothing changes.
//! Old lines are therefore moved out of the grid (see [`crate::scrollback`])
//! and kept here:
//!
//! * the text as UTF-8, without trailing blanks;
//! * colours and attributes as runs, and only where they are not the default;
//! * rows that the terminal had wrapped joined back into one logical line.
//!
//! Keeping logical lines means that the store does not care how wide the
//! window is. [`Archive::set_width`] only recounts how many rows each line
//! takes; the text is cut into rows when it is read.
//!
//! Lines are kept in blocks of [`BLOCK_LINES`]. When there are more lines
//! than the limit, the oldest block goes.
//!
//! Not kept: zero-width combining characters, hyperlinks and underline
//! colours (the cell's `extra`).

use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::vte::ansi::{Color, NamedColor};
use std::collections::VecDeque;

/// Lines per block.
pub const BLOCK_LINES: usize = 1024;

const DEFAULT_FG: Color = Color::Named(NamedColor::Foreground);
const DEFAULT_BG: Color = Color::Named(NamedColor::Background);

/// Flags that describe how a row was laid out, not how its text looks.
/// They mean nothing once rows are joined, so they are not kept.
const LAYOUT_FLAGS: Flags = Flags::WRAPLINE.union(Flags::LEADING_WIDE_CHAR_SPACER);

/// Cells `start .. start + len` of a line that share a style other than the
/// default.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Run {
    start: u32,
    len: u32,
    fg: Color,
    bg: Color,
    flags: Flags,
}

fn style(cell: &Cell) -> (Color, Color, Flags) {
    (cell.fg, cell.bg, cell.flags.difference(LAYOUT_FLAGS))
}

fn is_default(style: (Color, Color, Flags)) -> bool {
    style == (DEFAULT_FG, DEFAULT_BG, Flags::empty())
}

fn is_blank(cell: &Cell) -> bool {
    (cell.c == ' ' || cell.c == '\0') && is_default(style(cell))
}

/// Rows that a line of `cols` cells takes in a window `width` cells wide.
/// An empty line still takes one.
fn rows_of(cols: u32, width: usize) -> usize {
    (cols as usize).div_ceil(width.max(1)).max(1)
}

/// Some lines, stored back to back.
#[derive(Default)]
struct Block {
    /// The text of all lines, one character per cell.
    text: String,
    /// For each line, where its text ends in `text`.
    text_end: Vec<u32>,
    /// For each line, its length in cells.
    cols: Vec<u32>,
    /// The runs of all lines.
    runs: Vec<Run>,
    /// For each line, where its runs end in `runs`.
    run_end: Vec<u32>,
    /// Rows that these lines take at the archive's width.
    rows: usize,
}

impl Block {
    fn lines(&self) -> usize {
        self.cols.len()
    }

    fn text_of(&self, line: usize) -> &str {
        let start = if line == 0 { 0 } else { self.text_end[line - 1] as usize };
        &self.text[start..self.text_end[line] as usize]
    }

    fn runs_of(&self, line: usize) -> &[Run] {
        let start = if line == 0 { 0 } else { self.run_end[line - 1] as usize };
        &self.runs[start..self.run_end[line] as usize]
    }

    fn count_rows(&mut self, width: usize) {
        self.rows = self.cols.iter().map(|cols| rows_of(*cols, width)).sum();
    }

    /// Starts a new, empty line.
    fn begin_line(&mut self) {
        self.text_end.push(self.text.len() as u32);
        self.cols.push(0);
        self.run_end.push(self.runs.len() as u32);
    }

    /// Adds cells to the end of the last line.
    fn extend_line(&mut self, cells: &[Cell]) {
        let line = self.lines() - 1;
        let first_run = if line == 0 { 0 } else { self.run_end[line - 1] as usize };
        let mut col = self.cols[line];
        for cell in cells {
            self.text.push(if cell.c == '\0' { ' ' } else { cell.c });
            let (fg, bg, flags) = style(cell);
            if !is_default((fg, bg, flags)) {
                match self.runs[first_run..].last_mut() {
                    Some(run)
                        if run.start + run.len == col && (run.fg, run.bg, run.flags) == (fg, bg, flags) =>
                    {
                        run.len += 1;
                    }
                    _ => self.runs.push(Run { start: col, len: 1, fg, bg, flags }),
                }
            }
            col += 1;
        }
        self.cols[line] = col;
        self.text_end[line] = self.text.len() as u32;
        self.run_end[line] = self.runs.len() as u32;
    }

    fn bytes(&self) -> usize {
        self.text.capacity()
            + 4 * (self.text_end.capacity() + self.cols.capacity() + self.run_end.capacity())
            + self.runs.capacity() * std::mem::size_of::<Run>()
    }
}

/// The store. See the module documentation.
pub struct Archive {
    blocks: VecDeque<Block>,
    /// Width of the window in cells; decides how many rows a line takes.
    width: usize,
    /// Rows of all lines at `width`.
    rows: usize,
    lines: usize,
    max_lines: usize,
    /// The last row that was pushed was wrapped: the next one continues
    /// the same line.
    open: bool,
}

impl Archive {
    /// An empty archive for a window `width` cells wide that keeps about
    /// `max_lines` lines (it drops whole blocks).
    pub fn new(width: usize, max_lines: usize) -> Self {
        Self { blocks: VecDeque::new(), width: width.max(1), rows: 0, lines: 0, max_lines, open: false }
    }

    /// Rows of all lines at the current width.
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Logical lines in the archive.
    pub fn lines(&self) -> usize {
        self.lines
    }

    pub fn width(&self) -> usize {
        self.width
    }

    /// Bytes of memory the lines take.
    pub fn bytes(&self) -> usize {
        self.blocks.iter().map(Block::bytes).sum()
    }

    pub fn clear(&mut self) {
        self.blocks.clear();
        self.rows = 0;
        self.lines = 0;
        self.open = false;
    }

    /// Tells the archive how wide the window is now.
    pub fn set_width(&mut self, width: usize) {
        let width = width.max(1);
        if width == self.width {
            return;
        }
        self.width = width;
        self.rows = 0;
        for block in &mut self.blocks {
            block.count_rows(width);
            self.rows += block.rows;
        }
    }

    /// Adds one row of the terminal's grid, the next older-to-newer row
    /// after the one pushed before. `wraps` says that the terminal wrapped
    /// this row: the row after it belongs to the same line.
    pub fn push_row(&mut self, cells: &[Cell], wraps: bool) {
        // A row that wraps is full; any other ends in blanks that say nothing.
        let mut cells = cells;
        if wraps {
            while let Some((last, rest)) = cells.split_last() {
                if !last.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                    break;
                }
                cells = rest;
            }
        } else {
            while let Some((last, rest)) = cells.split_last() {
                if !is_blank(last) {
                    break;
                }
                cells = rest;
            }
        }

        if !self.open {
            if self.blocks.back().is_none_or(|block| block.lines() >= BLOCK_LINES) {
                self.blocks.push_back(Block::default());
            }
            let block = self.blocks.back_mut().expect("a block was just added");
            block.begin_line();
            block.rows += 1;
            self.rows += 1;
            self.lines += 1;
        }

        let width = self.width;
        let block = self.blocks.back_mut().expect("an open line has a block");
        let line = block.lines() - 1;
        let rows_before = rows_of(block.cols[line], width);
        block.extend_line(cells);
        let grown = rows_of(block.cols[line], width) - rows_before;
        block.rows += grown;
        self.rows += grown;
        self.open = wraps;

        while self.lines > self.max_lines && self.blocks.len() > 1 {
            let oldest = self.blocks.pop_front().expect("there are two blocks");
            self.rows -= oldest.rows;
            self.lines -= oldest.lines();
        }
    }

    /// Finds row `row`: its block, its line in the block, and which row of
    /// that line it is.
    fn locate(&self, row: usize) -> Option<(&Block, usize, usize)> {
        let mut first = 0;
        for block in &self.blocks {
            if row >= first + block.rows {
                first += block.rows;
                continue;
            }
            let mut first_of_line = first;
            for line in 0..block.lines() {
                let rows = rows_of(block.cols[line], self.width);
                if row < first_of_line + rows {
                    return Some((block, line, row - first_of_line));
                }
                first_of_line += rows;
            }
        }
        None
    }

    /// Reads row `row` (0 is the oldest) into `out`: one cell per column,
    /// without trailing blanks. `out` is emptied first; a row that does not
    /// exist leaves it empty.
    pub fn read_row(&self, row: usize, out: &mut Vec<Cell>) {
        out.clear();
        let Some((block, line, sub)) = self.locate(row) else {
            return;
        };
        let (width, start) = (self.width, sub * self.width);
        let end = start + width;
        out.extend(block.text_of(line).chars().skip(start).take(width).map(|c| Cell { c, ..Cell::default() }));
        for run in block.runs_of(line) {
            let (run_start, run_end) = (run.start as usize, (run.start + run.len) as usize);
            for col in run_start.max(start)..run_end.min(end).min(start + out.len()) {
                let cell = &mut out[col - start];
                cell.fg = run.fg;
                cell.bg = run.bg;
                cell.flags = run.flags;
            }
        }
    }

    /// Whether row `row` runs on into the next row: it is not the last row
    /// of its line.
    pub fn row_wraps(&self, row: usize) -> bool {
        self.locate(row).is_some_and(|(block, line, sub)| {
            sub + 1 < rows_of(block.cols[line], self.width)
                || (self.open && std::ptr::eq(block, self.blocks.back().unwrap()) && line + 1 == block.lines())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::vte::ansi::Rgb;

    const RED: Color = Color::Named(NamedColor::Red);

    fn plain(text: &str, width: usize) -> Vec<Cell> {
        let mut cells: Vec<Cell> = text.chars().map(|c| Cell { c, ..Cell::default() }).collect();
        cells.resize(width, Cell::default());
        cells
    }

    fn text(cells: &[Cell]) -> String {
        cells.iter().map(|cell| cell.c).collect()
    }

    fn row(archive: &Archive, row: usize) -> Vec<Cell> {
        let mut out = vec![Cell::default(); 3]; // must be emptied
        archive.read_row(row, &mut out);
        out
    }

    fn all_rows(archive: &Archive) -> Vec<String> {
        (0..archive.rows()).map(|r| text(&row(archive, r))).collect()
    }

    #[test]
    fn lines_come_back_without_trailing_blanks() {
        let mut archive = Archive::new(10, 1000);
        archive.push_row(&plain("hello", 10), false);
        archive.push_row(&plain("", 10), false);
        archive.push_row(&plain("  x", 10), false);
        assert_eq!((archive.lines(), archive.rows()), (3, 3));
        assert_eq!(all_rows(&archive), ["hello", "", "  x"]);
        assert!(row(&archive, 3).is_empty());
    }

    #[test]
    fn wrapped_rows_are_one_line_and_rewrap_with_the_width() {
        let mut archive = Archive::new(10, 1000);
        archive.push_row(&plain("before", 10), false);
        archive.push_row(&plain("0123456789", 10), true);
        archive.push_row(&plain("abcdefghij", 10), true);
        archive.push_row(&plain("XYZ", 10), false);
        archive.push_row(&plain("after", 10), false);
        assert_eq!((archive.lines(), archive.rows()), (3, 5));
        assert_eq!(all_rows(&archive), ["before", "0123456789", "abcdefghij", "XYZ", "after"]);

        archive.set_width(16);
        assert_eq!(archive.rows(), 4);
        assert_eq!(all_rows(&archive), ["before", "0123456789abcdef", "ghijXYZ", "after"]);

        // Rows that run on into the next one say so.
        let wraps: Vec<bool> = (0..4).map(|r| archive.row_wraps(r)).collect();
        assert_eq!(wraps, [false, true, false, false]);

        archive.set_width(4);
        assert_eq!(
            all_rows(&archive),
            ["befo", "re", "0123", "4567", "89ab", "cdef", "ghij", "XYZ", "afte", "r"]
        );

        archive.set_width(100);
        assert_eq!(all_rows(&archive), ["before", "0123456789abcdefghijXYZ", "after"]);
    }

    #[test]
    fn styles_survive_and_follow_the_text_when_it_rewraps() {
        let mut cells = plain("ok error: bad", 20);
        for cell in &mut cells[3..9] {
            cell.fg = RED;
            cell.flags = Flags::BOLD;
        }
        cells[12].bg = Color::Spec(Rgb { r: 1, g: 2, b: 3 });
        // A coloured blank at the end is not a trailing blank.
        cells[15].bg = Color::Indexed(4);

        let mut archive = Archive::new(20, 1000);
        archive.push_row(&cells, false);
        let read = row(&archive, 0);
        assert_eq!(read.len(), 16);
        assert_eq!(read[..], cells[..16]);

        // At width 5 the bold red "error:" is split over two rows.
        archive.set_width(5);
        assert_eq!(all_rows(&archive), ["ok er", "ror: ", "bad  ", " "]);
        let (first, second) = (row(&archive, 0), row(&archive, 1));
        assert_eq!(first.iter().map(|c| c.fg == RED).collect::<Vec<_>>(), [false, false, false, true, true]);
        assert_eq!(second.iter().map(|c| c.fg == RED).collect::<Vec<_>>(), [true, true, true, true, false]);
        assert!(second[0].flags.contains(Flags::BOLD));
        assert_eq!(row(&archive, 3)[0].bg, Color::Indexed(4));
    }

    #[test]
    fn layout_flags_are_not_kept() {
        let mut cells = plain("0123456789", 10);
        cells[9].flags = Flags::WRAPLINE | Flags::UNDERLINE;
        let mut archive = Archive::new(10, 1000);
        archive.push_row(&cells, true);
        archive.push_row(&plain("end", 10), false);
        assert_eq!(row(&archive, 0)[9].flags, Flags::UNDERLINE);
    }

    #[test]
    fn a_line_can_stay_open_across_pushes_and_blocks_fill_up() {
        let mut archive = Archive::new(10, 100_000);
        for n in 0..BLOCK_LINES * 2 + 5 {
            archive.push_row(&plain(&format!("{n}"), 10), false);
        }
        // A long line that is still going when the next batch arrives.
        archive.push_row(&plain("aaaaaaaaaa", 10), true);
        assert_eq!(archive.rows(), BLOCK_LINES * 2 + 6);
        archive.push_row(&plain("bbbbbbbbbb", 10), true);
        archive.push_row(&plain("c", 10), false);
        assert_eq!(archive.lines(), BLOCK_LINES * 2 + 6);
        assert_eq!(archive.rows(), BLOCK_LINES * 2 + 8);

        let rows = all_rows(&archive);
        assert_eq!(rows[BLOCK_LINES + 3], format!("{}", BLOCK_LINES + 3));
        assert_eq!(rows[rows.len() - 3..], ["aaaaaaaaaa", "bbbbbbbbbb", "c"]);
    }

    #[test]
    fn the_oldest_block_goes_when_the_limit_is_passed() {
        let mut archive = Archive::new(10, BLOCK_LINES + 10);
        for n in 0..BLOCK_LINES + 10 {
            archive.push_row(&plain(&format!("{n}"), 10), false);
        }
        assert_eq!(archive.lines(), BLOCK_LINES + 10);
        archive.push_row(&plain("one more", 10), false);
        assert_eq!((archive.lines(), archive.rows()), (11, 11));
        assert_eq!(text(&row(&archive, 0)), format!("{BLOCK_LINES}"));
        assert_eq!(text(&row(&archive, 10)), "one more");
    }

    #[test]
    fn clear_empties_it() {
        let mut archive = Archive::new(10, 1000);
        archive.push_row(&plain("0123456789", 10), true);
        archive.clear();
        assert_eq!((archive.lines(), archive.rows(), archive.bytes()), (0, 0, 0));
        // The open line is forgotten too.
        archive.push_row(&plain("new", 10), false);
        assert_eq!(all_rows(&archive), ["new"]);
    }

    #[test]
    fn a_plain_line_costs_its_text_and_twelve_bytes() {
        let mut archive = Archive::new(100, 100_000);
        for _ in 0..BLOCK_LINES {
            archive.push_row(&plain("forty characters of ordinary output here", 100), false);
        }
        // Vectors grow in steps, so allow for some slack.
        let per_line = archive.bytes() as f32 / BLOCK_LINES as f32;
        assert!((52.0..110.0).contains(&per_line), "{per_line} bytes per line");
    }
}
