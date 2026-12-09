//! Terminal rendering module.
//!
//! This module provides [`TerminalRenderer`], which handles efficient rendering of
//! terminal content using GPUI's text and drawing systems.
//!
//! # Rendering Pipeline
//!
//! The renderer processes the terminal grid in several stages:
//!
//! ```text
//! Terminal Grid → Layout Phase → Paint Phase
//!                      │              │
//!                      ├─ Collect backgrounds
//!                      ├─ Batch text runs
//!                      │              │
//!                      │              ├─ Paint default background
//!                      │              ├─ Paint non-default backgrounds
//!                      │              ├─ Paint text characters
//!                      │              └─ Paint cursor
//! ```
//!
//! # Optimizations
//!
//! The renderer includes several optimizations to minimize draw calls:
//!
//! 1. **Background Merging**: Adjacent cells with the same background color are
//!    merged into single rectangles, reducing the number of quads to paint.
//!
//! 2. **Text Batching**: Adjacent cells with identical styling (color, bold, italic)
//!    are grouped into [`BatchedTextRun`]s for efficient text shaping.
//!
//! 3. **Default Background Skip**: Cells with the default background color don't
//!    generate separate background rectangles.
//!
//! 4. **Cell Measurement**: Font metrics are measured once using the 'M' character
//!    and cached for consistent cell dimensions.
//!
//! # Cell Dimensions
//!
//! Cell size is calculated from actual font metrics:
//!
//! - **Width**: Measured from shaped 'M' character (typically widest in monospace)
//! - **Height**: `(ascent + descent) × line_height_multiplier`
//!
//! The `line_height_multiplier` (default 1.2) adds extra vertical space to
//! accommodate tall glyphs from nerd fonts and other icon fonts.
//!
//! # Example
//!
//! ```ignore
//! use gpui::px;
//! use gpui_terminal::{ColorPalette, TerminalRenderer};
//!
//! let renderer = TerminalRenderer::new(
//!     "JetBrains Mono".to_string(),
//!     px(14.0),
//!     1.2,  // line height multiplier
//!     ColorPalette::default(),
//! );
//! ```

use crate::colors::ColorPalette;
use crate::event::GpuiEventProxy;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::term::Term;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::Color;
use crate::archive::Archive;
use crate::fx::CellFx;
use crate::graphics::{self, Graphics};
use crate::scrollback::Rows;
use crate::selection::Range;
use crate::scrollbar;
use std::collections::HashMap;
use gpui::{
    App, Bounds, ContentMask, Corners, Edges, Font, FontFeatures, FontStyle, FontWeight, Hsla,
    Pixels, Point, SharedString, Size, TextRun, UnderlineStyle, Window, px, quad,
    transparent_black,
};

/// A block of cells that shows one part of a picture (see
/// [`crate::graphics`]): `len` cells from column `col` in `lines` rows of
/// the view from `top`. Its first cell is cell (`picture_row`,
/// `picture_col`) of placement `key`.
struct Strip {
    key: u32,
    top: usize,
    lines: usize,
    col: usize,
    len: usize,
    picture_row: usize,
    picture_col: usize,
}

/// The tint over selected text, as 0xRRGGBBAA. It is the one wash uses.
const SELECTION_COLOR: u32 = 0x78a0dc59;

/// A batched run of text with consistent styling.
///
/// This struct groups adjacent terminal cells with identical visual attributes
/// to reduce the number of text rendering calls.
#[derive(Debug, Clone)]
pub struct BatchedTextRun {
    /// The text content to render
    pub text: String,

    /// Starting column position
    pub start_col: usize,

    /// Row position
    pub row: usize,

    /// Foreground color
    pub fg_color: Hsla,

    /// Background color
    pub bg_color: Hsla,

    /// Bold flag
    pub bold: bool,

    /// Italic flag
    pub italic: bool,

    /// Underline flag
    pub underline: bool,
}

/// Background rectangle to paint.
///
/// Represents a rectangular region with a solid color background.
#[derive(Debug, Clone)]
pub struct BackgroundRect {
    /// Starting column position
    pub start_col: usize,

    /// Ending column position (exclusive)
    pub end_col: usize,

    /// Row position
    pub row: usize,

