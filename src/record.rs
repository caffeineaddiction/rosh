//! Session recordings in asciicast v2, the format of asciinema and of
//! [wash](../../wash): a JSON header line, then one JSON array per event.
//! `[seconds, "o", text]` is output and `[seconds, "r", "COLSxROWS"]` a
//! resize. `wash watch play FILE.cast` and asciinema's own tools play them.
//!
//! A recording holds what the program wrote to the terminal, as it came out
//! of the PTY. It does not hold what was typed, except as far as the
//! program echoed it.

use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Writes one recording.
pub struct Recorder<W: Write> {
    out: W,
    start: Instant,
    /// The start of a UTF-8 character whose rest has not arrived yet.
    /// Events are JSON text, so a character must not be split over two.
    carry: Vec<u8>,
    size: (usize, usize),
    /// The header, until it is written. It waits for the first resize: the
    /// window learns its real size only when it is first drawn, a moment
    /// after the program has started to print.
    header: Option<Header>,
    /// Events from before the header was written.
    early: Vec<String>,
}

struct Header {
    title: String,
    timestamp: u64,
}

/// The header is written after this many events even if no resize came.
const MAX_EARLY_EVENTS: usize = 256;

impl Recorder<BufWriter<File>> {
    /// Starts a recording in a new file. The directories above it are made.
    pub fn create(path: &Path, cols: usize, rows: usize, title: &str) -> io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        Ok(Self::new(BufWriter::new(File::create(path)?), cols, rows, title, timestamp))
    }
}

impl<W: Write> Recorder<W> {
    /// A recording of a terminal that is `cols` by `rows` until it is told
    /// otherwise. `timestamp` is the start in seconds since 1970.
    pub fn new(out: W, cols: usize, rows: usize, title: &str, timestamp: u64) -> Self {
        Self {
            out,
            start: Instant::now(),
            carry: Vec::new(),
            size: (cols, rows),
            header: Some(Header { title: title.to_string(), timestamp }),
            early: Vec::new(),
        }
    }

    /// Writes the header, with the size as it is now, and the events that
    /// waited for it.
    fn write_header(&mut self) -> io::Result<()> {
        let Some(header) = self.header.take() else {
            return Ok(());
        };
        let (cols, rows) = self.size;
        // Every terminal rosh starts is an xterm-256color to its programs,
        // also on Windows, where TERM is not set.
        writeln!(
            self.out,
            r#"{{"version": 2, "width": {cols}, "height": {rows}, "timestamp": {}, "title": {}, "env": {{"TERM": "xterm-256color"}}}}"#,
            header.timestamp,
            json_string(&header.title)
        )?;
        for line in std::mem::take(&mut self.early) {
            self.out.write_all(line.as_bytes())?;
        }
        self.out.flush()
    }

    fn event(&mut self, kind: &str, data: &str) -> io::Result<()> {
        let seconds = self.start.elapsed().as_secs_f64();
        let line = format!("[{seconds:.6}, \"{kind}\", {}]\n", json_string(data));
        if self.header.is_some() {
            self.early.push(line);
            if self.early.len() < MAX_EARLY_EVENTS {
                return Ok(());
            }
            return self.write_header();
        }
        self.out.write_all(line.as_bytes())?;
        // A recording should be whole up to the moment rosh is killed.
        self.out.flush()
    }

    /// Records output from the program.
    pub fn output(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut data = std::mem::take(&mut self.carry);
        data.extend_from_slice(bytes);
        let cut = data.len() - incomplete_tail(&data);
        self.carry = data.split_off(cut);
        if data.is_empty() {
            return Ok(());
        }
        // Bytes that are not UTF-8 become U+FFFD, as they do in wash.
        self.event("o", &String::from_utf8_lossy(&data))
    }

    /// Records a change of the terminal's size.
    pub fn resize(&mut self, cols: usize, rows: usize) -> io::Result<()> {
        if self.header.is_some() {
            // The first size is the header's.
            self.size = (cols, rows);
            return self.write_header();
        }
        if (cols, rows) == self.size {
            return Ok(());
        }
        self.size = (cols, rows);
        self.event("r", &format!("{cols}x{rows}"))
    }
}

