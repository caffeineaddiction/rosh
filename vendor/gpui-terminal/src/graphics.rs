//! Pictures in the terminal: the [kitty graphics protocol].
//!
//! A program sends a picture in an APC sequence, `ESC _ G keys ; data ESC \`.
//! alacritty's parser throws APC sequences away, so a [`Scanner`] takes them
//! out of the output before the parser sees it, and [`Graphics::handle`]
//! carries them out.
//!
//! # Where a picture is
//!
//! The grid has no "line scrolled" event, so a picture cannot be kept at a
//! position beside the grid: nothing would say when it moved. Instead the
//! cells it covers say so themselves. Each of them holds a [`Marker`]:
//!
//! ```text
//!   character    U+100000 + the cell's column in the picture
//!   foreground   the placement's key, as a 24 bit colour
//!   background   the cell's row in the picture, as a 24 bit colour
//! ```
//!
//! The cells scroll, go into the history and into the archive, and are
//! erased or written over like any others, and the picture goes with them.
//! The renderer paints, for every run of marked cells, that part of the
//! picture. Text written over a picture replaces it there.
//!
//! The characters are private use ones of plane 16, which fonts do not
//! have (the icon fonts use plane 15). A cell only counts as marked when
//! its key is one that was given out, so a program that prints such a
//! character itself gets it as text.
//!
//! # What is supported
//!
//! * Actions: transmit (`a=t`), transmit and display (`a=T`), display
//!   (`a=p`), query (`a=q`) and delete (`a=d`).
//! * Formats: PNG (`f=100`), RGB (`f=24`) and RGBA (`f=32`), zlib
//!   compressed or not (`o=z`), in chunks or not (`m=1`).
//! * Media: in the sequence itself (`t=d`), a file (`t=f`) and a temporary
//!   file (`t=t`). Shared memory (`t=s`) is answered with an error, and
//!   programs then send the data itself.
//! * Placement: the part of the picture (`x`, `y`, `w`, `h`), the size in
//!   cells (`c`, `r`), the offset in the first cell (`X`, `Y`) and `C=1`.
//!
//! Not supported: animation, Unicode placeholders (`U=1`) and `z`: a
//! picture is never under or over text, its cells have no text.
//!
//! [kitty graphics protocol]: https://sw.kovidgoyal.net/kitty/graphics-protocol/

use crate::terminal::TerminalState;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Cell;
use alacritty_terminal::vte::ansi::{Color, Rgb};
use gpui::RenderImage;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::sync::Arc;

/// The character of a marked cell in column 0 of its picture.
const FIRST_CHAR: u32 = 0x10_0000;

/// The most columns a picture can cover: plane 16 has this many private
/// use characters.
const MAX_COLS: usize = 0xFFFD;

/// The most rows a picture can cover. Placing one scrolls the screen by up
/// to this many lines in one go, which must stay well below what
/// [`crate::scrollback::GRID_HISTORY`] leaves room for.
const MAX_ROWS: usize = 1000;

/// An APC sequence longer than this is dropped. Programs send 4096 bytes
/// in one.
const MAX_SEQUENCE: usize = 16 << 20;

/// The most data one picture can arrive as (base64, all chunks together),
/// and the most a file can hold.
const MAX_DATA: usize = 256 << 20;

/// The most pixels a picture can have.
const MAX_PIXELS: u64 = 64 << 20;

/// A picture with a longer side is made smaller when it arrives: the
/// graphics card has a largest texture size, and a terminal window does not
/// show that many pixels anyway.
const MAX_SIDE: u32 = 4096;

/// When the pictures take more memory than this, the oldest go.
const MAX_BYTES: usize = 256 << 20;

/// The same for their number.
const MAX_PLACEMENTS: usize = 1024;

/// What a marked cell says: which placement it shows, and which cell of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Marker {
    pub key: u32,
    pub row: usize,
    pub col: usize,
}

fn spec(n: u32) -> Color {
    Color::Spec(Rgb { r: (n >> 16) as u8, g: (n >> 8) as u8, b: n as u8 })
}

fn number(color: Color) -> Option<u32> {
    match color {
        Color::Spec(rgb) => Some((rgb.r as u32) << 16 | (rgb.g as u32) << 8 | rgb.b as u32),
        _ => None,
    }
}

fn marked_cell(marker: Marker) -> Cell {
    Cell {
        c: char::from_u32(FIRST_CHAR + marker.col as u32).unwrap_or(' '),
        fg: spec(marker.key),
        bg: spec(marker.row as u32),
        ..Cell::default()
    }
}

/// The marker a cell holds, if it looks like one. [`Graphics::marker`]
/// also checks that the key is one that was given out.
pub fn marker_of(cell: &Cell) -> Option<Marker> {
    let col = (cell.c as u32).checked_sub(FIRST_CHAR)? as usize;
    if col >= MAX_COLS {
        return None;
    }
    Some(Marker { key: number(cell.fg)?, row: number(cell.bg)? as usize, col })
}