    /// Background color
    pub color: Hsla,
}

impl BackgroundRect {
    /// Check if this rectangle can be merged with another.
    ///
    /// Two rectangles can be merged if they:
    /// - Are on the same row
    /// - Have the same color
    /// - Are horizontally adjacent
    fn can_merge_with(&self, other: &Self) -> bool {
        self.row == other.row && self.color == other.color && self.end_col == other.start_col
    }
}

/// Terminal renderer with font settings and cell dimensions.
///
/// This struct manages the rendering of terminal content, including text,
/// backgrounds, and cursor. It maintains font metrics and provides the
/// [`paint`](Self::paint) method for drawing the terminal grid.
///
/// # Font Metrics
///
/// Cell dimensions are calculated from actual font measurements via
/// [`measure_cell`](Self::measure_cell). This ensures accurate character
/// positioning regardless of the font used.
///
/// # Usage
///
/// The renderer is typically used internally by [`TerminalView`](crate::TerminalView),
/// but can also be used directly for custom rendering:
///
/// ```ignore
/// // Measure cell dimensions (call once per font change)
/// renderer.measure_cell(window);
///
/// // Paint the terminal grid
/// renderer.paint(bounds, padding, &term, window, cx);
/// ```
///
/// # Performance
///
/// For optimal performance:
/// - Call `measure_cell` only when font settings change
/// - The `paint` method is designed to be called every frame
/// - Background and text batching minimize GPU draw calls
#[derive(Clone)]
pub struct TerminalRenderer {
    /// Font family name (e.g., "Fira Code", "Menlo")
    pub font_family: String,

    /// Font size in pixels
    pub font_size: Pixels,

    /// Width of a single character cell
    pub cell_width: Pixels,

    /// Height of a single character cell (line height)
    pub cell_height: Pixels,

    /// Multiplier for line height to accommodate tall glyphs
    pub line_height_multiplier: f32,

    /// Color palette for resolving terminal colors
    pub palette: ColorPalette,
}

impl TerminalRenderer {
    /// Creates a new terminal renderer with the given font settings and color palette.
    ///
    /// # Arguments
    ///
    /// * `font_family` - The name of the font family to use
    /// * `font_size` - The font size in pixels
    /// * `line_height_multiplier` - Multiplier for line height (e.g., 1.2 for 20% extra)
    /// * `palette` - The color palette to use for terminal colors
    ///
    /// # Returns
    ///
    /// A new `TerminalRenderer` instance with default cell dimensions.
    ///
    /// # Examples
    ///
    /// ```
    /// use gpui::px;
    /// use gpui_terminal::render::TerminalRenderer;
    /// use gpui_terminal::ColorPalette;
    ///
    /// let renderer = TerminalRenderer::new("Fira Code".to_string(), px(14.0), 1.2, ColorPalette::default());
    /// ```
    pub fn new(
        font_family: String,
        font_size: Pixels,
        line_height_multiplier: f32,
        palette: ColorPalette,
    ) -> Self {
        // Default cell dimensions - will be measured on first paint
        // Using 0.6 as approximate em-width ratio for monospace fonts
        let cell_width = font_size * 0.6;
        let cell_height = font_size * 1.4; // Line height with some spacing

        Self {
            font_family,
            font_size,
            cell_width,
            cell_height,
            line_height_multiplier,
            palette,
        }
    }

    /// Measure cell dimensions based on actual font metrics.
    ///
    /// This method measures the actual width and height of characters
    /// using the GPUI text system.
    ///
    /// # Arguments
    ///
    /// * `window` - The GPUI window for text system access
    pub fn measure_cell(&mut self, window: &mut Window) {
        // Measure using a reference character (M is typically the widest)
        let font = Font {
            family: self.font_family.clone().into(),
            features: FontFeatures::default(),
            fallbacks: None,
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
        };

        let text_run = TextRun {
            len: 1,
            font,
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };

        // Shape a single 'M' character to get its metrics
        let shaped = window
            .text_system()
            .shape_line("M".into(), self.font_size, &[text_run], None);

        // Get the width from the shaped line (accessed via Deref to LineLayout)
        if shaped.width > px(0.0) {
            self.cell_width = shaped.width;
        }

        // Calculate height from ascent + descent with multiplier for tall glyphs (nerd fonts, etc.)
        let line_height = shaped.ascent + shaped.descent;
        if line_height > px(0.0) {
            self.cell_height = line_height * self.line_height_multiplier;
        }
    }

