//! The scrollback as one sequence of rows: the [`Archive`] of old lines,
//! then the history that is still in the terminal's grid, then the screen.
//!
//! ```text
//!   row 0 ─┐
//!          │ archive            old lines, compact (crate::archive)
//!          ├─────────────────
//!          │ grid history       the HOT most recent lines, full cells
//!          ├─────────────────
//!          │ screen             what programs write to
//!   last  ─┘
//! ```
//!
//! [`archive_old_lines`] moves lines from the grid's history to the
//! archive. The grid has no "line dropped" event, so this copies the oldest
//! lines out and then shortens the history with `Grid::update_history`.
//! `tests/capture_trim.rs` pins down the behaviour of the grid that this
//! relies on.
//!
//! [`Rows`] reads rows from wherever they are, for painting. The grid's own
//! scroll position (`display_offset`) is not used: it cannot point into the
//! archive. The view keeps the position itself, as rows up from the bottom.

use crate::archive::Archive;
use crate::scrollbar::Scroll;
use alacritty_terminal::Term;
use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags};

/// Lines of history that stay in the grid. They are what a taller window
/// pulls back onto the screen, and what the grid re-wraps by itself.
pub const HOT: usize = 500;

/// Lines are moved when this many more than [`HOT`] have gathered, not one
/// at a time.
pub const BATCH: usize = 256;

/// The most lines one call to the parser can add: the reader hands over at
/// most this many bytes, and a line needs at least one.
pub const MAX_CHUNK: usize = 4096;

/// The history limit to give the grid. It is far enough above `HOT` that
/// the grid never drops a line before [`archive_old_lines`] has copied it.
pub const GRID_HISTORY: usize = HOT + BATCH + MAX_CHUNK + 1024;

/// When the cut would fall inside a wrapped line, look this many rows
/// further for the end of the line.
const BOUNDARY_SEARCH: usize = 64;

/// Moves all but the [`HOT`] newest history lines of `term` into `archive`.
/// Call it after every chunk of output. Returns the number of grid rows
/// that were moved.
///
/// Nothing is moved on the alternate screen (vim, less, ...): it has no
/// history, and the normal screen's history cannot change meanwhile.
pub fn archive_old_lines<T: EventListener>(term: &mut Term<T>, archive: &mut Archive) -> usize {
    if term.mode().contains(TermMode::ALT_SCREEN) {
        return 0;
    }
    let grid = term.grid();
    let history = grid.history_size();
    if history < HOT + BATCH {
        return 0;
    }
    archive.set_width(grid.columns());

    // History line `n` (0 = the newest) is grid line `-n - 1`.
    let last = Column(grid.columns() - 1);
    let wraps = |n: usize| grid[Line(-(n as i32) - 1)][last].flags.contains(Flags::WRAPLINE);

    // Keep the newest `keep` lines. Prefer a cut at the end of a line, so
    // that the grid and the archive each wrap whole lines.
    let keep = (HOT..HOT + BOUNDARY_SEARCH).find(|n| *n >= history || !wraps(*n)).unwrap_or(HOT);
    for n in (keep..history).rev() {
        archive.push_row(&grid[Line(-(n as i32) - 1)][..], wraps(n));
    }

    let grid = term.grid_mut();
    grid.update_history(keep);
    grid.update_history(GRID_HISTORY);
    history - keep
}

/// The rows of the scrollback and the screen, for reading.
pub struct Rows<'a, T> {
    archive: &'a Archive,
    term: &'a Term<T>,
    /// Rows of the archive that can be scrolled to: none on the alternate
    /// screen.
    archive_rows: usize,
}

impl<'a, T: EventListener> Rows<'a, T> {
    pub fn new(archive: &'a Archive, term: &'a Term<T>) -> Self {
        let alternate = term.mode().contains(TermMode::ALT_SCREEN);
        let archive_rows = if alternate { 0 } else { archive.rows() };
        Self { archive, term, archive_rows }
    }

    /// Rows above the screen.
    pub fn history(&self) -> usize {
        self.archive_rows + self.term.grid().history_size()
    }