/// A part of the program's output.
#[derive(Debug, PartialEq, Eq)]
pub enum Piece<'a> {
    /// Bytes for the terminal's parser.
    Text(&'a [u8]),
    /// An ESC for the parser. It ended the chunk before, and was held back
    /// until the next byte showed that it does not begin an APC sequence.
    Esc,
    /// The contents of an APC sequence, without `ESC _` and `ESC \`.
    Apc(Vec<u8>),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ScanState {
    #[default]
    Ground,
    /// After ESC.
    Esc,
    /// In an APC sequence.
    Apc,
    /// After ESC in an APC sequence.
    ApcEsc,
}

/// Takes the APC sequences out of the program's output. The output comes
/// in chunks that can end anywhere, so the scanner keeps its state between
/// them.
#[derive(Default)]
pub struct Scanner {
    state: ScanState,
    sequence: Vec<u8>,
    /// The sequence grew past [`MAX_SEQUENCE`] and is being skipped.
    too_long: bool,
}

impl Scanner {
    /// Splits `bytes` into `pieces`, in order.
    pub fn feed<'a>(&mut self, bytes: &'a [u8], pieces: &mut Vec<Piece<'a>>) {
        // Text from `start` on has not been handed over yet.
        let mut start = 0;
        let text = |pieces: &mut Vec<Piece<'a>>, from: usize, to: usize| {
            if to > from {
                pieces.push(Piece::Text(&bytes[from..to]));
            }
        };
        for (i, &byte) in bytes.iter().enumerate() {
            match self.state {
                ScanState::Ground => {
                    if byte == 0x1b {
                        self.state = ScanState::Esc;
                    }
                }
                ScanState::Esc => {
                    if byte == b'_' {
                        // The ESC is the byte before, unless the chunk
                        // before ended with it.
                        text(pieces, start, i.saturating_sub(1));
                        self.begin();
                    } else {
                        if i == 0 {
                            pieces.push(Piece::Esc);
                        }
                        self.state = if byte == 0x1b { ScanState::Esc } else { ScanState::Ground };
                    }
                }
                ScanState::Apc => match byte {
                    0x1b => self.state = ScanState::ApcEsc,
                    // CAN and SUB end any sequence.
                    0x18 | 0x1a => {
                        self.state = ScanState::Ground;
                        start = i + 1;
                    }
                    _ if self.sequence.len() >= MAX_SEQUENCE => self.too_long = true,
                    _ => self.sequence.push(byte),
                },
                ScanState::ApcEsc => {
                    if byte == b'\\' {
                        if !self.too_long {
                            pieces.push(Piece::Apc(std::mem::take(&mut self.sequence)));
                        }
                        self.state = ScanState::Ground;
                        start = i + 1;
                    } else if byte == b'_' {
                        // An ESC that is not the end starts something new.
                        self.begin();
                    } else {
                        pieces.push(Piece::Esc);
                        self.state = if byte == 0x1b { ScanState::Esc } else { ScanState::Ground };
                        start = i;
                    }
                }
            }
        }
        match self.state {
            ScanState::Ground => text(pieces, start, bytes.len()),
            // Hold the ESC back: the next chunk says what it begins.
            ScanState::Esc => text(pieces, start, bytes.len() - 1),
            ScanState::Apc | ScanState::ApcEsc => {}
        }
    }

    fn begin(&mut self) {
        self.state = ScanState::Apc;
        self.sequence.clear();
        self.too_long = false;
    }
}

/// The `key=value` pairs of a command. A value is a number or a letter;
/// a letter is kept as its character code.
#[derive(Clone, Debug, Default)]
struct Keys(HashMap<u8, i64>);

impl Keys {
    fn parse(control: &[u8]) -> Self {
        let mut keys = HashMap::new();
        for pair in control.split(|byte| *byte == b',') {
            let [key, b'=', value @ ..] = pair else {
                continue;
            };
            let number = std::str::from_utf8(value).ok().and_then(|value| value.parse::<i64>().ok());
            match (number, value) {
                (Some(number), _) => keys.insert(*key, number),
                (None, [letter]) => keys.insert(*key, *letter as i64),
                _ => None,
            };
        }
        Self(keys)
    }

    fn get(&self, key: u8) -> i64 {
        self.0.get(&key).copied().unwrap_or(0)
    }

    fn uint(&self, key: u8) -> u32 {
        self.get(key).clamp(0, u32::MAX as i64) as u32
    }

    fn letter(&self, key: u8, default: u8) -> u8 {
        self.0.get(&key).map_or(default, |value| *value as u8)
    }
}

/// A picture, ready to paint.
pub struct Picture {
    /// The pixels, as GPUI wants them.
    pub image: Arc<RenderImage>,
    /// The size the program sent it at, in pixels. `image` can be smaller
    /// (see [`MAX_SIDE`]).
    pub width: u32,
    pub height: u32,
    /// The memory `image` takes.
    bytes: usize,
}

/// A picture on the screen.
pub struct Placement {
    pub picture: Arc<Picture>,
    /// The part of the picture that is shown: left, top, width and height
    /// as fractions of the whole.
    pub source: (f32, f32, f32, f32),
    /// The size it is shown at, in cells. Not a whole number when the
    /// picture's size in pixels decides.
    pub size: (f32, f32),
    /// Where its top left corner is in its first cell, in cells.
    pub offset: (f32, f32),
    /// The program's numbers for the picture and for the placement; 0 when
    /// it gave none.
    image_id: u32,
    placement_id: u32,
}

/// What a command has to say to the program: the picture's id and number
/// and the placement's id.
type Ids = (u32, u32, u32);

/// The pictures of one terminal.
pub struct Graphics {
    /// A transmission whose chunks are still coming: the keys of the first
    /// chunk and the data so far.
    pending: Option<(Keys, Vec<u8>)>,
    /// The pictures the program gave an id, with a serial number for age.
    images: HashMap<u32, (Arc<Picture>, u64)>,
    /// Image numbers (`I`), and the ids they were given.
    numbers: HashMap<u32, u32>,
    placements: BTreeMap<u32, Placement>,
    /// The key of the next placement. Keys below it were given out.
    next_key: u32,
    /// The id for the next picture that came with a number only.
    next_id: u32,
    serial: u64,
    /// Pictures that were dropped here; the window may still have their
    /// textures (see [`Self::take_retired`]).
    retired: Vec<Arc<Picture>>,
    /// The size of a cell in the pixels that programs count in.
    cell: (f32, f32),
}

impl Default for Graphics {
    fn default() -> Self {
        Self {
            pending: None,
            images: HashMap::new(),
            numbers: HashMap::new(),
            placements: BTreeMap::new(),
            next_key: 1,
            next_id: 0x7000_0000,
            serial: 0,
            retired: Vec::new(),
            cell: (8.0, 16.0),
        }
    }
}

impl Graphics {
    pub fn new() -> Self {
        Self::default()
    }

    /// Tells the size of a cell, in device pixels. A picture that comes
    /// without a size in cells covers as many as its pixels need.
    pub fn set_cell_size(&mut self, width: f32, height: f32) {
        if width >= 1.0 && height >= 1.0 {
            self.cell = (width, height);
        }
    }