impl<W: Write> Drop for Recorder<W> {
    /// A session that ended before its window was drawn still gets a file.
    fn drop(&mut self) {
        let _ = self.write_header();
    }
}

/// How many bytes at the end of `bytes` begin a UTF-8 character that is not
/// complete yet.
fn incomplete_tail(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(3) {
        let byte = bytes[bytes.len() - back];
        if byte < 0x80 {
            return 0;
        }
        if byte >= 0xC0 {
            // A lead byte: it says how long the character is.
            let length = if byte >= 0xF0 { 4 } else if byte >= 0xE0 { 3 } else { 2 };
            return if back < length { back } else { 0 };
        }
    }
    0
}

/// `text` as a JSON string, with its quotes.
fn json_string(text: &str) -> String {
    let mut json = String::with_capacity(text.len() + 2);
    json.push('"');
    for c in text.chars() {
        match c {
            '"' => json.push_str("\\\""),
            '\\' => json.push_str("\\\\"),
            '\n' => json.push_str("\\n"),
            '\r' => json.push_str("\\r"),
            '\t' => json.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => json.push_str(&format!("\\u{:04x}", c as u32)),
            c => json.push(c),
        }
    }
    json.push('"');
    json
}

/// The recording that is running, if one is. The reader thread writes to
/// it and the window starts and stops it.
pub type Slot = Arc<Mutex<Option<Recorder<BufWriter<File>>>>>;

/// Passes the program's output through and records it on the way.
pub struct Tee<R> {
    pub inner: R,
    pub recorder: Slot,
}

impl<R: Read> Read for Tee<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        if let Some(recorder) = self.recorder.lock().unwrap().as_mut() {
            // A recording that cannot be written must not stop the terminal.
            let _ = recorder.output(&buffer[..count]);
        }
        Ok(count)
    }
}

