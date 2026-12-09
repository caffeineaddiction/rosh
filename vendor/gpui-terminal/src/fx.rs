//! Text effects: characters that appear on the line being edited flicker in,
//! and characters that are deleted dissolve. Modelled on
//! [aniterm](https://github.com/debarjunthakur/aniterm).
//!
//! A terminal does not know what the user typed; it only sees the program's
//! output. So the effects are driven by what changed on the cursor's line:
//! the line is recorded before a chunk of output is processed and compared
//! with the line afterwards. Output that moves the cursor to another line
//! (a command's output, a full-screen redraw) is never animated.
//!
//! | change on the cursor's line | effect |
//! |---|---|
//! | one or two new characters (typing) | [`Kind::Type`]: noise, then the character pops in |
//! | more new characters (completion, history, paste) | [`Kind::Scramble`]: resolves out of noise, left to right |
//! | characters gone (backspace, kill line) | [`Kind::Dissolve`]: the old character fades and sinks |

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Characters that stand in for a character that has not settled yet.
const NOISE: &[u8] = b"!<>-_\\/[]{}=+*^?#~";

/// A chunk of output larger than this is a redraw, not editing.
const MAX_BYTES: usize = 4096;

/// At most this many cells are animated at once.
const MAX_CELLS: usize = 300;

/// More new characters than this at once is not typing.
const TYPING_CELLS: usize = 2;

const TYPE_TIME: f32 = 0.16;
const SCRAMBLE_TIME: f32 = 0.22;
const DISSOLVE_TIME: f32 = 0.20;
/// The scramble reaches the last changed cell after at most this long.
const SCRAMBLE_SWEEP: f32 = 0.25;
/// Noise changes this often.
const NOISE_STEP: f32 = 0.03;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Type,
    Scramble,
    Dissolve,
}

/// How to draw one cell right now, instead of the way the grid says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellFx {
    /// Draw this character instead of the cell's own.
    pub ch: Option<char>,
    /// Opacity of the character, 0 to 1.
    pub alpha: f32,
    /// Size of the character; 1 is normal. It grows around its centre.
    pub scale: f32,
    /// Vertical shift in cell heights; positive is down.
    pub dy: f32,
}

/// The cursor's line at one moment.
#[derive(Clone, Debug, PartialEq)]
pub struct LineSnapshot {
    /// Grid line of the cursor.
    pub line: i32,
    pub chars: Vec<char>,
}

/// One cell that changed between two snapshots of a line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Change {
    pub col: usize,
    pub kind: Kind,
    /// The character to animate: the new one, or for [`Kind::Dissolve`] the
    /// one that was there.
    pub ch: char,
    /// Seconds to wait before this cell starts.
    pub delay: f32,
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\0'
}

/// Compares the cursor's line before and after a chunk of output.
/// Returns nothing when the cursor went to another line or the terminal was
/// resized in between.
pub fn diff(before: &LineSnapshot, after: &LineSnapshot) -> Vec<Change> {
    if before.line != after.line || before.chars.len() != after.chars.len() {
        return Vec::new();
    }
    let changed = |&(_, (old, new)): &(usize, (&char, &char))| {
        old != new && !(is_blank(*old) && is_blank(*new))
    };
    let cells = || before.chars.iter().zip(&after.chars).enumerate().filter(changed);

    let appeared = cells().filter(|(_, (_, new))| !is_blank(**new)).count();
    if cells().count() > MAX_CELLS {
        return Vec::new();
    }
    let kind = if appeared <= TYPING_CELLS { Kind::Type } else { Kind::Scramble };
    let step = if appeared > 1 { SCRAMBLE_SWEEP / (appeared - 1) as f32 } else { 0.0 };
    let step = step.min(0.012);

    let mut rank = 0;
    cells()
        .map(|(col, (old, new))| {
            if is_blank(*new) {
                Change { col, kind: Kind::Dissolve, ch: *old, delay: 0.0 }
            } else {
                let delay = if kind == Kind::Scramble { rank as f32 * step } else { 0.0 };
                rank += 1;
                Change { col, kind, ch: *new, delay }
            }
        })
        .collect()
}

/// A noise character for cell `col` at time step `step`. The same inputs
/// give the same character, so a frame can be drawn twice without flicker.
fn noise(col: usize, step: u32) -> char {
    let mut x = (col as u32).wrapping_mul(0x9E37_79B1) ^ step.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    NOISE[x as usize % NOISE.len()] as char
}

fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t)
}

/// How a change looks `t` seconds after it started. `None` when it is over
/// (or, for a delayed cell of a scramble, `Some` with nothing visible yet).
pub fn cell_at(change: &Change, t: f32) -> Option<CellFx> {
    let t = t - change.delay;
    let step = (t.max(0.0) / NOISE_STEP) as u32;
    match change.kind {
        Kind::Type => {
            let p = t / TYPE_TIME;
            if p >= 1.0 {
                return None;
            }
            // Noise for the first third, then the character itself, a
            // little too big, settling to its size.
            let ch = (p < 0.35).then(|| noise(change.col, step));
            Some(CellFx { ch, alpha: 0.35 + 0.65 * ease_out(p), scale: 1.0 + 0.45 * (1.0 - ease_out(p)), dy: 0.0 })
        }
        Kind::Scramble => {
            if t < 0.0 {
                // Not reached yet: nothing to see.
                return Some(CellFx { ch: None, alpha: 0.0, scale: 1.0, dy: 0.0 });
            }
            let p = t / SCRAMBLE_TIME;
            if p >= 1.0 {
                return None;
            }
            let ch = (p < 0.7).then(|| noise(change.col, step));
            Some(CellFx { ch, alpha: 0.3 + 0.7 * p, scale: 1.0, dy: 0.0 })
        }
        Kind::Dissolve => {
            let p = t / DISSOLVE_TIME;
            if p >= 1.0 {
                return None;
            }
            let ch = if p > 0.45 { noise(change.col, step) } else { change.ch };
            Some(CellFx { ch: Some(ch), alpha: (1.0 - p) * 0.9, scale: 1.0 - 0.3 * p, dy: 0.25 * p * p })
        }
    }
}

/// The longest any effect can last.
fn longest() -> Duration {
    Duration::from_secs_f32(SCRAMBLE_SWEEP + SCRAMBLE_TIME + 0.05)
}

/// The effects that are running.
pub struct Effects {
    enabled: bool,
    /// Grid line the running effects are on.
    line: i32,
    running: Vec<(Instant, Change)>,
}