    /// The marker of a cell that is, or was, part of a picture, and the
    /// placement if it still exists. Without one the cell is painted empty.
    /// `None` for a cell of text.
    pub fn marker(&self, cell: &Cell) -> Option<(Marker, Option<&Placement>)> {
        let marker = marker_of(cell)?;
        (1..self.next_key).contains(&marker.key).then(|| (marker, self.placements.get(&marker.key)))
    }

    pub fn placement(&self, key: u32) -> Option<&Placement> {
        self.placements.get(&key)
    }

    /// The images that are no longer used anywhere. The window keeps a
    /// texture for every image it painted until it is told to drop it.
    pub fn take_retired(&mut self) -> Vec<Arc<RenderImage>> {
        let retired = std::mem::take(&mut self.retired);
        let mut seen = HashSet::new();
        let mut unused = Vec::new();
        for picture in &retired {
            let held = retired.iter().filter(|other| Arc::ptr_eq(other, picture)).count();
            if Arc::strong_count(picture) == held && seen.insert(Arc::as_ptr(picture)) {
                unused.push(picture.image.clone());
            }
        }
        unused
    }

    /// Carries out the command of an APC sequence (the part between
    /// `ESC _` and `ESC \`). Returns the answer for the program, if the
    /// command has one. Sequences that are not graphics commands are
    /// ignored, as the terminal's parser does.
    pub fn handle(&mut self, sequence: &[u8], term: &mut TerminalState) -> Option<String> {
        let body = sequence.strip_prefix(b"G")?;
        let split = body.iter().position(|byte| *byte == b';');
        let (control, payload) = match split {
            Some(at) => (&body[..at], &body[at + 1..]),
            None => (body, &[][..]),
        };
        let keys = Keys::parse(control);
        let more = keys.get(b'm') == 1;

        // Only the first chunk has the keys; the others have `m` alone.
        let (keys, mut data) = match self.pending.take() {
            Some((first, data)) => (first, data),
            None => (keys, Vec::new()),
        };
        if data.len() + payload.len() > MAX_DATA {
            return answer(&keys, Err("EFBIG:too much data".into()));
        }
        data.extend_from_slice(payload);
        if more {
            self.pending = Some((keys, data));
            return None;
        }

        let result = self.run(&keys, &data, term);
        self.trim();
        answer(&keys, result)
    }

    fn run(&mut self, keys: &Keys, data: &[u8], term: &mut TerminalState) -> Result<Option<Ids>, String> {
        let (id, number, placement_id) = (keys.uint(b'i'), keys.uint(b'I'), keys.uint(b'p'));
        if id != 0 && number != 0 {
            return Err("EINVAL:both an image id and an image number".into());
        }
        match keys.letter(b'a', b't') {
            b'q' => {
                decode(keys, data)?;
                Ok(Some((id, 0, 0)))
            }
            b't' => {
                let picture = Arc::new(decode(keys, data)?);
                let id = self.store(id, number, picture);
                Ok(Some((id, number, 0)))
            }
            b'T' => {
                let picture = Arc::new(decode(keys, data)?);
                let id = self.store(id, number, picture.clone());
                self.place(keys, picture, id, term)?;
                Ok(Some((id, number, placement_id)))
            }
            b'p' => {
                let id = if number != 0 { self.numbers.get(&number).copied().unwrap_or(0) } else { id };
                let Some((picture, _)) = self.images.get(&id) else {
                    return Err("ENOENT:no such image".into());
                };
                self.place(keys, picture.clone(), id, term)?;
                Ok(Some((id, number, placement_id)))
            }
            b'd' => {
                self.delete(keys, term);
                Ok(None)
            }
            _ => Err("EINVAL:unsupported action".into()),
        }
    }

    /// Keeps a picture for later commands, if the program has a name for
    /// it. Returns its id.
    fn store(&mut self, id: u32, number: u32, picture: Arc<Picture>) -> u32 {
        let id = match (id, number) {
            (0, 0) => return 0,
            (0, number) => {
                while self.images.contains_key(&self.next_id) {
                    self.next_id = self.next_id.wrapping_add(1).max(1);
                }
                self.numbers.insert(number, self.next_id);
                self.next_id
            }
            (id, _) => id,
        };
        // A new picture under an old id: the old one goes, where it is
        // shown too.
        self.remove_placements(|placement| placement.image_id == id);
        self.serial += 1;
        if let Some((old, _)) = self.images.insert(id, (picture, self.serial)) {
            self.retired.push(old);
        }
        id
    }

    fn place(&mut self, keys: &Keys, picture: Arc<Picture>, image_id: u32, term: &mut TerminalState) -> Result<(), String> {
        if keys.get(b'U') == 1 {
            // A placement for Unicode placeholders, which are not
            // supported: it shows nothing by itself.
            return Ok(());
        }
        let (cell_width, cell_height) = self.cell;
        let (full_width, full_height) = (picture.width as f32, picture.height as f32);
        let x = (keys.uint(b'x') as f32).min(full_width);
        let y = (keys.uint(b'y') as f32).min(full_height);
        let part = |asked: u32, rest: f32| if asked == 0 { rest } else { (asked as f32).min(rest) };
        let width = part(keys.uint(b'w'), full_width - x);
        let height = part(keys.uint(b'h'), full_height - y);
        if width <= 0.0 || height <= 0.0 {
            return Err("EINVAL:nothing of the image is in the part to show".into());
        }

        // With columns and rows the picture is stretched over them, with
        // one of the two the other follows from its shape, and with neither
        // it is shown pixel for pixel.
        let (columns, rows) = (keys.uint(b'c') as f32, keys.uint(b'r') as f32);
        let (size, offset) = match (columns > 0.0, rows > 0.0) {
            (true, true) => ((columns, rows), (0.0, 0.0)),
            (true, false) => ((columns, height * (columns * cell_width / width) / cell_height), (0.0, 0.0)),
            (false, true) => ((width * (rows * cell_height / height) / cell_width, rows), (0.0, 0.0)),
            (false, false) => {
                let offset = |key: u8, cell: f32| (keys.uint(key) as f32).min(cell - 1.0) / cell;
                ((width / cell_width, height / cell_height), (offset(b'X', cell_width), offset(b'Y', cell_height)))
            }
        };
        let cells = |length: f32, most: usize| (length.ceil() as usize).clamp(1, most);
        let cols = cells(offset.0 + size.0, MAX_COLS);
        let rows = cells(offset.1 + size.1, MAX_ROWS);

        let placement_id = keys.uint(b'p');
        if image_id != 0 && placement_id != 0 {
            // The same placement again moves it.
            self.remove_placements(|old| old.image_id == image_id && old.placement_id == placement_id);
        }
        let key = self.next_key;
        self.next_key += 1;
        self.placements.insert(
            key,
            Placement {
                picture,
                source: (x / full_width, y / full_height, width / full_width, height / full_height),
                size,
                offset,
                image_id,
                placement_id,
            },
        );
        mark_cells(term, key, cols, rows, keys.get(b'C') == 1);
        Ok(())
    }