/// The directory for recordings when the settings name none:
/// `rosh/recordings` in the user's data directory.
pub fn default_dir() -> PathBuf {
    let env = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let data = if cfg!(windows) {
        env("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        env("HOME").map(|home| home.join("Library/Application Support"))
    } else {
        env("XDG_DATA_HOME").or_else(|| env("HOME").map(|home| home.join(".local/share")))
    };
    data.unwrap_or_else(|| PathBuf::from(".")).join("rosh").join("recordings")
}

/// A new file in `dir`, named after the time (UTC).
pub fn new_file_in(dir: &Path) -> PathBuf {
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    dir.join(format!("rosh-{}.cast", file_time(seconds)))
}

/// Seconds since 1970 as `YYYYMMDD-HHMMSS`, in UTC.
fn file_time(seconds: u64) -> String {
    // Days to a date: Howard Hinnant's civil_from_days.
    let days = (seconds / 86_400) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    let time = seconds % 86_400;
    format!("{year:04}{month:02}{day:02}-{:02}{:02}{:02}", time / 3600, time / 60 % 60, time % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorded(steps: impl FnOnce(&mut Recorder<&mut Vec<u8>>)) -> Vec<String> {
        let mut file = Vec::new();
        let mut recorder = Recorder::new(&mut file, 80, 24, "pwsh \"x\"", 1_800_000_000);
        steps(&mut recorder);
        drop(recorder);
        String::from_utf8(file).unwrap().lines().map(str::to_string).collect()
    }

    /// An event line without its time.
    fn event(line: &str) -> &str {
        line.split_once(", ").unwrap().1
    }

    #[test]
    fn the_header_is_asciicast_v2() {
        let lines = recorded(|_| {});
        assert_eq!(
            lines,
            [r#"{"version": 2, "width": 80, "height": 24, "timestamp": 1800000000, "title": "pwsh \"x\"", "env": {"TERM": "xterm-256color"}}"#]
        );
    }

    #[test]
    fn the_header_has_the_size_of_the_first_resize() {
        // The program prints before the window knows how big it is.
        let lines = recorded(|r| {
            r.output(b"early").unwrap();
            r.resize(181, 49).unwrap();
            r.output(b"late").unwrap();
        });
        assert!(lines[0].starts_with(r#"{"version": 2, "width": 181, "height": 49, "#));
        assert_eq!(lines.len(), 3, "the first resize is not an event");
        assert_eq!(event(&lines[1]), r#""o", "early"]"#);
        assert_eq!(event(&lines[2]), r#""o", "late"]"#);
    }

    #[test]
    fn the_header_does_not_wait_for_ever() {
        let mut file = Vec::new();
        let mut recorder = Recorder::new(&mut file, 80, 24, "sh", 0);
        for _ in 0..MAX_EARLY_EVENTS - 1 {
            recorder.output(b"x").unwrap();
        }
        assert!(recorder.header.is_some());
        recorder.output(b"x").unwrap();
        assert!(recorder.header.is_none());
        drop(recorder);
        assert_eq!(String::from_utf8(file).unwrap().lines().count(), 1 + MAX_EARLY_EVENTS);
    }

    #[test]
    fn output_and_resizes_are_events_in_order() {
        let lines = recorded(|r| {
            r.output(b"hi\r\n").unwrap();
            r.resize(80, 24).unwrap(); // the first size: the header's
            r.resize(80, 24).unwrap(); // no change: nothing written
            r.resize(120, 40).unwrap();
            r.output(b"\x1b[31mred\x1b[0m").unwrap();
        });
        assert_eq!(lines.len(), 4);
        assert_eq!(event(&lines[1]), r#""o", "hi\r\n"]"#);
        assert_eq!(event(&lines[2]), r#""r", "120x40"]"#);
        assert_eq!(event(&lines[3]), r#""o", "\u001b[31mred\u001b[0m"]"#);
        // Times are seconds with six decimals, and do not go back.
        let time = |line: &str| line[1..].split_once(',').unwrap().0.parse::<f64>().unwrap();
        assert!(lines[1].starts_with("[0.") && time(&lines[1]) <= time(&lines[3]));
    }

    #[test]
    fn a_character_split_over_two_reads_stays_whole() {
        let euro = "€".as_bytes(); // three bytes
        let lines = recorded(|r| {
            r.output(&[b'a', euro[0]]).unwrap();
            r.output(&[euro[1]]).unwrap(); // still not complete: no event
            r.output(&[euro[2], b'b']).unwrap();
        });
        assert_eq!(lines.len(), 3);
        assert_eq!(event(&lines[1]), r#""o", "a"]"#);
        assert_eq!(event(&lines[2]), r#""o", "€b"]"#);
    }

    #[test]
    fn incomplete_tails() {
        assert_eq!(incomplete_tail(b"abc"), 0);
        assert_eq!(incomplete_tail("é".as_bytes()), 0);
        assert_eq!(incomplete_tail(&"é".as_bytes()[..1]), 1);
        let emoji = "😀".as_bytes(); // four bytes
        assert_eq!(incomplete_tail(&emoji[..1]), 1);
        assert_eq!(incomplete_tail(&emoji[..3]), 3);
        assert_eq!(incomplete_tail(emoji), 0);
        // A stray continuation byte is not the start of anything.
        assert_eq!(incomplete_tail(&[b'a', 0x80]), 0);
    }

    #[test]
    fn bytes_that_are_not_utf8_do_not_break_the_file() {
        let lines = recorded(|r| r.output(&[b'a', 0xFF, b'b']).unwrap());
        assert_eq!(event(&lines[1]), "\"o\", \"a\u{FFFD}b\"]");
    }

    #[test]
    fn json_strings_escape_what_json_requires() {
        assert_eq!(json_string("a\"b\\c"), r#""a\"b\\c""#);
        assert_eq!(json_string("\x07\x1b\x7f\t\r\n"), r#""\u0007\u001b\u007f\t\r\n""#);
        assert_eq!(json_string("π €"), "\"π €\"");
    }

    #[test]
    fn tee_passes_output_through() {
        let mut tee = Tee { inner: &b"hello"[..], recorder: Slot::default() };
        let mut read = String::new();
        tee.read_to_string(&mut read).unwrap();
        assert_eq!(read, "hello");
    }

    #[test]
    fn file_times_are_utc_dates() {
        assert_eq!(file_time(0), "19700101-000000");
        assert_eq!(file_time(951_782_400), "20000229-000000"); // a leap day
        assert_eq!(file_time(1_800_000_000), "20270115-080000");
        assert_eq!(file_time(1_796_860_799), "20261209-235959");
    }
}
