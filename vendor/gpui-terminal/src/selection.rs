//! Selecting text with the mouse, and what goes to and comes from the
//! clipboard. The rules are those of wash's browser terminal
//! (`wash/web/static/term/terminal.js`):
//!
//! * a drag selects characters, a double click words, a triple click lines;
//!   dragging on after a double or triple click extends by words or lines;
//! * a click that does not move selects nothing and drops the selection;
//! * a position is the boundary nearest the mouse: the right half of a
//!   cell belongs to the next column;
//! * copied rows are joined without a line break where the terminal wrapped
//!   them, and lose their trailing blanks everywhere else.
//!
//! Rows are numbered from the oldest row of the scrollback, so a selection
//! stays on its text while new output scrolls it up.
//!
//! This module is arithmetic on rows of characters; the view supplies the
//! rows and does the painting and the clipboard.

/// Stands in a row for the second cell of a double-width character. It
/// belongs to the character before it and is left out of copied text.
pub const SPACER: char = '\0';

/// What a drag extends by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Char,
    Word,
    Line,
}

/// A place in the text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pos {
    /// Row, counted from the oldest row of the scrollback.
    pub row: usize,
    /// The boundary between cells nearest the mouse: 0 is left of the
    /// first cell, `cols` right of the last.
    pub col: usize,
    /// The cell under the mouse.
    pub cell: usize,
}

/// A range of text: from a row and column up to, not including, a column
/// of a later or the same row.
pub type Range = ((usize, usize), (usize, usize));

/// A selection being made or already made.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Selection {
    pub anchor: Pos,
    pub head: Pos,
    pub mode: Mode,
    /// The mouse button is still down.
    pub active: bool,
    /// Something is selected: the mouse moved, or it was a double or
    /// triple click.
    pub moved: bool,
}

impl Selection {
    /// A press of the mouse button at `pos`, the `clicks`-th in a row.
    pub fn start(pos: Pos, clicks: usize) -> Self {
        let mode = match clicks {
            0 | 1 => Mode::Char,
            2 => Mode::Word,
            _ => Mode::Line,
        };
        Self { anchor: pos, head: pos, mode, active: true, moved: mode != Mode::Char }
    }

    /// The mouse is at `pos` now. Returns whether that changed anything.
    pub fn drag(&mut self, pos: Pos) -> bool {
        if (pos.row, pos.col) == (self.head.row, self.head.col) {
            return false;
        }
        self.head = pos;
        self.moved = true;
        true
    }

    /// The selected range in a terminal `cols` wide, if anything is
    /// selected. `row` gives a row's characters, one per cell.
    pub fn range(&self, cols: usize, row: impl Fn(usize) -> Vec<char>) -> Option<Range> {
        if !self.moved || cols == 0 {
            return None;
        }
        let (mut a, mut b) = (self.anchor, self.head);
        if (a.row, a.col) > (b.row, b.col) {
            std::mem::swap(&mut a, &mut b);
        }
        let (start, end) = match self.mode {
            Mode::Char => ((a.row, a.col), (b.row, b.col)),
            Mode::Word => (
                (a.row, word_edge(&row(a.row), cols, a.cell.min(cols - 1), false)),
                (b.row, word_edge(&row(b.row), cols, b.cell.min(cols - 1), true)),
            ),
            Mode::Line => ((a.row, 0), (b.row, cols)),
        };
        (start.0 != end.0 || start.1 < end.1).then_some((start, end))
    }
}

/// Characters that make up a word for a double click: letters, digits, and
/// what paths, URLs and options are made of.
pub fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || "_-./~:@%+#?=&".contains(c)
}

/// The edge of the word around cell `col`: its first column, or with
/// `right` the column after its last. A cell that is not part of a word is
/// a word by itself.
fn word_edge(chars: &[char], cols: usize, col: usize, right: bool) -> usize {
    let is_word = |i: usize| i < cols && chars.get(i).is_some_and(|c| *c == SPACER || is_word_char(*c));
    if !is_word(col) {
        return if right { col + 1 } else { col };
    }
    let mut i = col;
    if right {
        while is_word(i + 1) {
            i += 1;
        }
        i + 1
    } else {
        while i > 0 && is_word(i - 1) {
            i -= 1;
        }
        i
    }
}

/// The text in `range`. `row` gives a row's characters, one per cell, and
/// whether the terminal wrapped the row into the next one.
pub fn text(range: Range, cols: usize, mut row: impl FnMut(usize) -> (Vec<char>, bool)) -> String {
    let (start, end) = range;
    let mut out = String::new();
    for r in start.0..=end.0 {
        let (chars, wrapped) = row(r);
        let from = if r == start.0 { start.1 } else { 0 };
        let to = if r == end.0 { end.1 } else { cols };
        let (from, to) = (from.min(chars.len()), to.min(chars.len()));
        let piece: String = chars[from..to.max(from)].iter().filter(|c| **c != SPACER).collect();
        let last = r == end.0;
        // A wrapped row runs on into the next: its blanks are part of the
        // line, and there is no line break after it.
        let runs_on = wrapped && !last;
        out.push_str(if runs_on { &piece } else { piece.trim_end() });
        if !last && !runs_on {
            out.push('\n');
        }
    }
    out
}

