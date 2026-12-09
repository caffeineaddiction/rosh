//! Geometry of the minimap: the scrollbar on the right edge that shows a
//! small picture of the scrollback, as in VS Code.
//!
//! Every line of the terminal (history and screen) is a strip
//! [`LINE_HEIGHT`] pixels tall, and every cell a block [`CHAR_WIDTH`] pixels
//! wide. A slider marks the lines that are on screen.
//!
//! While everything fits, the minimap starts at the oldest line and the
//! slider moves over it. When there are more lines than fit, the minimap
//! itself scrolls: the slider travels from the top of the track to the
//! bottom as the view goes from the oldest line to the newest, and the
//! minimap shows the lines around it. This is what VS Code does.
//!
//! Everything here is plain arithmetic on `f32` pixels, so that the view
//! (painting, clicks, drags) and the tests share one definition.

/// Height of one terminal line in the minimap.
pub const LINE_HEIGHT: f32 = 3.0;

/// Height of the block drawn for a character. The rest of [`LINE_HEIGHT`]
/// is the gap between lines.
pub const BLOCK_HEIGHT: f32 = 2.0;

/// Width of one terminal cell in the minimap.
pub const CHAR_WIDTH: f32 = 1.0;

/// Cells to the right of this column are not drawn.
pub const MAX_COLUMNS: usize = 120;

/// Width of the scrollbar when the minimap is turned off.
pub const PLAIN_WIDTH: f32 = 10.0;

/// Space between the left edge of the minimap and its first column.
pub const MARGIN: f32 = 4.0;

/// The width of the minimap for a terminal that is `available` pixels wide
/// (text and minimap together) with cells `cell_width` pixels wide: one
/// minimap column for every column of text that is left.
pub fn width(available: f32, cell_width: f32) -> f32 {
    if available <= 0.0 || cell_width <= 0.0 {
        return 0.0;
    }
    let columns = ((available - MARGIN) / (cell_width + CHAR_WIDTH)).floor().max(0.0);
    MARGIN + columns.min(MAX_COLUMNS as f32) * CHAR_WIDTH
}

/// What the minimap shows: `history` lines above the screen, a screen of
/// `screen` lines, and the view moved `offset` lines up from the bottom
/// (0 = the live screen, `history` = the oldest line is at the top).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scroll {
    pub history: usize,
    pub screen: usize,
    pub offset: usize,
}

impl Scroll {
    /// The first line in view, counted from the oldest line.
    fn top_line(&self) -> usize {
        self.history.saturating_sub(self.offset)
    }
}

/// Where things are in a minimap of a given height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Minimap {
    /// The line at the top of the minimap, counted from the oldest line.
    pub first_line: usize,
    /// How many lines the minimap shows.
    pub lines: usize,
    /// Top of the slider, from the top of the track.
    pub slider_top: f32,
    pub slider_height: f32,
}

/// Lays out the minimap in a track `track` pixels tall.
pub fn layout(scroll: Scroll, track: f32) -> Minimap {
    let total = scroll.history + scroll.screen;
    let capacity = (track.max(0.0) / LINE_HEIGHT).floor() as usize;
    let slider_height = (scroll.screen as f32 * LINE_HEIGHT).min(track.max(0.0));
    let top_line = scroll.top_line();

    if total <= capacity || scroll.history == 0 {
        return Minimap {
            first_line: 0,
            lines: total.min(capacity),
            slider_top: top_line as f32 * LINE_HEIGHT,
            slider_height,
        };
    }

    let slider_top = (track - slider_height) * top_line as f32 / scroll.history as f32;
    // Whole lines only, so that the picture does not shimmer while it scrolls.
    let lines_above_slider = (slider_top / LINE_HEIGHT).floor();
    let first_line = top_line.saturating_sub(lines_above_slider as usize);
    Minimap {
        first_line,
        lines: capacity.min(total - first_line),
        slider_top: lines_above_slider * LINE_HEIGHT,
        slider_height,
    }
}

