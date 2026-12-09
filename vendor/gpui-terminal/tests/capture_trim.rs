//! Can the scrollback live outside `alacritty_terminal`?
//!
//! The plan is to keep only a short, recent history in the terminal's grid
//! and to move older lines into a compact store of our own. The library has
//! no "line evicted" event, so we would copy lines out of its history and
//! then trim the history ourselves with `Grid::update_history`. These tests
//! pin down the behaviour of the library that the plan depends on.

use alacritty_terminal::Term;
use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::term::{Config, TermMode};
use alacritty_terminal::vte::ansi::Processor;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

/// Counts the bytes that each thread has allocated, to measure what a
/// history costs. Per thread, because tests run side by side.
struct Counting;

thread_local! {
    static ALLOCATED: Cell<isize> = const { Cell::new(0) };
}

fn count(bytes: isize) {
    // The thread's storage may be gone while the thread shuts down.
    let _ = ALLOCATED.try_with(|allocated| allocated.set(allocated.get() + bytes));
}

fn allocated() -> usize {
    ALLOCATED.with(|allocated| allocated.get()).max(0) as usize
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size() as isize);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count(-(layout.size() as isize));
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

const COLS: usize = 100;
const ROWS: usize = 30;

/// Lines of recent history that stay in the grid.
const HOT: usize = 200;
/// The grid's own limit. It must be far enough above `HOT` that one chunk
/// of output cannot push a line out before we have copied it.
const LIMIT: usize = HOT + 5000;

struct Shell {
    term: Term<VoidListener>,
    parser: Processor,
    /// Our store: the lines that were moved out of the grid, oldest first.
    archive: Vec<String>,
}

impl Shell {
    fn new(history: usize) -> Self {
        let config = Config { scrolling_history: history, ..Config::default() };
        Self {
            term: Term::new(config, &TermSize::new(COLS, ROWS), VoidListener),
            parser: Processor::new(),
            archive: Vec::new(),
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.term, bytes);
    }

    fn history(&self) -> usize {
        self.term.grid().history_size()
    }

    /// The text of a grid line (negative = history), without trailing blanks.
    fn line(&self, line: i32) -> String {
        let row = &self.term.grid()[Line(line)];
        let text: String = (0..self.term.columns()).map(|c| row[Column(c)].c).collect();
        text.trim_end().to_string()
    }

    fn wraps(&self, line: i32) -> bool {
        let last = Column(self.term.columns() - 1);
        self.term.grid()[Line(line)][last].flags.contains(Flags::WRAPLINE)
    }

    /// Capture and trim: move everything older than the `HOT` most recent
    /// history lines into the archive.
    fn archive_old_lines(&mut self) {
        let history = self.history();
        if history <= HOT {
            return;
        }
        // Never cut a wrapped line in two: the newest line that goes must
        // be the end of a logical line.
        let mut keep = HOT;
        while keep < history && self.wraps(-(keep as i32) - 1) {
            keep += 1;
        }
        for line in (keep..history).rev() {
            self.archive.push(self.line(-(line as i32) - 1));
        }
        let grid = self.term.grid_mut();
        grid.update_history(keep);
        grid.update_history(LIMIT);
    }

    /// Everything in order: archive, grid history, screen.
    fn all_lines(&self) -> Vec<String> {
        let mut lines = self.archive.clone();
        let history = self.history() as i32;
        lines.extend((-history..ROWS as i32).map(|line| self.line(line)));
        lines
    }
}

fn numbered(range: std::ops::Range<usize>) -> Vec<u8> {
    range.map(|n| format!("line {n}\r\n")).collect::<String>().into_bytes()
}

#[test]
fn trimming_removes_the_oldest_lines_and_keeps_the_rest_in_place() {
    let mut shell = Shell::new(LIMIT);
    shell.feed(&numbered(0..1000));
    // 1000 lines and the empty line the cursor is on: 1001 rows, 30 on screen.
    assert_eq!(shell.history(), 1001 - ROWS);
    assert_eq!(shell.line(-(shell.history() as i32)), "line 0");
    let newest_history_line = shell.line(-1);

    shell.term.grid_mut().update_history(HOT);
    assert_eq!(shell.history(), HOT);
    // The oldest line that is left is the one HOT lines above the screen.
    assert_eq!(shell.line(-(HOT as i32)), format!("line {}", 1001 - ROWS - HOT));
    // The newer lines did not move.
    assert_eq!(shell.line(-1), newest_history_line);
    assert_eq!(shell.line(ROWS as i32 - 2), "line 999");
}

