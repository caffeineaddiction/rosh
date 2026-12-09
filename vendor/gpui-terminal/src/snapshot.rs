//! The screen as escape sequences: output that, written to an empty
//! terminal of the same size, draws what this terminal shows now.
//!
//! A recording that starts in the middle of a session begins with it, so
//! that playback does not start on an empty screen. It carries the text,
//! colours and attributes of the screen and the cursor's place. It does not
//! carry the scrollback, nor modes the program has set (mouse tracking,
//! a hidden cursor, ...) except the alternate screen.

use alacritty_terminal::Term;
use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::Line;
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::vte::ansi::{Color, NamedColor};
use std::fmt::Write;

type Style = (Color, Color, Flags);

const DEFAULT: Style = (
    Color::Named(NamedColor::Foreground),
    Color::Named(NamedColor::Background),
    Flags::empty(),
);

/// The attributes that have an escape sequence here.
const ATTRIBUTES: [(Flags, u8); 7] = [
    (Flags::BOLD, 1),
    (Flags::DIM, 2),
    (Flags::ITALIC, 3),
    (Flags::UNDERLINE, 4),
    (Flags::INVERSE, 7),
    (Flags::HIDDEN, 8),
    (Flags::STRIKEOUT, 9),
];

fn style(cell: &Cell) -> Style {
    let shown = ATTRIBUTES.iter().fold(Flags::empty(), |all, (flag, _)| all | *flag);
    (cell.fg, cell.bg, cell.flags & shown)
}

/// Appends the parameters that select `color`; `base` is 30 for the text
/// and 40 for the background.
fn color(out: &mut String, color: Color, base: u8) {
    let _ = match color {
        Color::Named(name) => match name as usize {
            n @ 0..=7 => write!(out, ";{}", base as usize + n),
            n @ 8..=15 => write!(out, ";{}", base as usize + 60 + n - 8),
            _ => write!(out, ";{}", base + 9), // the default colour
        },
        Color::Indexed(index) => write!(out, ";{};5;{index}", base + 8),
        Color::Spec(rgb) => write!(out, ";{};2;{};{};{}", base + 8, rgb.r, rgb.g, rgb.b),
    };
}

/// Appends the sequence that sets `style` from any other style.
fn select(out: &mut String, (fg, bg, flags): Style) {
    out.push_str("\x1b[0");
    for (flag, code) in ATTRIBUTES {
        if flags.contains(flag) {
            let _ = write!(out, ";{code}");
        }
    }
    if fg != DEFAULT.0 {
        color(out, fg, 30);
    }
    if bg != DEFAULT.1 {
        color(out, bg, 40);
    }
    out.push('m');
}

/// The screen of `term` as escape sequences.
pub fn ansi_snapshot<T: EventListener>(term: &Term<T>) -> String {
    let grid = term.grid();
    let mut out = String::new();
    if term.mode().contains(TermMode::ALT_SCREEN) {
        out.push_str("\x1b[?1049h");
    }
    out.push_str("\x1b[0m\x1b[2J\x1b[H");

    // Blanks at the end of a row, and blank rows at the end of the screen,
    // are what an empty terminal has anyway.
    let blank = |cell: &Cell| (cell.c == ' ' || cell.c == '\0') && style(cell) == DEFAULT;
    let used = |line: usize| {
        let row = &grid[Line(line as i32)][..];
        row.iter().rposition(|cell| !blank(cell)).map_or(0, |last| last + 1)
    };
    let rows = (0..grid.screen_lines()).rev().find(|line| used(*line) > 0).map_or(0, |last| last + 1);

    let mut current = DEFAULT;
    for line in 0..rows {
        if line > 0 {
            out.push_str("\r\n");
        }
        let row = &grid[Line(line as i32)][..];
        let end = used(line);
        for cell in &row[..end] {
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue; // the second half of the character before it
            }
            // A cell of a picture (see `crate::graphics`) would come back
            // as a strange character in strange colours: leave it empty.
            let picture = crate::graphics::marker_of(cell).is_some();
            let (c, look) = if picture { (' ', DEFAULT) } else { (cell.c, style(cell)) };
            if look != current {
                current = look;
                select(&mut out, current);
            }
            out.push(if c == '\0' { ' ' } else { c });
        }
    }

    let cursor = grid.cursor.point;
    let _ = write!(out, "\x1b[0m\x1b[{};{}H", cursor.line.0 + 1, cursor.column.0 + 1);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::index::Column;
    use alacritty_terminal::term::Config;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::vte::ansi::Processor;

    fn term(output: &[u8]) -> Term<VoidListener> {
        let mut term = Term::new(Config::default(), &TermSize::new(30, 6), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, output);
        term
    }

    /// Everything a viewer sees: characters, styles, and the cursor.
    fn look(term: &Term<VoidListener>) -> (Vec<(char, Style)>, (i32, usize)) {
        let grid = term.grid();
        let cells = (0..grid.screen_lines())
            .flat_map(|line| (0..grid.columns()).map(move |col| (line, col)))
            .map(|(line, col)| {
                let cell = &grid[Line(line as i32)][Column(col)];
                (cell.c, style(cell))
            })
            .collect();
        (cells, (grid.cursor.point.line.0, grid.cursor.point.column.0))
    }

    #[test]
    fn a_snapshot_redraws_the_screen() {
        let original = term(
            b"plain \x1b[1;31mbold red\x1b[0m \x1b[4;38;5;208morange\x1b[0m\r\n\
              \x1b[48;2;10;20;30mrgb background\x1b[0m \x1b[7minverse\x1b[0m \x1b[92mbright\x1b[0m\r\n\
              \r\n  indented\r\n$ ls",
        );
        let copy = term(ansi_snapshot(&original).as_bytes());
        assert_eq!(look(&copy), look(&original));
        // And it says something: the text is in there.
        assert!(ansi_snapshot(&original).contains("bold red"));
    }

    #[test]
    fn empty_rows_below_the_text_are_left_out() {
        let snapshot = ansi_snapshot(&term(b"one\r\n\r\nthree\r\n"));
        assert_eq!(snapshot, "\x1b[0m\x1b[2J\x1b[Hone\r\n\r\nthree\x1b[0m\x1b[4;1H");
    }

    #[test]
    fn a_full_row_does_not_push_the_next_one_down() {
        let original = term(format!("{}\r\nnext", "x".repeat(30)).as_bytes());
        let copy = term(ansi_snapshot(&original).as_bytes());
        assert_eq!(look(&copy), look(&original));
    }

    #[test]
    fn wide_characters_come_back_once() {
        let original = term("a世界b".as_bytes());
        let copy = term(ansi_snapshot(&original).as_bytes());
        assert_eq!(look(&copy).1, look(&original).1);
        assert!(ansi_snapshot(&original).contains("a世界b"));
    }

    #[test]
    fn the_alternate_screen_is_entered_first() {
        let original = term(b"shell\x1b[?1049hvim");
        let snapshot = ansi_snapshot(&original);
        assert!(snapshot.starts_with("\x1b[?1049h"));
        let copy = term(snapshot.as_bytes());
        assert!(copy.mode().contains(TermMode::ALT_SCREEN));
        assert_eq!(look(&copy), look(&original));
    }
}