impl Effects {
    pub fn new(enabled: bool) -> Self {
        Self { enabled, line: 0, running: Vec::new() }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Turns the effects on or off. Turning them off ends those that run.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.running.clear();
        }
    }

    /// Call after `bytes` bytes of output were processed, with the cursor's
    /// line as it was before and as it is now.
    pub fn observe(&mut self, before: &LineSnapshot, after: &LineSnapshot, bytes: usize, now: Instant) {
        if !self.enabled {
            return;
        }
        if after.line != self.line || before.line != after.line {
            // The cursor left the line: whatever was running is in the
            // wrong place now.
            self.running.clear();
            self.line = after.line;
        }
        if bytes > MAX_BYTES {
            return;
        }
        for change in diff(before, after) {
            // A cell has one effect at a time; the newest wins.
            self.running.retain(|(_, old)| old.col != change.col);
            self.running.push((now, change));
        }
    }

    /// Something is still moving: keep drawing frames.
    pub fn active(&self) -> bool {
        !self.running.is_empty()
    }

    /// The cells to draw differently at `now`, by (grid line, column).
    /// Effects that are over are dropped.
    pub fn frame(&mut self, now: Instant) -> HashMap<(i32, usize), CellFx> {
        let line = self.line;
        let mut cells = HashMap::new();
        self.running.retain(|(start, change)| {
            let elapsed = now.saturating_duration_since(*start);
            if elapsed > longest() {
                return false;
            }
            match cell_at(change, elapsed.as_secs_f32()) {
                Some(fx) => {
                    cells.insert((line, change.col), fx);
                    true
                }
                None => false,
            }
        });
        cells
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(line: i32, text: &str) -> LineSnapshot {
        let mut chars: Vec<char> = text.chars().collect();
        chars.resize(40, ' ');
        LineSnapshot { line, chars }
    }

    #[test]
    fn typing_one_character_is_a_type_effect() {
        let changes = diff(&snap(3, "$ ech"), &snap(3, "$ echo"));
        assert_eq!(changes, vec![Change { col: 5, kind: Kind::Type, ch: 'o', delay: 0.0 }]);
    }

    #[test]
    fn backspace_dissolves_the_old_character() {
        let changes = diff(&snap(3, "$ echo"), &snap(3, "$ ech"));
        assert_eq!(changes, vec![Change { col: 5, kind: Kind::Dissolve, ch: 'o', delay: 0.0 }]);
    }

    #[test]
    fn a_completion_scrambles_left_to_right() {
        let changes = diff(&snap(3, "$ git ch"), &snap(3, "$ git checkout"));
        assert_eq!(changes.len(), 6);
        assert!(changes.iter().all(|c| c.kind == Kind::Scramble));
        assert_eq!(changes[0].col, 8);
        assert!(changes.windows(2).all(|w| w[0].delay < w[1].delay));
        assert!(changes.last().unwrap().delay <= SCRAMBLE_SWEEP);
    }

    #[test]
    fn history_recall_replaces_and_dissolves() {
        // "make test" -> "ls": two cells change, the rest go.
        let changes = diff(&snap(0, "$ make test"), &snap(0, "$ ls"));
        let kinds: Vec<_> = changes.iter().map(|c| c.kind).collect();
        assert_eq!(&kinds[..2], &[Kind::Type, Kind::Type]);
        assert!(kinds[2..].iter().all(|k| *k == Kind::Dissolve));
        // Eight cells: the space in "make test" was blank and stays blank.
        assert_eq!(changes.len(), "make test".len() - 1);
    }

    #[test]
    fn another_line_or_another_width_is_not_animated() {
        assert!(diff(&snap(3, "$ a"), &snap(4, "$ ab")).is_empty());
        let mut wide = snap(3, "$ ab");
        wide.chars.push(' ');
        assert!(diff(&snap(3, "$ a"), &wide).is_empty());
        assert!(diff(&snap(3, "$ a"), &snap(3, "$ a")).is_empty());
    }

    #[test]
    fn effects_end_and_settle_on_the_real_character() {
        let typed = Change { col: 5, kind: Kind::Type, ch: 'o', delay: 0.0 };
        let first = cell_at(&typed, 0.0).unwrap();
        assert!(first.ch.is_some() && first.scale > 1.0 && first.alpha < 1.0);
        // Late in the effect the cell's own character shows.
        assert_eq!(cell_at(&typed, TYPE_TIME * 0.9).unwrap().ch, None);
        assert_eq!(cell_at(&typed, TYPE_TIME), None);

        let gone = Change { col: 5, kind: Kind::Dissolve, ch: 'o', delay: 0.0 };
        assert_eq!(cell_at(&gone, 0.0).unwrap().ch, Some('o'));
        assert_eq!(cell_at(&gone, DISSOLVE_TIME), None);

        let late = Change { col: 9, kind: Kind::Scramble, ch: 'x', delay: 0.1 };
        assert_eq!(cell_at(&late, 0.05).unwrap().alpha, 0.0);
        assert_eq!(cell_at(&late, 0.1 + SCRAMBLE_TIME), None);
    }

    #[test]
    fn noise_is_stable_within_a_step() {
        assert_eq!(noise(4, 2), noise(4, 2));
        assert!(NOISE.contains(&(noise(4, 2) as u8)));
    }

    #[test]
    fn observe_runs_effects_and_drops_them_when_the_cursor_leaves() {
        let mut fx = Effects::new(true);
        let t0 = Instant::now();
        fx.observe(&snap(3, "$ ech"), &snap(3, "$ echo"), 1, t0);
        assert!(fx.active());
        assert!(fx.frame(t0).contains_key(&(3, 5)));

        // Enter: the cursor is on the next line.
        fx.observe(&snap(3, "$ echo"), &snap(4, ""), 2, t0);
        assert!(!fx.active());

        // A big chunk is a redraw.
        fx.observe(&snap(4, ""), &snap(4, "hello"), MAX_BYTES + 1, t0);
        assert!(!fx.active());

        // Effects end by themselves.
        fx.observe(&snap(4, ""), &snap(4, "h"), 1, t0);
        assert!(fx.frame(t0 + Duration::from_secs(1)).is_empty());
        assert!(!fx.active());

        let mut off = Effects::new(false);
        off.observe(&snap(3, "$ ech"), &snap(3, "$ echo"), 1, t0);
        assert!(!off.active());
    }
}
