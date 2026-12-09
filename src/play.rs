//! Playing a recording: an asciicast v2 file (`.cast`, or `.cast.gz` as
//! wash writes them) shown in a tab as it was recorded.
//!
//! A terminal view reads its program's output from a reader. For a
//! recording, the "program" is a thread ([`Player`]) that hands out the
//! recorded output at the recorded times. It can be paused, sped up, started
//! again and stopped.
//!
//! Long pauses in a recording are cut to [`IDLE_LIMIT`], as wash's player
//! does.

use serde_json::Value;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// No pause in playback is longer than this.
pub const IDLE_LIMIT: f64 = 2.0;

pub const SPEEDS: [f64; 7] = [0.25, 0.5, 1.0, 2.0, 4.0, 8.0, 16.0];

/// One event of a recording.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Output(Vec<u8>),
    Resize(usize, usize),
}

/// A recording, read into memory.
#[derive(Clone, Debug, PartialEq)]
pub struct Cast {
    pub cols: usize,
    pub rows: usize,
    pub title: String,
    /// Seconds from the start, and what happened then.
    pub events: Vec<(f64, Event)>,
}

impl Cast {
    /// The time of the last event.
    pub fn duration(&self) -> f64 {
        self.events.last().map_or(0.0, |(time, _)| *time)
    }

    /// Reads a recording from a file, gzipped or not.
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = std::fs::File::open(path).map_err(|err| err.to_string())?;
        let mut reader = BufReader::new(file);
        // A gzip file starts with these two bytes; JSON never does.
        let gzipped = reader.fill_buf().map_err(|err| err.to_string())?.starts_with(&[0x1f, 0x8b]);
        if gzipped {
            // wash appends a gzip member each time a recording is resumed.
            Self::read(BufReader::new(flate2::bufread::MultiGzDecoder::new(reader)))
        } else {
            Self::read(reader)
        }
    }

    /// Reads a recording: a header line, then a line for each event.
    /// Events that are not output or a resize (markers, input) are skipped.
    pub fn read(reader: impl BufRead) -> Result<Self, String> {
        let mut lines = reader.lines();
        let header = lines.next().ok_or("the file is empty")?.map_err(|err| err.to_string())?;
        let header: Value = serde_json::from_str(&header).map_err(|err| format!("header: {err}"))?;
        if header["version"].as_u64() != Some(2) {
            return Err("not an asciicast v2 recording".into());
        }
        let size = |name: &str| header[name].as_u64().filter(|n| (1..=10_000).contains(n)).map(|n| n as usize);
        let (cols, rows) = size("width").zip(size("height")).ok_or("header: no width and height")?;
        let title = header["title"].as_str().unwrap_or("").to_string();

        let mut events = Vec::new();
        let mut lines = lines.enumerate().peekable();
        while let Some((number, line)) = lines.next() {
            let line = line.map_err(|err| err.to_string())?;
            if line.trim().is_empty() {
                continue;
            }
            let bad = || format!("line {}: not an event", number + 2);
            let event: Value = match serde_json::from_str(&line) {
                Ok(event) => event,
                // A recording that was cut off in the middle of a line
                // (the recorder was killed) plays up to there.
                Err(_) if lines.peek().is_none() => break,
                Err(_) => return Err(bad()),
            };
            let (time, kind, data) = (event[0].as_f64(), event[1].as_str(), event[2].as_str());
            let (Some(time), Some(kind), Some(data)) = (time, kind, data) else {
                return Err(bad());
            };
            match kind {
                "o" => events.push((time, Event::Output(data.as_bytes().to_vec()))),
                "r" => {
                    let size = data.split_once('x').and_then(|(c, r)| c.parse().ok().zip(r.parse().ok()));
                    let (cols, rows): (usize, usize) = size.ok_or_else(bad)?;
                    if cols > 0 && rows > 0 {
                        events.push((time, Event::Resize(cols, rows)));
                    }
                }
                _ => {}
            }
        }
        Ok(Self { cols, rows, title, events })
    }
}

/// What the user can tell a player.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Control {
    /// Pause, or go on.
    Toggle,
    Faster,
    Slower,
    /// Start again from the beginning.
    Restart,
}

/// What a player is doing, for the tab's label.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Status {
    pub paused: bool,
    pub ended: bool,
    pub speed: f64,
    /// Seconds of the recording played, and its length.
    pub position: f64,
    pub duration: f64,
}