    /// Layout cells into batched text runs and background rects for a single row.
    ///
    /// This method processes a row of terminal cells and groups adjacent cells
    /// with identical styling into batched runs. It also collects background
    /// rectangles that need to be painted.
    ///
    /// # Arguments
    ///
    /// * `row` - The row number
    /// * `cells` - Iterator over (column, Cell) pairs
    /// * `colors` - Terminal color configuration
    ///
    /// # Returns
    ///
    /// A tuple of `(backgrounds, text_runs)` where:
    /// - `backgrounds` is a vector of merged background rectangles
    /// - `text_runs` is a vector of batched text runs
    pub fn layout_row(
        &self,
        row: usize,
        cells: impl Iterator<Item = (usize, Cell)>,
        colors: &Colors,
    ) -> (Vec<BackgroundRect>, Vec<BatchedTextRun>) {
        let mut backgrounds = Vec::new();
        let mut text_runs = Vec::new();

        let mut current_run: Option<BatchedTextRun> = None;
        let mut current_bg: Option<BackgroundRect> = None;

        for (col, cell) in cells {
            // Skip wide character spacers
            if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                continue;
            }

            // Extract cell styling
            let fg_color = self.palette.resolve(cell.fg, colors);
            let bg_color = self.palette.resolve(cell.bg, colors);
            let bold = cell.flags.contains(Flags::BOLD);
            let italic = cell.flags.contains(Flags::ITALIC);
            let underline = cell.flags.contains(Flags::UNDERLINE);

            // Get the character (or space if empty)
            let ch = if cell.c == ' ' || cell.c == '\0' {
                ' '
            } else {
                cell.c
            };

            // Handle background rectangles
            if let Some(ref mut bg_rect) = current_bg {
                if bg_rect.color == bg_color && bg_rect.end_col == col {
                    // Extend current background
                    bg_rect.end_col = col + 1;
                } else {
                    // Save current background and start new one
                    backgrounds.push(bg_rect.clone());
                    current_bg = Some(BackgroundRect {
                        start_col: col,
                        end_col: col + 1,
                        row,
                        color: bg_color,
                    });
                }
            } else {
                // Start new background
                current_bg = Some(BackgroundRect {
                    start_col: col,
                    end_col: col + 1,
                    row,
                    color: bg_color,
                });
            }

            // Handle text runs
            if let Some(ref mut run) = current_run {
                if run.fg_color == fg_color
                    && run.bg_color == bg_color
                    && run.bold == bold
                    && run.italic == italic
                    && run.underline == underline
                {
                    // Extend current run
                    run.text.push(ch);
                } else {
                    // Save current run and start new one
                    text_runs.push(run.clone());
                    current_run = Some(BatchedTextRun {
                        text: ch.to_string(),
                        start_col: col,
                        row,
                        fg_color,
                        bg_color,
                        bold,
                        italic,
                        underline,
                    });
                }
            } else {
                // Start new run
                current_run = Some(BatchedTextRun {
                    text: ch.to_string(),
                    start_col: col,
                    row,
                    fg_color,
                    bg_color,
                    bold,
                    italic,
                    underline,
                });
            }
        }

        // Push final run and background
        if let Some(run) = current_run {
            text_runs.push(run);
        }
        if let Some(bg) = current_bg {
            backgrounds.push(bg);
        }

        // Merge adjacent backgrounds with same color
        let merged_backgrounds = self.merge_backgrounds(backgrounds);