#[test]
fn the_limit_can_be_raised_again_and_history_keeps_growing() {
    let mut shell = Shell::new(LIMIT);
    shell.feed(&numbered(0..1000));
    let grid = shell.term.grid_mut();
    grid.update_history(HOT);
    grid.update_history(LIMIT);
    shell.feed(&numbered(1000..1100));
    assert_eq!(shell.history(), HOT + 100);
    assert_eq!(shell.line(ROWS as i32 - 2), "line 1099");
}

#[test]
fn capture_and_trim_loses_nothing_and_repeats_nothing() {
    let mut shell = Shell::new(LIMIT);
    // Output arrives in chunks of at most 4096 bytes, as from the PTY reader.
    let output = numbered(0..20_000);
    for chunk in output.chunks(4096) {
        shell.feed(chunk);
        shell.archive_old_lines();
        assert!(shell.history() <= HOT);
    }
    let mut expected: Vec<String> = (0..20_000).map(|n| format!("line {n}")).collect();
    expected.push(String::new()); // the line the cursor is on
    assert_eq!(shell.all_lines(), expected);
    assert_eq!(shell.archive.len(), 20_001 - ROWS - HOT);
}

#[test]
fn one_chunk_cannot_outrun_the_limit() {
    // The worst chunk is 4096 newlines. With the history at HOT before it,
    // the grid must still hold every line afterwards.
    let mut shell = Shell::new(LIMIT);
    shell.feed(&numbered(0..HOT + ROWS));
    shell.archive_old_lines();
    let before = shell.archive.len() + shell.history();
    shell.feed(&[b'\n'; 4096]);
    assert_eq!(shell.history(), before - shell.archive.len() + 4096);
    assert!(shell.history() < LIMIT);
}

#[test]
fn a_wrapped_line_is_flagged_so_it_is_never_cut_in_two() {
    let mut shell = Shell::new(LIMIT);
    let long = "x".repeat(COLS * 2 + 10);
    shell.feed(format!("{long}\r\n").as_bytes());
    shell.feed(&numbered(0..ROWS + 5));
    let top = -(shell.history() as i32);
    assert!(shell.wraps(top) && shell.wraps(top + 1));
    assert!(!shell.wraps(top + 2));
    assert_eq!(shell.line(top + 2), "x".repeat(10));
}

#[test]
fn clearing_the_history_shows_as_a_drop_we_did_not_cause() {
    let mut shell = Shell::new(LIMIT);
    shell.feed(&numbered(0..500));
    let before = shell.history();
    assert!(before > 0);
    shell.feed(b"\x1b[3J"); // erase saved lines, as `clear` and `cls` send
    assert_eq!(shell.history(), 0);
    // Output only ever adds history. A smaller number after a chunk means
    // the program cleared it, and the archive must be cleared too.
    assert!(shell.history() < before);
}

#[test]
fn the_alternate_screen_has_no_history_and_does_not_disturb_ours() {
    let mut shell = Shell::new(LIMIT);
    shell.feed(&numbered(0..500));
    let before = shell.history();
    shell.feed(b"\x1b[?1049h"); // vim, less, ...
    assert!(shell.term.mode().contains(TermMode::ALT_SCREEN));
    assert_eq!(shell.history(), 0);
    shell.feed(&numbered(0..200));
    assert_eq!(shell.history(), 0);
    shell.feed(b"\x1b[?1049l");
    assert_eq!(shell.history(), before);
    assert_eq!(shell.line(-(before as i32)), "line 0");
}

#[test]
fn a_taller_window_pulls_lines_back_out_of_the_hot_history() {
    let mut shell = Shell::new(LIMIT);
    shell.feed(&numbered(0..5000));
    shell.archive_old_lines();
    assert_eq!(shell.history(), HOT);
    let all = shell.all_lines();

    shell.term.resize(TermSize::new(COLS, ROWS + 20));
    assert_eq!(shell.history(), HOT - 20);
    let history = shell.history() as i32;
    let mut after = shell.archive.clone();
    after.extend((-history..(ROWS + 20) as i32).map(|line| shell.line(line)));
    assert_eq!(after, all);
}