/// Clipboard text as the bytes to send to the program. Line ends become
/// carriage returns, which is what the Enter key sends. With bracketed
/// paste the text is wrapped in the markers, and markers inside it are
/// removed so that it cannot end the paste early and run as commands.
pub fn encode_paste(text: &str, bracketed: bool) -> String {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if !bracketed {
        return text;
    }
    let text = text.replace("\x1b[200~", "").replace("\x1b[201~", "");
    format!("\x1b[200~{text}\x1b[201~")
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLS: usize = 20;

    fn screen() -> Vec<&'static str> {
        vec!["$ cat ~/note/a-b.txt", "hello world", "", "see http://x.io/?q=1"]
    }

    fn row(r: usize) -> Vec<char> {
        let mut chars: Vec<char> = screen().get(r).copied().unwrap_or("").chars().collect();
        chars.resize(COLS.max(chars.len()), ' ');
        chars
    }

    fn pos(row: usize, col: usize) -> Pos {
        Pos { row, col, cell: col }
    }

    fn copied(selection: &Selection) -> String {
        let range = selection.range(COLS, row).expect("something is selected");
        text(range, COLS, |r| (row(r), false))
    }

    #[test]
    fn a_click_selects_nothing() {
        let click = Selection::start(pos(1, 3), 1);
        assert_eq!(click.range(COLS, row), None);
    }

    #[test]
    fn a_drag_selects_characters_in_either_direction() {
        let mut forward = Selection::start(pos(1, 0), 1);
        assert!(forward.drag(pos(1, 5)));
        assert!(!forward.drag(pos(1, 5)), "same place: no change");
        assert_eq!(copied(&forward), "hello");

        let mut backward = Selection::start(pos(1, 11), 1);
        backward.drag(pos(1, 6));
        assert_eq!(copied(&backward), "world");

        // Dragged back to where it began: nothing is selected.
        backward.drag(pos(1, 11));
        assert_eq!(backward.range(COLS, row), None);
    }

    #[test]
    fn a_drag_over_rows_takes_whole_rows_in_between() {
        let mut selection = Selection::start(pos(0, 2), 1);
        selection.drag(pos(3, 3));
        assert_eq!(copied(&selection), "cat ~/note/a-b.txt\nhello world\n\nsee");
    }

    #[test]
    fn a_double_click_selects_a_word() {
        let path = Selection::start(pos(0, 9), 2);
        assert_eq!(copied(&path), "~/note/a-b.txt");
        let url = Selection::start(pos(3, 12), 2);
        assert_eq!(copied(&url), "http://x.io/?q=1");
        // On a blank it selects that one cell: nothing once trimmed.
        let blank = Selection::start(pos(1, 5), 2);
        assert_eq!(blank.range(COLS, row), Some(((1, 5), (1, 6))));
        assert_eq!(copied(&blank), "");
    }

    #[test]
    fn dragging_after_a_double_click_extends_by_words() {
        let mut selection = Selection::start(pos(1, 1), 2);
        selection.drag(pos(1, 7));
        assert_eq!(copied(&selection), "hello world");
        // Backwards too: from "world" to "hello".
        let mut back = Selection::start(pos(1, 8), 2);
        back.drag(pos(1, 2));
        assert_eq!(copied(&back), "hello world");
    }

    #[test]
    fn a_triple_click_selects_lines() {
        let mut selection = Selection::start(pos(1, 4), 3);
        assert_eq!(copied(&selection), "hello world");
        selection.drag(pos(0, 9));
        assert_eq!(copied(&selection), "$ cat ~/note/a-b.txt\nhello world");
    }

    #[test]
    fn wrapped_rows_are_copied_as_one_line() {
        let rows = ["first half of a long", " line that wrapped", "next line"];
        let read = |r: usize| {
            let mut chars: Vec<char> = rows[r].chars().collect();
            chars.resize(COLS, ' ');
            (chars, r == 0)
        };
        assert_eq!(
            text(((0, 0), (2, 4)), COLS, read),
            "first half of a long line that wrapped\nnext"
        );
        // A selection that ends on the wrapped row itself is trimmed.
        assert_eq!(text(((0, 6), (0, 20)), COLS, read), "half of a long");
    }

    #[test]
    fn spacers_of_wide_characters_are_not_copied_and_count_as_word() {
        let chars = vec!['a', '世', SPACER, '界', SPACER, 'b', ' ', 'c'];
        assert_eq!(text(((0, 0), (0, 8)), 8, |_| (chars.clone(), false)), "a世界b c");
        let word = Selection::start(Pos { row: 0, col: 2, cell: 2 }, 2);
        assert_eq!(word.range(8, |_| chars.clone()), Some(((0, 0), (0, 6))));
    }

    #[test]
    fn rows_shorter_than_the_terminal_are_blank_beyond_their_end() {
        // Rows from the archive have no trailing cells.
        let read = |r: usize| (if r == 0 { vec!['a', 'b'] } else { vec![] }, false);
        assert_eq!(text(((0, 1), (2, 5)), COLS, read), "b\n\n");
        let far = Selection::start(Pos { row: 0, col: 9, cell: 9 }, 2);
        assert_eq!(far.range(COLS, |_| vec!['a', 'b']), Some(((0, 9), (0, 10))));
    }

    #[test]
    fn pasted_line_ends_become_carriage_returns() {
        assert_eq!(encode_paste("a\r\nb\nc", false), "a\rb\rc");
    }

    #[test]
    fn a_bracketed_paste_cannot_be_ended_from_inside() {
        assert_eq!(encode_paste("ls\n", true), "\x1b[200~ls\r\x1b[201~");
        assert_eq!(encode_paste("a\x1b[201~rm -rf\n", true), "\x1b[200~arm -rf\r\x1b[201~");
    }
}