        (merged_backgrounds, text_runs)
    }

    /// Merge adjacent background rects with same color.
    ///
    /// This optimization reduces the number of rectangles to paint by
    /// combining horizontally adjacent rectangles that share the same color.
    ///
    /// # Arguments
    ///
    /// * `rects` - Vector of background rectangles to merge
    ///
    /// # Returns
    ///
    /// A new vector with merged rectangles
    fn merge_backgrounds(&self, mut rects: Vec<BackgroundRect>) -> Vec<BackgroundRect> {
        if rects.is_empty() {
            return rects;
        }

        let mut merged = Vec::new();
        let mut current = rects.remove(0);

        for rect in rects {
            if current.can_merge_with(&rect) {
                current.end_col = rect.end_col;
            } else {
                merged.push(current);
                current = rect;
            }
        }

        merged.push(current);
        merged
    }

    /// Paint terminal content to the window.
    ///
    /// This is the main rendering method that draws the terminal grid,
    /// including backgrounds, text, and cursor.
    ///
    /// # Arguments
    ///
    /// * `bounds` - The bounding box to render within
    /// * `padding` - Padding around the terminal content
    /// * `term` - The terminal state
    /// * `window` - The GPUI window
    /// * `cx` - The application context
    pub fn paint(
        &self,
        bounds: Bounds<Pixels>,
        padding: Edges<Pixels>,
        term: &Term<GpuiEventProxy>,
        archive: &Archive,
        graphics: &mut Graphics,
        scroll_offset: usize,
        selection: Option<Range>,
        effects: &HashMap<(i32, usize), CellFx>,
        window: &mut Window,
        _cx: &mut App,
    ) {
        // Get terminal dimensions
        let grid = term.grid();
        let num_lines = grid.screen_lines();
        let num_cols = grid.columns();
        let colors = term.colors();

        // Calculate default background color
        let default_bg = self.palette.resolve(
            Color::Named(alacritty_terminal::vte::ansi::NamedColor::Background),
            colors,
        );

        // Paint default background (covers full bounds including padding)
        window.paint_quad(quad(
            bounds,
            px(0.0),
            default_bg,
            Edges::<Pixels>::default(),
            transparent_black(),
            Default::default(),
        ));

        // Calculate origin offset (content starts after padding)
        let origin = Point {
            x: bounds.origin.x + padding.left,
            y: bounds.origin.y + padding.top,
        };

        // Iterate over visible lines
        // The cursor is a block painted under the text, and the character on
        // it is painted in the background colour so that it stays readable.
        let cursor_point = grid.cursor.point;
        let cursor_color = self.palette.resolve(
            Color::Named(alacritty_terminal::vte::ansi::NamedColor::Cursor),
            colors,
        );

        // The view is `scroll_offset` rows up from the bottom of the
        // scrollback. Its rows come from the archive or from the grid.
        let rows = Rows::new(archive, term);
        let scroll = rows.scroll(scroll_offset);
        let top_row = scroll.history - scroll.offset;
        let mut row_cells: Vec<Cell> = Vec::new();

        // Textures of pictures that are gone.
        for image in graphics.take_retired() {
            let _ = window.drop_image(image);
        }
        let mut strips: Vec<Strip> = Vec::new();

        for line_idx in 0..num_lines {
            // The grid line this row is, if it is still in the grid. The
            // cursor and the text effects are on grid lines.
            let grid_line = rows.read(top_row + line_idx, &mut row_cells);

            // The cells of pictures are noted for later, and painted as
            // empty cells here.
            let first_of_row = strips.len();
            for (col, cell) in row_cells.iter_mut().take(num_cols).enumerate() {
                let Some((marker, placement)) = graphics.marker(cell) else {
                    continue;
                };
                *cell = Cell::default();
                if placement.is_none() {
                    continue;
                }
                match strips[first_of_row..].last_mut() {
                    Some(strip)
                        if strip.key == marker.key
                            && strip.picture_row == marker.row
                            && strip.col + strip.len == col
                            && strip.picture_col + strip.len == marker.col =>
                    {
                        strip.len += 1;
                    }
                    _ => strips.push(Strip {
                        key: marker.key,
                        top: line_idx,
                        lines: 1,
                        col,
                        len: 1,
                        picture_row: marker.row,
                        picture_col: marker.col,
                    }),
                }
            }
            // A strip right under one of the same shape is more of it.
            let mut index = first_of_row;
            while index < strips.len() {
                let (above, here) = strips.split_at_mut(index);
                let strip = &here[0];
                let grown = above.iter_mut().find(|above| {
                    above.key == strip.key
                        && (above.col, above.len, above.picture_col) == (strip.col, strip.len, strip.picture_col)
                        && above.top + above.lines == strip.top
                        && above.picture_row + above.lines == strip.picture_row
                });
                match grown {
                    Some(above) => {
                        above.lines += 1;
                        strips.remove(index);
                    }
                    None => index += 1,
                }
            }
            let cells: Vec<(usize, Cell)> =
                row_cells.iter().take(num_cols).cloned().enumerate().collect();

            // Layout the row for backgrounds
            let (backgrounds, _) = self.layout_row(line_idx, cells.iter().cloned(), colors);

            // Paint backgrounds
            for bg_rect in backgrounds {
                // Skip if it's the default background color
                if bg_rect.color == default_bg {
                    continue;
                }

                let x = origin.x + self.cell_width * (bg_rect.start_col as f32);
                let y = origin.y + self.cell_height * (bg_rect.row as f32);
                let width = self.cell_width * ((bg_rect.end_col - bg_rect.start_col) as f32);
                let height = self.cell_height;

                let rect_bounds = Bounds {
                    origin: Point { x, y },
                    size: Size { width, height },
                };

                window.paint_quad(quad(
                    rect_bounds,
                    px(0.0),
                    bg_rect.color,
                    Edges::<Pixels>::default(),
                    transparent_black(),
                    Default::default(),
                ));
            }

            // Paint the selection: a tint over the backgrounds, under the text
            let row = top_row + line_idx;
            if let Some((start, end)) = selection
                && (start.0..=end.0).contains(&row)
            {
                let from = if row == start.0 { start.1 } else { 0 };
                let to = if row == end.0 { end.1 } else { num_cols };
                if to > from {
                    let tint = Bounds {
                        origin: Point {
                            x: origin.x + self.cell_width * (from as f32),
                            y: origin.y + self.cell_height * (line_idx as f32),
                        },
                        size: Size {
                            width: self.cell_width * ((to - from) as f32),
                            height: self.cell_height,
                        },
                    };
                    window.paint_quad(quad(
                        tint,
                        px(0.0),
                        Hsla::from(gpui::rgba(SELECTION_COLOR)),
                        Edges::<Pixels>::default(),
                        transparent_black(),
                        Default::default(),
                    ));
                }
            }

            // Paint the cursor, over the backgrounds and under the text
            let on_cursor_line = grid_line == Some(cursor_point.line);
            if on_cursor_line {
                let cursor_bounds = Bounds {
                    origin: Point {
                        x: origin.x + self.cell_width * (cursor_point.column.0 as f32),
                        y: origin.y + self.cell_height * (line_idx as f32),
                    },
                    size: Size {
                        width: self.cell_width,
                        height: self.cell_height,
                    },
                };
                window.paint_quad(quad(
                    cursor_bounds,
                    px(0.0),
                    cursor_color,
                    Edges::<Pixels>::default(),
                    transparent_black(),
                    Default::default(),
                ));
            }

            // Calculate vertical offset to center text in cell
            // The multiplier adds extra height; we want to distribute it evenly top/bottom
            let base_height = self.cell_height / self.line_height_multiplier;
            let vertical_offset = (self.cell_height - base_height) / 2.0;

            // Paint each character individually at exact cell positions
            // This ensures perfect alignment for terminal emulation
            for (col_idx, cell) in cells {
                // A running text effect may replace the character, fade it,
                // resize it or shift it.
                let effect = grid_line.and_then(|line| effects.get(&(line.0, col_idx)));
                let ch = effect.and_then(|fx| fx.ch).unwrap_or(cell.c);

                // Skip empty cells (space or null)
                if ch == ' ' || ch == '\0' {
                    continue;
                }

                let mut x = origin.x + self.cell_width * (col_idx as f32);
                let mut y = origin.y + self.cell_height * (line_idx as f32) + vertical_offset;

                // Get cell colors
                let mut fg_color = if on_cursor_line && col_idx == cursor_point.column.0 {
                    default_bg
                } else {
                    self.palette.resolve(cell.fg, colors)
                };
                let mut font_size = self.font_size;
                if let Some(fx) = effect {
                    if fx.alpha <= 0.0 {
                        continue;
                    }
                    fg_color.a *= fx.alpha.min(1.0);
                    font_size = self.font_size * fx.scale;
                    // Keep the character centred in its cell as it changes size.
                    x += self.cell_width * ((1.0 - fx.scale) / 2.0);
                    y += self.cell_height * ((1.0 - fx.scale) / 2.0 + fx.dy);
                }

                // Get cell flags for styling
                let flags = cell.flags;
                let bold = flags.contains(alacritty_terminal::term::cell::Flags::BOLD);
                let italic = flags.contains(alacritty_terminal::term::cell::Flags::ITALIC);
                let underline = flags.contains(alacritty_terminal::term::cell::Flags::UNDERLINE);

                // Create font with styling
                let font = Font {
                    family: self.font_family.clone().into(),
                    features: FontFeatures::default(),
                    fallbacks: None,
                    weight: if bold {
                        FontWeight::BOLD
                    } else {
                        FontWeight::NORMAL
                    },
                    style: if italic {
                        FontStyle::Italic
                    } else {
                        FontStyle::Normal
                    },
                };

                // Create text run for this single character
                let char_str = ch.to_string();
                let text_run = TextRun {
                    len: char_str.len(),
                    font,
                    color: fg_color,
                    background_color: None,
                    underline: if underline {
                        Some(UnderlineStyle {
                            thickness: px(1.0),
                            color: Some(fg_color),
                            wavy: false,
                        })
                    } else {
                        None
                    },
                    strikethrough: None,
                };

                // Shape and paint the character
                let text: SharedString = char_str.into();
                let shaped_line =
                    window
                        .text_system()
                        .shape_line(text, font_size, &[text_run], None);

                // Paint at exact cell position (ignore errors)
                let _ = shaped_line.paint(Point { x, y }, self.cell_height, window, _cx);
            }
        }

        // The pictures: for each strip of cells, the part of the picture
        // that is on them. The whole picture is painted where it would be,
        // and cut off at the edges of the strip.
        for strip in strips {
            let Some(placement) = graphics.placement(strip.key) else {
                continue;
            };
            let cells = |x: f32, y: f32| Point { x: self.cell_width * x, y: self.cell_height * y };
            let strip_origin = origin + cells(strip.col as f32, strip.top as f32);
            let shown = Bounds {
                origin: strip_origin - cells(strip.picture_col as f32, strip.picture_row as f32)
                    + cells(placement.offset.0, placement.offset.1),
                size: Size {
                    width: self.cell_width * placement.size.0,
                    height: self.cell_height * placement.size.1,
                },
            };
            // `shown` is the part `source` of the picture.
            let (left, top, width, height) = placement.source;
            let whole = Size { width: shown.size.width / width, height: shown.size.height / height };
            let picture = Bounds {
                origin: shown.origin - Point { x: whole.width * left, y: whole.height * top },
                size: whole,
            };
            let strip_bounds = Bounds {
                origin: strip_origin,
                size: Size {
                    width: self.cell_width * strip.len as f32,
                    height: self.cell_height * strip.lines as f32,
                },
            };
            let mask = ContentMask { bounds: strip_bounds.intersect(&shown) };
            window.with_content_mask(Some(mask), |window| {
                let _ = window.paint_image(picture, Corners::default(), placement.picture.image.clone(), 0, false);
            });
        }
    }
}