/// Where a player sends what it plays.
pub trait Screen: Send + 'static {
    /// Output for the terminal. Returns false when nobody listens any more.
    fn output(&mut self, bytes: Vec<u8>) -> bool;
    fn resize(&mut self, cols: usize, rows: usize);
    /// The status changed.
    fn status(&mut self, status: Status);
}

/// The handle of a playing recording. Dropping it stops the player.
pub struct Player {
    controls: Sender<Control>,
    pub status: Arc<Mutex<Status>>,
}

impl Player {
    /// Starts playing `cast` to `screen` in a thread of its own.
    pub fn start(cast: Cast, mut screen: impl Screen) -> Self {
        let (controls, inbox) = channel();
        let first = Status { paused: false, ended: false, speed: 1.0, position: 0.0, duration: cast.duration() };
        let status = Arc::new(Mutex::new(first));
        let shared = status.clone();
        std::thread::spawn(move || {
            play(&cast, &inbox, |change| match change {
                Change::Output(bytes) => screen.output(bytes),
                Change::Resize(cols, rows) => {
                    screen.resize(cols, rows);
                    true
                }
                Change::Status(status) => {
                    *shared.lock().unwrap() = status;
                    screen.status(status);
                    true
                }
            })
        });
        Self { controls, status }
    }

    pub fn control(&self, control: Control) {
        let _ = self.controls.send(control);
    }

    pub fn status(&self) -> Status {
        *self.status.lock().unwrap()
    }
}

enum Change {
    Output(Vec<u8>),
    Resize(usize, usize),
    Status(Status),
}

/// Erases the screen and the scrollback and resets the terminal: the state
/// a recording starts from.
const RESET: &[u8] = b"\x1bc\x1b[3J";

/// Plays `cast` until the controls' sender is dropped or `emit` returns
/// false. After the last event it waits: `Control::Restart` plays again.
fn play(cast: &Cast, controls: &Receiver<Control>, mut emit: impl FnMut(Change) -> bool) {
    let mut status = Status { paused: false, ended: false, speed: 1.0, position: 0.0, duration: cast.duration() };
    let mut next = 0;
    // When the next event is due, in unpaused time at the current speed.
    let mut due = Instant::now();
    // While paused: how much of the wait for the next event was left.
    let mut left = Duration::ZERO;
    if !emit(Change::Resize(cast.cols, cast.rows)) {
        return;
    }

    loop {
        // Wait for the next event's time, or for ever when there is none
        // to wait for; a control ends the wait.
        let waiting = status.paused || next >= cast.events.len();
        let control = if waiting {
            controls.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            controls.recv_timeout(due.saturating_duration_since(Instant::now()))
        };
        match control {
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                let (time, event) = &cast.events[next];
                let alive = match event {
                    Event::Output(bytes) => emit(Change::Output(bytes.clone())),
                    Event::Resize(cols, rows) => emit(Change::Resize(*cols, *rows)),
                };
                if !alive {
                    return;
                }
                status.position = *time;
                next += 1;
                match cast.events.get(next) {
                    Some((following, _)) => due = Instant::now() + pause(*time, *following, status.speed),
                    None => status.ended = true,
                }
                // The position changes with every event; the label shows
                // only the state, so tell about the end and nothing else.
                if status.ended && !emit(Change::Status(status)) {
                    return;
                }
            }
            Ok(control) => {
                if !status.paused {
                    left = due.saturating_duration_since(Instant::now());
                }
                match control {
                    Control::Toggle if status.ended => {}
                    Control::Toggle => {
                        status.paused = !status.paused;
                        // Going on: what was left of the wait is still left.
                        due = Instant::now() + left;
                    }
                    Control::Faster | Control::Slower => {
                        let at = SPEEDS.iter().position(|s| *s == status.speed).unwrap_or(2);
                        let to = if control == Control::Faster { (at + 1).min(SPEEDS.len() - 1) } else { at.saturating_sub(1) };
                        left = Duration::from_secs_f64(left.as_secs_f64() * status.speed / SPEEDS[to]);
                        status.speed = SPEEDS[to];
                        due = Instant::now() + left;
                    }
                    Control::Restart => {
                        next = 0;
                        status = Status { speed: status.speed, paused: false, ended: false, position: 0.0, ..status };
                        due = Instant::now();
                        if !emit(Change::Output(RESET.to_vec())) || !emit(Change::Resize(cast.cols, cast.rows)) {
                            return;
                        }
                    }
                }
                if !emit(Change::Status(status)) {
                    return;
                }
            }
        }
    }
}