#[test]
fn a_narrower_window_rewraps_the_hot_history_only() {
    let mut shell = Shell::new(LIMIT);
    let text: String = (0..400).map(|n| format!("{n:03} {}\r\n", "y".repeat(76))).collect();
    shell.feed(text.as_bytes());
    shell.archive_old_lines();
    let archived = shell.archive.len();
    assert_eq!(shell.history(), HOT);

    // 80 characters per line, 50 columns: every line is now two rows.
    shell.term.resize(TermSize::new(50, ROWS));
    assert!(shell.history() > HOT, "the grid re-wrapped its own lines");
    assert_eq!(shell.archive.len(), archived, "ours are untouched: we wrap them when we draw");
}

#[test]
fn the_scroll_position_survives_a_trim() {
    let mut shell = Shell::new(LIMIT);
    shell.feed(&numbered(0..1000));
    shell.term.scroll_display(Scroll::Delta(50));
    let top_of_view = shell.line(-50);
    shell.archive_old_lines();
    assert_eq!(shell.term.grid().display_offset(), 50);
    assert_eq!(shell.line(-50), top_of_view);

    // Scrolled further up than the hot history: the offset is clamped, so
    // our own scroll position has to take over from the grid's.
    shell.feed(&numbered(1000..2000));
    shell.term.scroll_display(Scroll::Top);
    assert!(shell.term.grid().display_offset() > HOT);
    shell.archive_old_lines();
    assert_eq!(shell.term.grid().display_offset(), HOT);
}

/// Not a pass/fail test of the library: it prints what a history costs, in
/// the grid and as plain text. Run with `--nocapture` to see the numbers.
#[test]
fn memory_of_ten_thousand_lines() {
    // A typical mix: short lines, a few long ones.
    let output: String = (0..10_000 + ROWS)
        .map(|n| match n % 10 {
            0 => format!("{n} {}\r\n", "long line of build output ".repeat(3)),
            1..=3 => "\r\n".to_string(),
            _ => format!("{n} compiling something v0.{n}\r\n"),
        })
        .collect();

    // An empty terminal is not free: the parser keeps a 2 MiB buffer for
    // synchronized updates.
    let base = allocated();
    let empty = Shell::new(LIMIT);
    let empty_bytes = allocated() - base;
    drop(empty);

    let base = allocated();
    let mut in_grid = Shell::new(10_000);
    for chunk in output.as_bytes().chunks(4096) {
        in_grid.feed(chunk);
    }
    assert_eq!(in_grid.history(), 10_000);
    let grid_bytes = allocated() - base;

    let base = allocated();
    let mut trimmed = Shell::new(LIMIT);
    for chunk in output.as_bytes().chunks(4096) {
        trimmed.feed(chunk);
        trimmed.archive_old_lines();
    }
    trimmed.archive.shrink_to_fit();
    let trimmed_bytes = allocated() - base;
    let text_bytes: usize = trimmed.archive.iter().map(|line| line.capacity()).sum();

    println!("cell size                 {} bytes", std::mem::size_of::<alacritty_terminal::term::cell::Cell>());
    println!("an empty terminal         {:>10} bytes", empty_bytes);
    println!("10,000 lines in the grid  {:>10} bytes", grid_bytes);
    println!("hot grid + text archive   {:>10} bytes", trimmed_bytes);
    println!("  of which archived text  {:>10} bytes in {} lines", text_bytes, trimmed.archive.len());

    // The grid keeps up to 1,000 spare rows for speed. Without them:
    trimmed.term.grid_mut().truncate();
    let compact_bytes = allocated() - base;
    println!("  after Grid::truncate    {:>10} bytes", compact_bytes);

    // Same content. The plain grid is one line short: its limit of 10,000
    // was reached, and it dropped its oldest line. Ours has no such limit.
    let (ours, theirs) = (trimmed.all_lines(), in_grid.all_lines());
    assert_eq!(ours.len(), theirs.len() + 1);
    assert!(ours[1..] == theirs[..], "the lines differ");


    // The grid's storage really is given back, not just hidden.
    assert!(trimmed_bytes * 4 < grid_bytes, "{trimmed_bytes} vs {grid_bytes}");
}