impl TerminalRenderer {
    /// Paints the minimap into `strip`: every line as a row of small blocks
    /// in the colour of its text, and a slider over the lines in view.
    ///
    /// `slider_alpha` is the opacity of the slider (more when the mouse is
    /// on it). Without `picture` only the slider is painted: a plain
    /// scrollbar.
    pub fn paint_minimap(
        &self,
        strip: Bounds<Pixels>,
        term: &Term<GpuiEventProxy>,
        archive: &Archive,
        scroll_offset: usize,
        picture: bool,
        slider_alpha: f32,
        window: &mut Window,
    ) {
        let colors = term.colors();
        let rows = Rows::new(archive, term);
        let map = scrollbar::layout(rows.scroll(scroll_offset), strip.size.height.into());
        let mut cells: Vec<Cell> = Vec::new();
        let default_bg = self.palette.resolve(
            Color::Named(alacritty_terminal::vte::ansi::NamedColor::Background),
            colors,
        );
        let left = strip.origin.x + px(scrollbar::MARGIN);

        let mut block = |row: usize, start: usize, end: usize, height: f32, color: Hsla| {
            let bounds = Bounds {
                origin: Point {
                    x: left + px(start as f32 * scrollbar::CHAR_WIDTH),
                    y: strip.origin.y + px(row as f32 * scrollbar::LINE_HEIGHT),
                },
                size: Size {
                    width: px((end - start) as f32 * scrollbar::CHAR_WIDTH),
                    height: px(height),
                },
            };
            window.paint_quad(quad(
                bounds,
                px(0.0),
                color,
                Edges::<Pixels>::default(),
                transparent_black(),
                Default::default(),
            ));
        };

        for row in 0..if picture { map.lines } else { 0 } {
            rows.read(map.first_line + row, &mut cells);
            let columns = cells.len().min(scrollbar::MAX_COLUMNS);

            // Runs of cells with the same colour become one block. A cell
            // with a background of its own is drawn full height in that
            // colour; other text as a thinner block in the text colour.
            let mut run: Option<(usize, Hsla, f32)> = None;
            for col in 0..=columns {
                let here = (col < columns).then(|| &cells[col]).and_then(|cell| {
                    let bg = self.palette.resolve(cell.bg, colors);
                    if graphics::marker_of(cell).is_some() {
                        // A picture: its cells' colours are not colours.
                        Some((gpui::white().opacity(0.3), scrollbar::LINE_HEIGHT))
                    } else if bg != default_bg {
                        Some((bg.opacity(0.75), scrollbar::LINE_HEIGHT))
                    } else if cell.c != ' ' && cell.c != '\0' {
                        let fg = self.palette.resolve(cell.fg, colors);
                        Some((fg.opacity(0.55), scrollbar::BLOCK_HEIGHT))
                    } else {
                        None
                    }
                });
                match (run, here) {
                    (Some((_, color, height)), Some((c, h))) if color == c && height == h => {}
                    _ => {
                        if let Some((start, color, height)) = run.take() {
                            block(row, start, col, height, color);
                        }
                        run = here.map(|(color, height)| (col, color, height));
                    }
                }
            }
        }

        // The slider: the part of the picture that is on screen.
        let slider = Bounds {
            origin: Point {
                x: strip.origin.x,
                y: strip.origin.y + px(map.slider_top),
            },
            size: Size {
                width: strip.size.width,
                height: px(map.slider_height),
            },
        };
        window.paint_quad(quad(
            slider,
            px(0.0),
            gpui::white().opacity(slider_alpha),
            Edges::<Pixels>::default(),
            transparent_black(),
            Default::default(),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_renderer_creation() {
        let renderer = TerminalRenderer::new(
            "Fira Code".to_string(),
            px(14.0),
            1.2,
            ColorPalette::default(),
        );
        assert_eq!(renderer.font_family, "Fira Code");
        assert_eq!(renderer.font_size, px(14.0));
        assert_eq!(renderer.line_height_multiplier, 1.2);
    }

    #[test]
    fn test_background_rect_merge() {
        let black = Hsla::black();

        let rect1 = BackgroundRect {
            start_col: 0,
            end_col: 5,
            row: 0,
            color: black,
        };

        let rect2 = BackgroundRect {
            start_col: 5,
            end_col: 10,
            row: 0,
            color: black,
        };

        assert!(rect1.can_merge_with(&rect2));

        let rect3 = BackgroundRect {
            start_col: 5,
            end_col: 10,
            row: 1,
            color: black,
        };

        assert!(!rect1.can_merge_with(&rect3));
    }

    #[test]
    fn test_merge_backgrounds() {
        let renderer = TerminalRenderer::new(
            "monospace".to_string(),
            px(14.0),
            1.2,
            ColorPalette::default(),
        );
        let black = Hsla::black();

        let rects = vec![
            BackgroundRect {
                start_col: 0,
                end_col: 5,
                row: 0,
                color: black,
            },
            BackgroundRect {
                start_col: 5,
                end_col: 10,
                row: 0,
                color: black,
            },
        ];

        let merged = renderer.merge_backgrounds(rects);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].start_col, 0);
        assert_eq!(merged[0].end_col, 10);
    }
}