/// How long to wait between two events of a recording.
fn pause(from: f64, to: f64, speed: f64) -> Duration {
    Duration::from_secs_f64((to - from).clamp(0.0, IDLE_LIMIT) / speed)
}

/// The reader that a terminal view gets for a recording: it blocks until
/// the player has output, and ends when the player is gone.
pub struct Output(pub Receiver<Vec<u8>>, pub Vec<u8>);

impl Read for Output {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.1.is_empty() {
            match self.0.recv() {
                Ok(bytes) => self.1 = bytes,
                Err(_) => return Ok(0),
            }
        }
        let count = buffer.len().min(self.1.len());
        buffer[..count].copy_from_slice(&self.1[..count]);
        self.1.drain(..count);
        Ok(count)
    }
}

/// `m:ss` for a number of seconds.
pub fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const CAST: &str = r#"{"version": 2, "width": 90, "height": 30, "title": "demo"}
[0.1, "o", "hello\r\n"]
[0.2, "m", "a marker"]
[0.3, "r", "120x40"]

[0.4, "o", "café \u001b[31mred"]
"#;

    fn cast() -> Cast {
        Cast::read(CAST.as_bytes()).unwrap()
    }

    #[test]
    fn a_recording_is_a_header_and_events() {
        let cast = cast();
        assert_eq!((cast.cols, cast.rows, cast.title.as_str()), (90, 30, "demo"));
        assert_eq!(
            cast.events,
            [
                (0.1, Event::Output(b"hello\r\n".to_vec())),
                (0.3, Event::Resize(120, 40)),
                (0.4, Event::Output("caf\u{e9} \x1b[31mred".as_bytes().to_vec())),
            ]
        );
        assert_eq!(cast.duration(), 0.4);
    }

    #[test]
    fn what_is_not_a_recording_is_refused_with_a_reason() {
        assert!(Cast::read(&b""[..]).unwrap_err().contains("empty"));
        assert!(Cast::read(&b"hello"[..]).unwrap_err().contains("header"));
        assert!(Cast::read(&br#"{"version": 1, "width": 80, "height": 24}"#[..]).unwrap_err().contains("v2"));
        assert!(Cast::read(&br#"{"version": 2}"#[..]).unwrap_err().contains("width"));
        let broken = "{\"version\": 2, \"width\": 80, \"height\": 24}\n[0.1, \"o\"]\n";
        assert!(Cast::read(broken.as_bytes()).unwrap_err().contains("line 2"));
        let garbage = "{\"version\": 2, \"width\": 80, \"height\": 24}\nnonsense\n[0.1, \"o\", \"x\"]\n";
        assert!(Cast::read(garbage.as_bytes()).unwrap_err().contains("line 2"));
    }

    #[test]
    fn a_recording_cut_off_in_its_last_line_plays_up_to_there() {
        let cut = format!("{CAST}[0.5, \"o\", \"unfini");
        assert_eq!(Cast::read(cut.as_bytes()).unwrap(), cast());
    }

    #[test]
    fn gzipped_recordings_open_too_even_in_several_parts() {
        let dir = std::env::temp_dir().join(format!("rosh-play-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let plain = dir.join("a.cast");
        std::fs::write(&plain, CAST).unwrap();
        assert_eq!(Cast::open(&plain).unwrap(), cast());

        // Two gzip members, as wash writes when a recording is resumed.
        let (first, second) = CAST.split_at(CAST.find("[0.3").unwrap());
        let mut bytes = Vec::new();
        for part in [first, second] {
            let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(part.as_bytes()).unwrap();
            bytes.extend(encoder.finish().unwrap());
        }
        let zipped = dir.join("a.cast.gz");
        std::fs::write(&zipped, bytes).unwrap();
        assert_eq!(Cast::open(&zipped).unwrap(), cast());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(Cast::open(&plain).is_err());
    }

    #[test]
    fn long_pauses_are_cut_and_speed_shortens_them() {
        assert_eq!(pause(1.0, 1.5, 1.0), Duration::from_millis(500));
        assert_eq!(pause(1.0, 61.0, 1.0), Duration::from_secs_f64(IDLE_LIMIT));
        assert_eq!(pause(1.0, 1.5, 2.0), Duration::from_millis(250));
        assert_eq!(pause(2.0, 1.0, 1.0), Duration::ZERO);
    }

    /// Plays a recording in a thread and collects what it emits.
    fn run(cast: Cast) -> (Sender<Control>, Receiver<String>) {
        let (controls, inbox) = channel();
        let (seen, log) = channel();
        std::thread::spawn(move || {
            play(&cast, &inbox, |change| {
                let line = match change {
                    Change::Output(bytes) => format!("out {:?}", String::from_utf8_lossy(&bytes)),
                    Change::Resize(cols, rows) => format!("size {cols}x{rows}"),
                    Change::Status(s) => format!("status paused={} ended={} speed={}", s.paused, s.ended, s.speed),
                };
                seen.send(line).is_ok()
            })
        });
        (controls, log)
    }

    fn next(log: &Receiver<String>) -> String {
        log.recv_timeout(Duration::from_secs(5)).expect("the player went quiet")
    }

    #[test]
    fn a_recording_plays_in_order_and_says_when_it_ends() {
        let (_controls, log) = run(cast());
        let started = Instant::now();
        assert_eq!(next(&log), "size 90x30");
        assert_eq!(next(&log), "out \"hello\\r\\n\"");
        assert_eq!(next(&log), "size 120x40");
        assert!(next(&log).starts_with("out \"caf"));
        assert_eq!(next(&log), "status paused=false ended=true speed=1");
        // 0.1 s to the second event and 0.1 s to the third, about.
        let took = started.elapsed();
        assert!(took > Duration::from_millis(150) && took < Duration::from_secs(3), "{took:?}");
    }

    #[test]
    fn pause_holds_the_recording_and_restart_plays_it_again() {
        let mut slow = cast();
        slow.events[1].0 = 0.6; // half a second before the resize
        slow.events[2].0 = 0.7;
        let (controls, log) = run(slow);
        assert_eq!(next(&log), "size 90x30");
        assert_eq!(next(&log), "out \"hello\\r\\n\"");

        controls.send(Control::Toggle).unwrap();
        assert_eq!(next(&log), "status paused=true ended=false speed=1");
        assert!(log.recv_timeout(Duration::from_millis(800)).is_err(), "nothing plays while paused");

        controls.send(Control::Faster).unwrap();
        assert_eq!(next(&log), "status paused=true ended=false speed=2");
        controls.send(Control::Toggle).unwrap();
        assert_eq!(next(&log), "status paused=false ended=false speed=2");
        assert_eq!(next(&log), "size 120x40");
        assert!(next(&log).starts_with("out \"caf"));
        assert_eq!(next(&log), "status paused=false ended=true speed=2");

        controls.send(Control::Restart).unwrap();
        assert_eq!(next(&log), format!("out {:?}", String::from_utf8_lossy(RESET)));
        assert_eq!(next(&log), "size 90x30");
        assert_eq!(next(&log), "status paused=false ended=false speed=2");
        assert_eq!(next(&log), "out \"hello\\r\\n\"");
    }

    #[test]
    fn the_player_stops_when_its_handle_is_dropped() {
        let (controls, log) = run(cast());
        assert_eq!(next(&log), "size 90x30");
        drop(controls);
        // The thread ends and drops its side: the log closes.
        while log.recv_timeout(Duration::from_secs(5)).is_ok() {}
        assert!(matches!(log.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
    }

    #[test]
    fn output_reads_in_pieces_and_ends_with_the_player() {
        let (sender, receiver) = channel();
        sender.send(b"hello".to_vec()).unwrap();
        drop(sender);
        let mut output = Output(receiver, Vec::new());
        let mut buffer = [0u8; 3];
        assert_eq!(output.read(&mut buffer).unwrap(), 3);
        assert_eq!(&buffer, b"hel");
        assert_eq!(output.read(&mut buffer).unwrap(), 2);
        assert_eq!(output.read(&mut buffer).unwrap(), 0);
    }

    #[test]
    fn clocks() {
        assert_eq!(clock(0.4), "0:00");
        assert_eq!(clock(75.9), "1:15");
    }
}