    fn delete(&mut self, keys: &Keys, term: &TerminalState) {
        let what = keys.letter(b'd', b'a');
        let (id, placement_id) = (keys.uint(b'i'), keys.uint(b'p'));
        let (x, y) = (keys.uint(b'x') as usize, keys.uint(b'y') as usize);
        // Cells count from 1 in the protocol.
        let on_screen = |hit: &dyn Fn(usize, usize, (usize, usize)) -> bool| {
            term.with_term(|term| {
                let grid = term.grid();
                let cursor = (grid.cursor.point.line.0.max(0) as usize, grid.cursor.point.column.0);
                let mut found = HashSet::new();
                for line in 0..grid.screen_lines() {
                    for col in 0..grid.columns() {
                        if let Some(marker) = marker_of(&grid[Line(line as i32)][Column(col)])
                            && hit(line, col, cursor)
                        {
                            found.insert(marker.key);
                        }
                    }
                }
                found
            })
        };
        let by_image = |this: &Self, wanted: &dyn Fn(u32) -> bool| -> HashSet<u32> {
            let of_image = |placement: &Placement| placement.image_id != 0 && wanted(placement.image_id);
            let chosen = |placement: &Placement| placement_id == 0 || placement.placement_id == placement_id;
            this.placements.iter().filter(|(_, p)| of_image(p) && chosen(p)).map(|(key, _)| *key).collect()
        };
        let number_id = self.numbers.get(&keys.uint(b'I')).copied().unwrap_or(0);
        let gone = match what.to_ascii_lowercase() {
            b'a' => on_screen(&|_, _, _| true),
            b'c' => on_screen(&|line, col, cursor| (line, col) == cursor),
            b'p' => on_screen(&|line, col, _| (line + 1, col + 1) == (y, x)),
            b'x' => on_screen(&|_, col, _| col + 1 == x),
            b'y' => on_screen(&|line, _, _| line + 1 == y),
            b'i' => by_image(self, &|image| image == id),
            b'n' => by_image(self, &|image| image == number_id),
            b'r' => by_image(self, &|image| (x..=y).contains(&(image as usize))),
            _ => HashSet::new(),
        };

        let mut images: HashSet<u32> = HashSet::new();
        for key in &gone {
            if let Some(placement) = self.placements.remove(key) {
                images.insert(placement.image_id);
                self.retired.push(placement.picture);
            }
        }
        // A capital letter also frees the pictures, once nothing shows them.
        if what.is_ascii_uppercase() {
            match what {
                b'I' => drop(images.insert(id)),
                b'N' => drop(images.insert(number_id)),
                b'R' => images.extend(self.images.keys().filter(|image| (x..=y).contains(&(**image as usize)))),
                _ => {}
            }
            for image in images {
                if !self.placements.values().any(|placement| placement.image_id == image)
                    && let Some((picture, _)) = self.images.remove(&image)
                {
                    self.numbers.retain(|_, id| *id != image);
                    self.retired.push(picture);
                }
            }
        }
    }

    fn remove_placements(&mut self, which: impl Fn(&Placement) -> bool) {
        let keys: Vec<u32> = self.placements.iter().filter(|(_, p)| which(p)).map(|(key, _)| *key).collect();
        for key in keys {
            if let Some(placement) = self.placements.remove(&key) {
                self.retired.push(placement.picture);
            }
        }
    }

    /// The memory the pictures take. One that is shown twice counts once.
    fn bytes(&self) -> usize {
        let stored = self.images.values().map(|(picture, _)| picture);
        let shown = self.placements.values().map(|placement| &placement.picture);
        let mut seen = HashSet::new();
        stored.chain(shown).filter(|picture| seen.insert(Arc::as_ptr(picture))).map(|picture| picture.bytes).sum()
    }

    /// Drops the oldest pictures when there are too many. Nothing tells
    /// when the cells of a picture are gone (scrolled out of the
    /// scrollback, erased, written over), so this is the only limit.
    fn trim(&mut self) {
        while self.placements.len() > MAX_PLACEMENTS || (self.placements.len() > 1 && self.bytes() > MAX_BYTES) {
            if let Some((_, placement)) = self.placements.pop_first() {
                self.retired.push(placement.picture);
            }
        }
        while self.bytes() > MAX_BYTES {
            let oldest = self.images.iter().min_by_key(|(_, (_, serial))| *serial).map(|(id, _)| *id);
            let Some(id) = oldest else {
                break;
            };
            if let Some((picture, _)) = self.images.remove(&id) {
                self.numbers.retain(|_, numbered| *numbered != id);
                self.retired.push(picture);
            }
        }
    }
}