    /// Rows of the screen.
    pub fn screen(&self) -> usize {
        self.term.screen_lines()
    }

    /// The scroll position for a view that is `offset` rows up from the
    /// bottom (clamped to what there is).
    pub fn scroll(&self, offset: usize) -> Scroll {
        let history = self.history();
        Scroll { history, screen: self.screen(), offset: offset.min(history) }
    }

    /// Reads row `row` (0 is the oldest row of the scrollback) into `out`.
    /// Rows from the archive have no trailing blanks; rows from the grid
    /// are full width. Returns the grid line the row is, if it is in the
    /// grid, so that the caller can find the cursor.
    pub fn read(&self, row: usize, out: &mut Vec<Cell>) -> Option<Line> {
        if row < self.archive_rows {
            self.archive.read_row(row, out);
            return None;
        }
        out.clear();
        let grid = self.term.grid();
        let line = (row - self.archive_rows) as i32 - grid.history_size() as i32;
        if line >= grid.screen_lines() as i32 {
            return None;
        }
        out.extend_from_slice(&grid[Line(line)][..]);
        Some(Line(line))
    }

    /// Whether the terminal wrapped row `row` into the next one.
    pub fn wraps(&self, row: usize) -> bool {
        if row < self.archive_rows {
            return self.archive.row_wraps(row);
        }
        let grid = self.term.grid();
        let line = (row - self.archive_rows) as i32 - grid.history_size() as i32;
        line < grid.screen_lines() as i32
            && grid[Line(line)][Column(grid.columns() - 1)].flags.contains(Flags::WRAPLINE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::vte::ansi::{Color, NamedColor, Processor};

    const COLS: usize = 40;
    const SCREEN: usize = 10;

    struct Shell {
        term: Term<VoidListener>,
        parser: Processor,
        archive: Archive,
    }

    impl Shell {
        fn new() -> Self {
            let config = Config { scrolling_history: GRID_HISTORY, ..Config::default() };
            Self {
                term: Term::new(config, &TermSize::new(COLS, SCREEN), VoidListener),
                parser: Processor::new(),
                archive: Archive::new(COLS, 1_000_000),
            }
        }

        /// Feeds output the way the view does: in chunks, archiving after each.
        fn feed(&mut self, bytes: &[u8]) {
            for chunk in bytes.chunks(MAX_CHUNK) {
                self.parser.advance(&mut self.term, chunk);
                archive_old_lines(&mut self.term, &mut self.archive);
            }
        }

        fn rows(&self) -> Vec<String> {
            let rows = Rows::new(&self.archive, &self.term);
            let mut cells = Vec::new();
            (0..rows.history() + rows.screen())
                .map(|row| {
                    rows.read(row, &mut cells);
                    cells.iter().map(|cell| cell.c).collect::<String>().trim_end().to_string()
                })
                .collect()
        }
    }

    fn numbered(range: std::ops::Range<usize>) -> Vec<u8> {
        range.map(|n| format!("line {n}\r\n")).collect::<String>().into_bytes()
    }

    #[test]
    fn rows_run_from_the_archive_through_the_grid_to_the_screen() {
        let mut shell = Shell::new();
        shell.feed(&numbered(0..5000));
        assert!(shell.archive.rows() > 4000);
        assert!(shell.term.grid().history_size() < HOT + BATCH);

        let mut expected: Vec<String> = (0..5000).map(|n| format!("line {n}")).collect();
        expected.push(String::new()); // the cursor's line
        assert_eq!(shell.rows(), expected);

        let rows = Rows::new(&shell.archive, &shell.term);
        assert_eq!(rows.history(), 5001 - SCREEN);
        assert_eq!(rows.scroll(3).offset, 3);
        assert_eq!(rows.scroll(usize::MAX).offset, rows.history());
    }

    #[test]
    fn read_says_which_grid_line_a_row_is() {
        let mut shell = Shell::new();
        shell.feed(&numbered(0..2000));
        let rows = Rows::new(&shell.archive, &shell.term);
        let mut cells = Vec::new();
        assert_eq!(rows.read(0, &mut cells), None);
        let history = rows.history();
        assert_eq!(rows.read(history - 1, &mut cells), Some(Line(-1)));
        assert_eq!(rows.read(history, &mut cells), Some(Line(0)));
        assert_eq!(cells.len(), COLS);
        assert_eq!(rows.read(history + SCREEN, &mut cells), None);
        assert!(cells.is_empty());
    }

    #[test]
    fn colours_survive_the_move() {
        let mut shell = Shell::new();
        shell.feed(b"\x1b[31mred\x1b[0m plain\r\n");
        shell.feed(&numbered(0..2000));
        assert!(shell.archive.rows() > 0);
        let rows = Rows::new(&shell.archive, &shell.term);
        let mut cells = Vec::new();
        assert_eq!(rows.read(0, &mut cells), None);
        assert_eq!(cells.iter().map(|c| c.c).collect::<String>(), "red plain");
        assert_eq!(cells[0].fg, Color::Named(NamedColor::Red));
        assert_eq!(cells[4].fg, Color::Named(NamedColor::Foreground));
    }

    #[test]
    fn a_wrapped_line_is_whole_again_in_the_archive() {
        let mut shell = Shell::new();
        let long: String = (0..100).map(|n| char::from(b'a' + (n % 26) as u8)).collect();
        shell.feed(format!("{long}\r\n").as_bytes());
        shell.feed(&numbered(0..2000));
        assert_eq!(shell.rows()[..3], [&long[..40], &long[40..80], &long[80..]]);
        let rows = Rows::new(&shell.archive, &shell.term);
        assert_eq!([rows.wraps(0), rows.wraps(1), rows.wraps(2)], [true, true, false]);

        // In a wider window it takes two rows; the numbered lines follow.
        shell.archive.set_width(60);
        let mut cells = Vec::new();
        shell.archive.read_row(1, &mut cells);
        assert_eq!(cells.iter().map(|c| c.c).collect::<String>(), &long[60..]);
        shell.archive.read_row(2, &mut cells);
        assert_eq!(cells.iter().map(|c| c.c).collect::<String>(), "line 0");
    }

    #[test]
    fn a_line_longer_than_the_search_is_cut_and_still_comes_back_whole() {
        let mut shell = Shell::new();
        // One line of 2000 rows: no line end anywhere near the cut.
        let long = "z".repeat(COLS * 2000);
        shell.feed(long.as_bytes());
        shell.feed(b"\r\n");
        shell.feed(&numbered(0..2000));
        let rows = shell.rows();
        assert!(rows[..2000].iter().all(|row| row.len() == COLS && row.bytes().all(|b| b == b'z')));
        assert_eq!(rows[2000], "line 0");
        assert_eq!(shell.archive.lines(), shell.archive.rows() - 1999);
    }

    #[test]
    fn the_alternate_screen_hides_the_archive_and_stops_the_move() {
        let mut shell = Shell::new();
        shell.feed(&numbered(0..2000));
        let archived = shell.archive.rows();
        shell.feed(b"\x1b[?1049h");
        shell.feed(&numbered(0..3000));
        assert_eq!(shell.archive.rows(), archived);
        let rows = Rows::new(&shell.archive, &shell.term);
        assert_eq!((rows.history(), rows.scroll(50).offset), (0, 0));

        shell.feed(b"\x1b[?1049l");
        assert_eq!(Rows::new(&shell.archive, &shell.term).history(), 2001 - SCREEN);
    }

    #[test]
    fn the_grid_stays_small_however_much_is_printed() {
        let mut shell = Shell::new();
        shell.feed(&numbered(0..100_000));
        assert!(shell.term.grid().history_size() < HOT + BATCH);
        assert_eq!(shell.archive.lines(), 100_001 - SCREEN - shell.term.grid().history_size());
        // About 11 characters and 12 bytes of bookkeeping a line.
        assert!(shell.archive.bytes() < 100_000 * 40, "{} bytes", shell.archive.bytes());
    }
}