/// The scroll offset that puts the top of the slider at `top` (clamped to
/// the track).
pub fn offset_for_slider_top(scroll: Scroll, track: f32, top: f32) -> usize {
    if scroll.history == 0 {
        return 0;
    }
    let total = scroll.history + scroll.screen;
    let capacity = (track.max(0.0) / LINE_HEIGHT).floor() as usize;
    let top_line = if total <= capacity {
        (top / LINE_HEIGHT).round().max(0.0) as usize
    } else {
        let range = track - scroll.screen as f32 * LINE_HEIGHT;
        if range <= 0.0 {
            return 0;
        }
        (top.clamp(0.0, range) / range * scroll.history as f32).round() as usize
    };
    scroll.history - top_line.min(scroll.history)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scroll(history: usize, offset: usize) -> Scroll {
        Scroll { history, screen: 25, offset }
    }

    #[test]
    fn width_leaves_one_minimap_column_per_text_column() {
        // 8 px cells: 804 px = 4 margin + 88 columns of 8 + 88 of 1 (and 8 spare).
        assert_eq!(width(804.0, 8.0), 4.0 + 88.0);
        // Never wider than MAX_COLUMNS.
        assert_eq!(width(5000.0, 8.0), MARGIN + MAX_COLUMNS as f32);
        assert_eq!(width(0.0, 8.0), 0.0);
    }

    #[test]
    fn without_history_the_slider_covers_the_screen() {
        let m = layout(scroll(0, 0), 600.0);
        assert_eq!(m, Minimap { first_line: 0, lines: 25, slider_top: 0.0, slider_height: 75.0 });
    }

    #[test]
    fn while_everything_fits_the_slider_moves_over_a_still_picture() {
        // 100 lines in a track with room for 200.
        let live = layout(scroll(75, 0), 600.0);
        assert_eq!((live.first_line, live.lines), (0, 100));
        assert_eq!(live.slider_top, 75.0 * LINE_HEIGHT);

        let oldest = layout(scroll(75, 75), 600.0);
        assert_eq!((oldest.first_line, oldest.lines), (0, 100));
        assert_eq!(oldest.slider_top, 0.0);
    }

    #[test]
    fn a_long_history_scrolls_the_picture() {
        // 1025 lines, room for 200. Slider is 75 px, so it travels 525 px.
        let live = layout(scroll(1000, 0), 600.0);
        assert_eq!(live.slider_top, 525.0);
        assert_eq!(live.lines, 200);
        // The last line of the minimap is the last line of the terminal.
        assert_eq!(live.first_line + live.lines, 1025);

        let oldest = layout(scroll(1000, 1000), 600.0);
        assert_eq!((oldest.first_line, oldest.slider_top), (0, 0.0));

        // The slider always covers the lines that are in view.
        for offset in [0, 1, 333, 500, 999, 1000] {
            let s = scroll(1000, offset);
            let m = layout(s, 600.0);
            let in_view = 1000 - offset;
            assert_eq!(m.first_line as f32 + m.slider_top / LINE_HEIGHT, in_view as f32, "{s:?}");
            assert!(m.first_line + m.lines <= 1025);
        }
    }

    #[test]
    fn offset_round_trips_through_the_slider() {
        for history in [1, 7, 75, 1000, 10_000] {
            for offset in [0, history / 3, history] {
                let s = scroll(history, offset);
                let exact = if history + 25 <= 200 {
                    layout(s, 600.0).slider_top
                } else {
                    525.0 * (history - offset) as f32 / history as f32
                };
                assert_eq!(offset_for_slider_top(s, 600.0, exact), offset, "{s:?}");
            }
        }
    }

    #[test]
    fn dragging_past_the_ends_clamps() {
        for history in [75, 1000] {
            let s = scroll(history, 10);
            assert_eq!(offset_for_slider_top(s, 600.0, -50.0), history);
            assert_eq!(offset_for_slider_top(s, 600.0, 9999.0), 0);
        }
        assert_eq!(offset_for_slider_top(scroll(0, 0), 600.0, 100.0), 0);
    }
}