/// Marks the cells a new picture covers: `cols` by `rows` from the cursor,
/// cut off at the right edge. The cursor goes down with the rows (and the
/// screen scrolls for them) and ends behind the last one, as kitty's does.
/// If it is to `stay`, nothing scrolls, and the picture is cut off at the
/// bottom of the screen.
fn mark_cells(term: &mut TerminalState, key: u32, cols: usize, rows: usize, stay: bool) {
    for row in 0..rows {
        let below = term.with_term_mut(|term| {
            let grid = term.grid_mut();
            let cursor = grid.cursor.point;
            let line = Line(cursor.line.0 + if stay { row as i32 } else { 0 });
            if line.0 >= grid.screen_lines() as i32 {
                return true;
            }
            let end = (cursor.column.0 + cols).min(grid.columns());
            for at in cursor.column.0..end {
                grid[line][Column(at)] = marked_cell(Marker { key, row, col: at - cursor.column.0 });
            }
            false
        });
        if below {
            break;
        }
        if !stay && row + 1 < rows {
            // Index: one line down in the same column, scrolling at the
            // bottom.
            term.process_bytes(b"\x1bD");
        }
    }
    if !stay {
        term.process_bytes(format!("\x1b[{cols}C").as_bytes());
    }
}

/// The answer to a command. A command without an id gets none, `q=1`
/// keeps successes back and `q=2` failures too.
fn answer(keys: &Keys, result: Result<Option<Ids>, String>) -> Option<String> {
    let quiet = keys.get(b'q');
    let ((id, number, placement), message) = match result {
        Ok(None) => return None,
        Ok(Some(ids)) if quiet < 1 => (ids, "OK".to_string()),
        Err(message) if quiet < 2 => ((keys.uint(b'i'), keys.uint(b'I'), keys.uint(b'p')), message),
        _ => return None,
    };
    if id == 0 && number == 0 {
        return None;
    }
    let mut names = vec![format!("i={id}")];
    if number != 0 {
        names.push(format!("I={number}"));
    }
    if placement != 0 {
        names.push(format!("p={placement}"));
    }
    Some(format!("\x1b_G{};{message}\x1b\\", names.join(",")))
}

/// Decodes base64. Padding and line breaks are skipped.
fn base64(text: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 3);
    let (mut bits, mut count) = (0u32, 0);
    for &byte in text {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return Err("EINVAL:the data is not base64".into()),
        };
        bits = bits << 6 | value as u32;
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    Ok(out)
}

/// Reads the file a `t=f` or `t=t` transmission names.
fn read_file(name: &[u8], keys: &Keys, temporary: bool) -> Result<Vec<u8>, String> {
    let path = std::path::PathBuf::from(String::from_utf8(name.to_vec()).map_err(|_| "EBADF:not a file name")?);
    let failed = |err: std::io::Error| format!("EBADF:{err}");
    let meta = std::fs::metadata(&path).map_err(failed)?;
    if !meta.is_file() {
        return Err("EBADF:not a regular file".into());
    }
    let (offset, size) = (keys.uint(b'O') as u64, keys.uint(b'S') as u64);
    let size = if size == 0 { meta.len().saturating_sub(offset) } else { size };
    if size > MAX_DATA as u64 {
        return Err("EFBIG:the file is too big".into());
    }
    let mut bytes = Vec::new();
    {
        use std::io::Seek;
        let mut file = std::fs::File::open(&path).map_err(failed)?;
        file.seek(std::io::SeekFrom::Start(offset)).map_err(failed)?;
        file.take(size).read_to_end(&mut bytes).map_err(failed)?;
    }
    // A temporary file is the program's present to the terminal, which is
    // to delete it. Only what is named as kitty asks, in a directory for
    // temporary files, so that a line of output cannot delete any file.
    if temporary {
        let named = path.to_string_lossy().contains("tty-graphics-protocol");
        let places = [std::env::temp_dir(), "/tmp".into(), "/dev/shm".into()];
        if named && places.iter().any(|place| path.starts_with(place)) {
            let _ = std::fs::remove_file(&path);
        }
    }
    Ok(bytes)
}

/// Makes the picture of a transmission.
fn decode(keys: &Keys, data: &[u8]) -> Result<Picture, String> {
    let mut bytes = base64(data)?;
    match keys.letter(b't', b'd') {
        b'd' => {}
        b'f' => bytes = read_file(&bytes, keys, false)?,
        b't' => bytes = read_file(&bytes, keys, true)?,
        _ => return Err("EINVAL:unsupported transmission medium".into()),
    }
    if keys.letter(b'o', 0) == b'z' {
        let mut inflated = Vec::new();
        let read = flate2::read::ZlibDecoder::new(&bytes[..]).take(MAX_DATA as u64 + 1).read_to_end(&mut inflated);
        if read.is_err() {
            return Err("EINVAL:the data is not zlib compressed".into());
        }
        if inflated.len() > MAX_DATA {
            return Err("EFBIG:too much data".into());
        }
        bytes = inflated;
    }

    let mut pixels: image::RgbaImage = match keys.uint(b'f') {
        100 => image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
            .map_err(|err| format!("EBADPNG:{err}"))?
            .into_rgba8(),
        format @ (0 | 24 | 32) => {
            let (width, height) = (keys.uint(b's'), keys.uint(b'v'));
            let channels = if format == 24 { 3 } else { 4 };
            let count = width as u64 * height as u64;
            if count == 0 || count > MAX_PIXELS {
                return Err("EINVAL:the image has no size, or is too big".into());
            }
            let count = count as usize;
            if bytes.len() < count * channels {
                return Err("ENODATA:not enough data for the size of the image".into());
            }
            let mut rgba = Vec::with_capacity(count * 4);
            for pixel in bytes[..count * channels].chunks_exact(channels) {
                rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], if channels == 4 { pixel[3] } else { 255 }]);
            }
            image::RgbaImage::from_raw(width, height, rgba).ok_or("EINVAL:bad image size")?
        }
        _ => return Err("EINVAL:unsupported image format".into()),
    };
    let (width, height) = pixels.dimensions();
    if width == 0 || height == 0 || width as u64 * height as u64 > MAX_PIXELS {
        return Err("EINVAL:the image has no size, or is too big".into());
    }
    let longest = width.max(height);
    if longest > MAX_SIDE {
        let scaled = |side: u32| ((side as u64 * MAX_SIDE as u64 / longest as u64) as u32).max(1);
        pixels = image::imageops::resize(&pixels, scaled(width), scaled(height), image::imageops::FilterType::Triangle);
    }
    // GPUI wants blue first.
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let bytes = pixels.as_raw().len();
    let image = Arc::new(RenderImage::new(vec![image::Frame::new(pixels)]));
    Ok(Picture { image, width, height, bytes })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::GpuiEventProxy;

    fn scan(scanner: &mut Scanner, bytes: &[u8]) -> Vec<String> {
        let mut pieces = Vec::new();
        scanner.feed(bytes, &mut pieces);
        let show = |bytes: &[u8]| String::from_utf8_lossy(bytes).replace('\x1b', "^");
        pieces
            .iter()
            .map(|piece| match piece {
                Piece::Text(text) => format!("text {}", show(text)),
                Piece::Esc => "esc".to_string(),
                Piece::Apc(apc) => format!("apc {}", show(apc)),
            })
            .collect()
    }

    #[test]
    fn the_scanner_takes_apc_sequences_out_of_the_text() {
        let mut scanner = Scanner::default();
        assert_eq!(scan(&mut scanner, b"plain"), ["text plain"]);
        assert_eq!(scan(&mut scanner, b"a\x1b[31mb"), ["text a^[31mb"], "other sequences stay in the text");
        assert_eq!(scan(&mut scanner, b"a\x1b_Gi=1;QUJD\x1b\\b"), ["text a", "apc Gi=1;QUJD", "text b"]);
        assert_eq!(scan(&mut scanner, b"\x1b_Ga=d\x1b\\\x1b_Ga=q\x1b\\"), ["apc Ga=d", "apc Ga=q"]);
    }

    #[test]
    fn the_scanner_keeps_its_place_between_chunks() {
        let whole: &[u8] = b"ab\x1b_Gi=1;QUJD\x1b\\cd\x1b[1mef\x1b";
        for cut in 1..whole.len() {
            let mut scanner = Scanner::default();
            let mut pieces = scan(&mut scanner, &whole[..cut]);
            pieces.extend(scan(&mut scanner, &whole[cut..]));
            pieces.extend(scan(&mut scanner, b"[0m"));
            let apc: Vec<&String> = pieces.iter().filter(|piece| piece.starts_with("apc")).collect();
            assert_eq!(apc, ["apc Gi=1;QUJD"], "cut at {cut}");
            let text: String = pieces
                .iter()
                .filter_map(|piece| piece.strip_prefix("text ").or((piece == "esc").then_some("^")))
                .collect();
            assert_eq!(text, "abcd^[1mef^[0m", "cut at {cut}");
        }
    }

    #[test]
    fn a_sequence_that_is_cut_short_is_dropped() {
        let mut scanner = Scanner::default();
        assert_eq!(scan(&mut scanner, b"\x1b_Gi=1\x18x"), ["text x"], "CAN ends it");
        assert_eq!(scan(&mut scanner, b"\x1b_Gi=1\x1b[1mx"), ["esc", "text [1mx"], "so does another sequence");
        assert_eq!(scan(&mut scanner, b"\x1b_Gi=1\x1b_Gi=2\x1b\\"), ["apc Gi=2"]);
    }

    #[test]
    fn keys_are_numbers_or_letters() {
        let keys = Keys::parse(b"a=T,f=100,z=-3,q=2,bad,=,x=");
        assert_eq!(keys.letter(b'a', b't'), b'T');
        assert_eq!((keys.uint(b'f'), keys.get(b'z'), keys.uint(b'z'), keys.uint(b'q')), (100, -3, 0, 2));
        assert_eq!((keys.letter(b't', b'd'), keys.uint(b'x')), (b'd', 0));
    }

    #[test]
    fn base64_is_decoded_with_or_without_padding() {
        assert_eq!(base64(b"QUJD").unwrap(), b"ABC");
        assert_eq!(base64(b"QUI=").unwrap(), b"AB");
        assert_eq!(base64(b"QUI").unwrap(), b"AB");
        assert_eq!(base64(b"QQ==").unwrap(), b"A");
        assert!(base64(b"Q*").is_err());
    }

    /// A terminal of 20 by 6 cells that are 10 by 20 pixels.
    fn screen() -> (Graphics, TerminalState) {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut graphics = Graphics::new();
        graphics.set_cell_size(10.0, 20.0);
        (graphics, TerminalState::new(20, 6, GpuiEventProxy::new(tx)))
    }

    /// The base64 of `count` red RGBA pixels.
    fn rgba(count: usize) -> String {
        encode(&[255, 0, 0, 255].repeat(count))
    }

    fn send(graphics: &mut Graphics, term: &mut TerminalState, command: &str) -> Option<String> {
        graphics.handle(command.as_bytes(), term).map(|reply| reply.replace('\x1b', "^"))
    }

    /// The screen, with the row of the picture (as a digit) in the cells a
    /// picture is on.
    fn picture_rows(graphics: &Graphics, term: &TerminalState) -> Vec<String> {
        term.with_term(|term| {
            let grid = term.grid();
            (0..grid.screen_lines())
                .map(|line| {
                    let cells = (0..grid.columns()).map(|col| &grid[Line(line as i32)][Column(col)]);
                    let shown = cells.map(|cell| match graphics.marker(cell) {
                        Some((marker, Some(_))) => char::from_digit(marker.row as u32, 10).unwrap_or('+'),
                        Some((_, None)) => 'x',
                        None => cell.c,
                    });
                    shown.collect::<String>().trim_end().to_string()
                })
                .collect()
        })
    }

    fn cursor(term: &TerminalState) -> (i32, usize) {
        term.with_term(|term| (term.grid().cursor.point.line.0, term.grid().cursor.point.column.0))
    }

    #[test]
    fn a_query_is_answered_and_shows_nothing() {
        let (mut graphics, mut term) = screen();
        let reply = send(&mut graphics, &mut term, "Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA");
        assert_eq!(reply.as_deref(), Some("^_Gi=31;OK^\\"));
        assert!(graphics.images.is_empty() && graphics.placements.is_empty());
        let reply = send(&mut graphics, &mut term, "Gi=31,s=2,v=2,a=q,f=24;AAAA");
        assert_eq!(reply.as_deref(), Some("^_Gi=31;ENODATA:not enough data for the size of the image^\\"));
        let reply = send(&mut graphics, &mut term, "Gi=31,a=q,t=s;AAAA");
        assert_eq!(reply.as_deref(), Some("^_Gi=31;EINVAL:unsupported transmission medium^\\"));
        assert_eq!(send(&mut graphics, &mut term, "Gi=31,a=q,t=s,q=2;AAAA"), None, "q=2 keeps errors back");
        assert_eq!(send(&mut graphics, &mut term, "Ga=q,t=s;AAAA"), None, "no id, no answer");
    }

    #[test]
    fn a_picture_covers_the_cells_its_pixels_need() {
        let (mut graphics, mut term) = screen();
        term.process_bytes(b"ab");
        // 25 by 50 pixels: 3 columns and 3 rows of 10 by 20.
        let data = rgba(25 * 50);
        assert_eq!(send(&mut graphics, &mut term, &format!("Ga=T,f=32,s=25,v=50;{data}")), None);
        term.process_bytes(b"cd");
        assert_eq!(picture_rows(&graphics, &term), ["ab000", "  111", "  222cd", "", "", ""]);
        assert_eq!(cursor(&term), (2, 7));
        let placement = graphics.placement(1).unwrap();
        assert_eq!((placement.size, placement.source), ((2.5, 2.5), (0.0, 0.0, 1.0, 1.0)));
    }

    #[test]
    fn columns_and_rows_set_the_size() {
        let (mut graphics, mut term) = screen();
        let data = rgba(20 * 20);
        // 20 by 20 pixels on 4 columns is 40 by 40 pixels: 2 rows.
        send(&mut graphics, &mut term, &format!("Ga=T,s=20,v=20,c=4;{data}"));
        assert_eq!(graphics.placement(1).unwrap().size, (4.0, 2.0));
        assert_eq!(picture_rows(&graphics, &term)[..2], ["0000", "1111"]);
        // On 3 rows it is 60 by 60 pixels: 6 columns.
        send(&mut graphics, &mut term, &format!("Ga=T,s=20,v=20,r=3;{data}"));
        assert_eq!(graphics.placement(2).unwrap().size, (6.0, 3.0));
        // The right half, stretched over 2 by 1.
        send(&mut graphics, &mut term, &format!("Ga=T,s=20,v=20,x=10,c=2,r=1;{data}"));
        let placement = graphics.placement(3).unwrap();
        assert_eq!((placement.size, placement.source), ((2.0, 1.0), (0.5, 0.0, 0.5, 1.0)));
    }

    #[test]
    fn a_picture_scrolls_the_screen_and_goes_with_the_text() {
        let (mut graphics, mut term) = screen();
        term.process_bytes(b"1\r\n2\r\n3\r\n4\r\n");
        let data = rgba(10 * 80);
        send(&mut graphics, &mut term, &format!("Ga=T,s=10,v=80;{data}"));
        assert_eq!(picture_rows(&graphics, &term), ["3", "4", "0", "1", "2", "3"]);
        term.process_bytes(b"\r\nx\r\ny");
        assert_eq!(picture_rows(&graphics, &term), ["0", "1", "2", "3", "x", "y"]);
        // The rows above are in the history, still marked.
        let above = term.with_term(|term| graphics.marker(&term.grid()[Line(-1)][Column(0)]).is_some());
        assert!(!above, "line -1 is the 4");
        term.process_bytes(b"\r\nz");
        let above = term.with_term(|term| graphics.marker(&term.grid()[Line(-1)][Column(0)]).map(|(m, _)| m.row));
        assert_eq!(above, Some(0));
    }

    #[test]
    fn a_picture_that_stays_put_is_cut_off_at_the_edges() {
        let (mut graphics, mut term) = screen();
        term.process_bytes(b"\x1b[5;19H");
        let data = rgba(40 * 80);
        send(&mut graphics, &mut term, &format!("Ga=T,s=40,v=80,C=1;{data}"));
        let rows = picture_rows(&graphics, &term);
        assert_eq!(rows[3..], [String::new(), format!("{:18}00", ""), format!("{:18}11", "")]);
        assert_eq!(cursor(&term), (4, 18));
    }

    #[test]
    fn chunks_make_one_picture() {
        let (mut graphics, mut term) = screen();
        let data = rgba(10 * 20);
        let (first, rest) = data.split_at(40);
        assert_eq!(send(&mut graphics, &mut term, &format!("Ga=T,i=7,s=10,v=20,m=1;{first}")), None);
        assert!(graphics.placements.is_empty());
        assert_eq!(send(&mut graphics, &mut term, &format!("Gm=0;{rest}")).as_deref(), Some("^_Gi=7;OK^\\"));
        assert_eq!(picture_rows(&graphics, &term)[0], "0");
    }

    #[test]
    fn a_stored_picture_is_shown_later_and_by_number() {
        let (mut graphics, mut term) = screen();
        let data = rgba(10 * 20);
        assert_eq!(send(&mut graphics, &mut term, &format!("Ga=t,i=5,s=10,v=20;{data}")).as_deref(), Some("^_Gi=5;OK^\\"));
        assert_eq!(picture_rows(&graphics, &term)[0], "");
        assert_eq!(send(&mut graphics, &mut term, "Ga=p,i=5,p=2,q=1"), None);
        assert_eq!(send(&mut graphics, &mut term, "Ga=p,i=5,p=3").as_deref(), Some("^_Gi=5,p=3;OK^\\"));
        assert_eq!(picture_rows(&graphics, &term)[0], "00");
        assert_eq!(send(&mut graphics, &mut term, "Ga=p,i=6").as_deref(), Some("^_Gi=6;ENOENT:no such image^\\"));

        let reply = send(&mut graphics, &mut term, &format!("Ga=t,I=9,s=10,v=20;{data}")).unwrap();
        assert_eq!(reply, format!("^_Gi={},I=9;OK^\\", 0x7000_0000));
        send(&mut graphics, &mut term, "Ga=p,I=9");
        assert_eq!(picture_rows(&graphics, &term)[0], "000");
        // All three show the one picture of each image.
        assert_eq!(graphics.bytes(), 2 * 10 * 20 * 4);
    }

    #[test]
    fn deleted_pictures_leave_empty_cells() {
        let (mut graphics, mut term) = screen();
        let data = rgba(10 * 20);
        send(&mut graphics, &mut term, &format!("Ga=T,i=1,s=10,v=20;{data}"));
        send(&mut graphics, &mut term, &format!("Ga=T,i=2,s=10,v=20;{data}"));
        send(&mut graphics, &mut term, &format!("Ga=T,s=10,v=20;{data}"));
        assert_eq!(picture_rows(&graphics, &term)[0], "000");

        send(&mut graphics, &mut term, "Ga=d,d=i,i=2");
        assert_eq!(picture_rows(&graphics, &term)[0], "0x0");
        assert!(graphics.images.contains_key(&2), "d=i keeps the picture itself");
        send(&mut graphics, &mut term, "Ga=d,d=I,i=2");
        assert!(!graphics.images.contains_key(&2));

        send(&mut graphics, &mut term, "Ga=d,d=p,x=3,y=1");
        assert_eq!(picture_rows(&graphics, &term)[0], "0xx");
        send(&mut graphics, &mut term, "Ga=d,d=A");
        assert_eq!(picture_rows(&graphics, &term)[0], "xxx");
        assert!(graphics.images.is_empty() && graphics.placements.is_empty());
        // Nothing else holds the pictures: the window can drop all three.
        assert_eq!(graphics.take_retired().len(), 3);
        assert!(graphics.take_retired().is_empty());
    }

    #[test]
    fn a_new_picture_under_an_old_id_replaces_it() {
        let (mut graphics, mut term) = screen();
        let data = rgba(10 * 20);
        send(&mut graphics, &mut term, &format!("Ga=T,i=1,s=10,v=20;{data}"));
        send(&mut graphics, &mut term, &format!("Ga=T,i=1,s=10,v=20;{data}"));
        assert_eq!(picture_rows(&graphics, &term)[0], "x0");
        assert_eq!(graphics.take_retired().len(), 1);
    }

    #[test]
    fn png_and_zlib_are_decoded() {
        let (mut graphics, mut term) = screen();
        let mut png = Vec::new();
        let pixels = image::RgbaImage::from_pixel(30, 20, image::Rgba([1, 2, 3, 255]));
        pixels.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        send(&mut graphics, &mut term, &format!("Ga=T,f=100;{}", encode(&png)));
        let placement = graphics.placement(1).unwrap();
        assert_eq!((placement.picture.width, placement.picture.height, placement.size), (30, 20, (3.0, 1.0)));
        // Blue comes first in the image GPUI gets.
        assert_eq!(placement.picture.image.as_bytes(0).unwrap()[..4], [3, 2, 1, 255]);

        use std::io::Write;
        let mut packed = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        packed.write_all(&[9u8; 10 * 20 * 3]).unwrap();
        let packed = packed.finish().unwrap();
        send(&mut graphics, &mut term, &format!("Ga=T,f=24,o=z,s=10,v=20;{}", encode(&packed)));
        assert_eq!(graphics.placement(2).unwrap().picture.image.as_bytes(0).unwrap()[..4], [9, 9, 9, 255]);

        let reply = send(&mut graphics, &mut term, "Ga=T,i=3,f=100;QUJD").unwrap();
        assert!(reply.starts_with("^_Gi=3;EBADPNG:"), "{reply}");
    }

    #[test]
    fn a_file_is_read_and_a_temporary_one_deleted() {
        let (mut graphics, mut term) = screen();
        let path = std::env::temp_dir().join(format!("rosh-tty-graphics-protocol-{}", std::process::id()));
        std::fs::write(&path, [7u8; 10 * 20 * 3]).unwrap();
        let name = encode(path.to_string_lossy().as_bytes());
        let reply = send(&mut graphics, &mut term, &format!("Ga=T,i=1,t=f,f=24,s=10,v=20;{name}"));
        assert_eq!(reply.as_deref(), Some("^_Gi=1;OK^\\"));
        assert!(path.exists());
        send(&mut graphics, &mut term, &format!("Ga=T,i=2,t=t,f=24,s=10,v=20;{name}"));
        assert!(!path.exists());
        let reply = send(&mut graphics, &mut term, &format!("Ga=T,i=3,t=f,f=24,s=10,v=20;{name}")).unwrap();
        assert!(reply.starts_with("^_Gi=3;EBADF:"), "{reply}");
    }

    #[test]
    fn a_marker_must_have_a_key_that_was_given_out() {
        let (mut graphics, mut term) = screen();
        // The program prints a marker's character itself, in two colours.
        term.process_bytes("\x1b[38;2;0;0;1m\x1b[48;2;0;0;0m\u{100000}".as_bytes());
        assert_eq!(picture_rows(&graphics, &term)[0], "\u{100000}");
        let data = rgba(10 * 20);
        send(&mut graphics, &mut term, &format!("Ga=T,s=10,v=20,C=1;{data}"));
        assert_eq!(picture_rows(&graphics, &term)[0], "00", "now key 1 is a picture's");
    }

    fn encode(bytes: &[u8]) -> String {
        const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let bits = chunk.iter().fold(0u32, |bits, byte| bits << 8 | *byte as u32) << (8 * (3 - chunk.len()));
            for i in 0..=chunk.len() {
                out.push(LETTERS[(bits >> (18 - 6 * i) & 63) as usize] as char);
            }
        }
        out
    }
}
