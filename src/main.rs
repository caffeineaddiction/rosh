//! rosh: a terminal for Windows, macOS and Linux, built on GPUI.
//!
//! Usage: `rosh [--record[=FILE]] [PROGRAM [ARGS...]]`. Without a program
//! it starts the shell of `settings.json`, or the platform's default shell
//! (see `default_shell`). `rosh --play FILE.cast` (or just `rosh FILE.cast`)
//! plays a recording instead.
//!
//! The window has tabs: each runs a program of its own, or plays a
//! recording.
//!
//! `--record` writes the session to an asciicast v2 file (see `record`).
//! Without a file name it goes to the recordings directory.
//! `ROSH_RECORD=1` or `ROSH_RECORD=FILE` does the same. A recording can
//! also be started and stopped from the File menu.
//!
//! With `"agent": true` in the settings rosh is an ssh agent for the
//! programs in its tabs (see `agent`).
//!
//! Settings are in `settings.json` (see `settings`); File > Settings opens
//! it. The command line and the `ROSH_*` environment variables win over it.

// Release builds on Windows have no console window of their own.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use gpui::{
    AppContext, Context, Edges, Entity, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    ParentElement, PathPromptOptions, PromptLevel, Render, Styled, Window, div, px, rgb,
};
use gpui_terminal::{SizeLock, TerminalConfig, TerminalView};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

mod agent;
#[cfg(windows)]
mod conpty;
#[cfg(target_os = "macos")]
mod enclave;
mod menu;
#[cfg(feature = "yubikey")]
mod piv;
mod play;
mod record;
mod settings;

use menu::Command;
use settings::Settings;

/// The master side of the PTY. It is taken (and so closed) when the child
/// exits; see `spawn_shell`.
type Master = Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>;

/// Shown in the window's title while a recording runs.
const RECORDING_MARK: &str = "\u{25cf} rec \u{2014} ";

/// A tab's label is cut to this many characters.
const LABEL_LENGTH: usize = 24;

/// One tab: a terminal and what runs in it.
struct Tab {
    id: u64,
    terminal: Entity<TerminalView>,
    /// The recording of this tab, if one is running.
    recorder: record::Slot,
    /// The title the program gave the terminal.
    title: Rc<RefCell<String>>,
    /// What runs in the tab, as the title of a recording of it.
    program: String,
    kind: Kind,
}

enum Kind {
    /// A program in a PTY. The killer ends it when the tab is closed.
    Shell { killer: Box<dyn ChildKiller + Send + Sync> },
    /// A recording that is played (see `play`).
    Playback { player: play::Player, name: String },
}

impl Tab {
    fn recording(&self) -> bool {
        self.recorder.lock().unwrap().is_some()
    }

    /// The text on the tab.
    fn label(&self) -> String {
        let text = match &self.kind {
            Kind::Shell { .. } => {
                let title = self.title.borrow();
                // A path is recognised by its end: show that.
                let short = title.rsplit(['\\', '/']).next().unwrap_or(&title);
                if short.is_empty() { self.program.clone() } else { short.to_string() }
            }
            Kind::Playback { player, name } => {
                let status = player.status();
                let state = if status.ended { '\u{25a0}' } else if status.paused { '\u{2016}' } else { '\u{25b6}' };
                let speed = if status.speed == 1.0 { String::new() } else { format!(" {}x", status.speed) };
                format!("{state} {name}{speed}")
            }
        };
        let mark = if self.recording() { "\u{25cf} " } else { "" };
        let cut: String = text.chars().take(LABEL_LENGTH).collect();
        let more = if text.chars().count() > LABEL_LENGTH { "\u{2026}" } else { "" };
        format!("{mark}{cut}{more}")
    }

    /// The window's title while this tab is in front.
    fn window_title(&self) -> String {
        let title = match &self.kind {
            // A program that has not named the window is named by its
            // command line.
            Kind::Shell { .. } if self.title.borrow().is_empty() => self.program.clone(),
            Kind::Shell { .. } => self.title.borrow().clone(),
            Kind::Playback { player, name } => {
                let status = player.status();
                format!("{name} \u{2014} playback, {} (Space, +, -, R, Q)", play::clock(status.duration))
            }
        };
        format!("{}{title}", if self.recording() { RECORDING_MARK } else { "" })
    }
}

/// What other threads tell the window.
enum Wake {
    /// The program of this tab has ended.
    Exited(u64),
    /// Something that the bar shows has changed.
    Refresh,
}

/// A passphrase or PIN the agent waits for, and what was typed of it.
struct SecretPrompt {
    title: String,
    detail: String,
    typed: agent::Secret,
    reply: flume::Sender<Option<agent::Secret>>,
}

/// What Keys > ... says when there is no agent.
const AGENT_OFF: &str = "The agent is off. Keys > ssh Agent switches it on.";

/// Where a recording's player sends what it plays: to the tab's terminal.
struct TabScreen {
    output: std::sync::mpsc::Sender<Vec<u8>>,
    size: SizeLock,
    wake: flume::Sender<Wake>,
}

impl play::Screen for TabScreen {
    fn output(&mut self, bytes: Vec<u8>) -> bool {
        self.output.send(bytes).is_ok()
    }
    fn resize(&mut self, cols: usize, rows: usize) {
        *self.size.lock() = Some((cols, rows));
        let _ = self.wake.send(Wake::Refresh);
    }
    fn status(&mut self, _status: play::Status) {
        let _ = self.wake.send(Wake::Refresh);
    }
}

/// The window: a bar with the menus (except on macOS, which shows them at
/// the top of the screen) and the tabs, above the terminal of the tab that
/// is in front.
struct Rosh {
    tabs: Vec<Tab>,
    /// Index of the tab in front.
    active: usize,
    next_id: u64,
    /// The settings as they are for this session: the View menu changes them.
    settings: Settings,
    /// The font size of `settings.json`, for View > Actual Size.
    font_size: f64,
    recordings_dir: PathBuf,
    wake: flume::Sender<Wake>,
    /// Which menu is open in the bar.
    open_menu: Option<usize>,
    /// The title the window has now.
    shown_title: String,
    /// Give the keyboard to the tab in front at the next draw.
    focus_terminal: bool,
    /// Things to tell the user at the next draw (a title and the details).
    messages: Vec<(String, String)>,
    /// Messages with buttons that do something (a title, the details and
    /// the buttons).
    offers: Vec<(String, String, Vec<agent::Action>)>,
    /// The ssh agent, if the settings ask for one.
    agent: Option<agent::Agent>,
    /// What the agent asks the user for; the first is on the screen.
    prompts: std::collections::VecDeque<SecretPrompt>,
    /// A line the agent shows while it waits for the user.
    notice: Option<String>,
    /// Ask at the next draw whether the key of the Secure Enclave is to go.
    #[cfg(target_os = "macos")]
    confirm_delete: bool,
}

/// The configuration of a tab's terminal.
fn terminal_config(settings: &Settings, size_lock: Option<SizeLock>) -> TerminalConfig {
    let font_family = if settings.font_family.is_empty() { default_font() } else { &settings.font_family };
    TerminalConfig {
        font_family: font_family.into(),
        font_size: px(settings.font_size as f32),
        cols: settings.columns.into(),
        rows: settings.rows.into(),
        // Lines of history. They are kept compactly (roughly the text plus
        // 12 bytes a line), so this can be large.
        scrollback: settings.scrollback,
        line_height_multiplier: settings.line_height as f32,
        padding: Edges::all(px(settings.padding as f32)),
        // The colours were checked when the settings were read.
        colors: settings.colors.palette().unwrap_or_default(),
        effects: settings.effects,
        minimap: settings.minimap,
        copy_on_select: settings.copy_on_select,
        right_click_paste: settings.right_click_paste,
        ctrl_copy_paste: settings.ctrl_copy_paste,
        size_lock,
    }
}

impl Rosh {
    fn new(
        settings: Settings,
        recordings_dir: PathBuf,
        agent: Option<(agent::Agent, flume::Receiver<agent::Request>)>,
        cx: &mut Context<Self>,
    ) -> Self {
        // Threads (a program's exit, a player) reach the window through
        // this channel.
        let (wake, woken) = flume::unbounded();
        cx.spawn(async move |this, cx| {
            while let Ok(wake) = woken.recv_async().await {
                if this.update(cx, |rosh, cx| rosh.woken(wake, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        let agent = agent.map(|(agent, requests)| {
            Self::listen_to_agent(requests, cx);
            agent
        });
        // Dropping the agent removes its socket.
        cx.on_app_quit(|rosh, _| {
            rosh.agent.take();
            async {}
        })
        .detach();
        Self {
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            font_size: settings.font_size,
            settings,
            recordings_dir,
            wake,
            open_menu: None,
            shown_title: String::new(),
            focus_terminal: true,
            messages: Vec::new(),
            offers: Vec::new(),
            agent,
            prompts: Default::default(),
            notice: None,
            #[cfg(target_os = "macos")]
            confirm_delete: false,
        }
    }

    /// The agent's threads ask the user through this channel.
    fn listen_to_agent(requests: flume::Receiver<agent::Request>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Ok(request) = requests.recv_async().await {
                if this.update(cx, |rosh, cx| rosh.asked(request, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// The agent, if it is switched on.
    fn agent_on(&self) -> Option<&agent::Agent> {
        self.agent.as_ref().filter(|_| self.settings.agent)
    }

    /// Switches the agent, and whether it uses the YubiKey, for now and in
    /// `settings.json`. The agent is started if it never was.
    fn set_agent(&mut self, on: bool, yubikey: bool, cx: &mut Context<Self>) {
        if on && self.agent.is_none() {
            let options = agent::Options { keys: self.settings.agent_keys.clone(), yubikey };
            match agent::Agent::start(options) {
                Ok((agent, requests, problems)) => {
                    if !problems.is_empty() {
                        self.messages.push(("The agent does not have every key".into(), problems.join("\n")));
                    }
                    Self::listen_to_agent(requests, cx);
                    self.agent = Some(agent);
                }
                Err(error) => return self.messages.push(("The ssh agent was not started".into(), error)),
            }
        }
        let was_on = self.settings.agent;
        (self.settings.agent, self.settings.agent_yubikey) = (on, yubikey);
        if let Some(agent) = &self.agent {
            agent.set_on(on);
            agent.set_yubikey(yubikey);
        }
        self.menus_changed(cx);
        if let Err(error) = Settings::change_file(|settings| (settings.agent, settings.agent_yubikey) = (on, yubikey)) {
            self.messages.push(("settings.json was not changed".into(), format!("The change holds until rosh quits.\n{error}")));
        }
        self.notice = match (on, was_on) {
            // A program that runs has its environment already.
            (true, false) => Some("The agent is on in tabs opened from now on".into()),
            (false, true) => Some("The agent is off".into()),
            _ => None,
        };
    }

    /// Does what the agent asks of the window.
    fn asked(&mut self, request: agent::Request, cx: &mut Context<Self>) {
        match request {
            agent::Request::Secret { title, detail, reply } => {
                self.prompts.push_back(SecretPrompt { title, detail, typed: Default::default(), reply });
                // The ssh that waits may run in a tab that is not looked at.
                cx.activate(true);
            }
            agent::Request::Notice(notice) => self.notice = notice,
            agent::Request::Message { title, detail, actions } if actions.is_empty() => self.messages.push((title, detail)),
            agent::Request::Message { title, detail, actions } => self.offers.push((title, detail, actions)),
            agent::Request::Clipboard(text) => {
                self.notice = Some(format!("Copied {} public key(s)", text.lines().count()));
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            }
        }
        cx.notify();
    }

    /// The keys while the agent waits for a passphrase or PIN: they are
    /// typed into the prompt, and none reaches the program.
    fn prompt_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let Some(prompt) = self.prompts.front_mut() else {
            return;
        };
        let keystroke = &event.keystroke;
        let command = keystroke.modifiers.control || keystroke.modifiers.platform;
        match keystroke.key.as_str() {
            // Enter with nothing typed is a slip, not an answer.
            "enter" if prompt.typed.is_empty() => {}
            "enter" => {
                let prompt = self.prompts.pop_front().expect("there is one");
                let _ = prompt.reply.send(Some(prompt.typed));
            }
            "escape" => {
                let prompt = self.prompts.pop_front().expect("there is one");
                let _ = prompt.reply.send(None);
            }
            "backspace" => {
                prompt.typed.pop();
            }
            "v" if command => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    prompt.typed.push_str(text.trim_end_matches(['\r', '\n']));
                }
            }
            _ if command || keystroke.modifiers.alt => {}
            key => match &keystroke.key_char {
                Some(text) => prompt.typed.push_str(text),
                None if key == "space" => prompt.typed.push(' '),
                None if key.chars().count() == 1 => prompt.typed.push_str(key),
                None => {}
            },
        }
        cx.notify();
    }

    fn woken(&mut self, wake: Wake, cx: &mut Context<Self>) {
        match wake {
            Wake::Exited(id) => {
                if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
                    self.close_tab(index, cx);
                }
            }
            Wake::Refresh => cx.notify(),
        }
    }

    fn front(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    fn activate(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.tabs.len() {
            self.active = index;
            self.focus_terminal = true;
            cx.notify();
        }
    }

    /// Adds a tab and brings it to the front.
    fn add_tab(
        &mut self,
        reader: impl std::io::Read + Send + 'static,
        writer: impl std::io::Write + Send + 'static,
        config: TerminalConfig,
        on_resize: impl Fn(usize, usize, u16, u16) + Send + Sync + 'static,
        tab: impl FnOnce(Entity<TerminalView>, Rc<RefCell<String>>) -> Tab,
        cx: &mut Context<Self>,
    ) {
        let title = Rc::new(RefCell::new(String::new()));
        let title_for_terminal = title.clone();
        let terminal = cx.new(|cx| {
            TerminalView::new(writer, reader, config, cx).with_resize_callback(on_resize).with_title_callback(
                move |_window, _cx, new_title| *title_for_terminal.borrow_mut() = new_title.to_string(),
            )
        });
        // The bar shows the tab's title: draw it again when the terminal
        // has something new.
        cx.observe(&terminal, |_, _, cx| cx.notify()).detach();
        self.tabs.push(tab(terminal, title));
        self.activate(self.tabs.len() - 1, cx);
    }

    /// Opens a tab that runs `argv`, recording to `record_to` if given.
    fn open_shell(&mut self, argv: &[String], record_to: Option<PathBuf>, cx: &mut Context<Self>) -> Result<(), String> {
        let id = self.next_id;
        self.next_id += 1;
        let (cols, rows) = (self.settings.columns, self.settings.rows);
        let program = argv.join(" ");

        let recorder = record::Slot::default();
        if let Some(path) = record_to {
            let started = record::Recorder::create(&path, cols.into(), rows.into(), &program)
                .map_err(|err| format!("cannot record to {}: {err}", path.display()))?;
            *recorder.lock().unwrap() = Some(started);
        }

        let wake = self.wake.clone();
        let on_exit = move || {
            let _ = wake.send(Wake::Exited(id));
        };
        let socket = self.agent_on().map(|agent| agent.socket.as_str());
        let Shell { master, reader, writer, killer } =
            spawn_shell(argv, cols, rows, socket, on_exit).map_err(|err| format!("cannot start {}: {err}", argv[0]))?;
        let reader = record::Tee { inner: reader, recorder: recorder.clone() };

        let resize_recorder = recorder.clone();
        // The size in pixels is for programs that show pictures: they work
        // out the size of a cell from it.
        let on_resize = move |cols: usize, rows: usize, pixel_width: u16, pixel_height: u16| {
            if let Some(recorder) = resize_recorder.lock().unwrap().as_mut() {
                let _ = recorder.resize(cols, rows);
            }
            if let Some(master) = master.lock().unwrap().as_ref() {
                let _ = master.resize(PtySize { cols: cols as u16, rows: rows as u16, pixel_width, pixel_height });
            }
        };
        let config = terminal_config(&self.settings, None);
        self.add_tab(
            reader,
            writer,
            config,
            on_resize,
            |terminal, title| Tab { id, terminal, recorder, title, program, kind: Kind::Shell { killer } },
            cx,
        );
        Ok(())
    }

    /// Opens a tab with the default program of the settings.
    fn open_default_shell(&mut self, cx: &mut Context<Self>) {
        let argv = if self.settings.shell.is_empty() { default_shell() } else { self.settings.shell.clone() };
        let record_to = self.settings.record.then(|| record::new_file_in(&self.recordings_dir));
        if let Err(err) = self.open_shell(&argv, record_to, cx) {
            self.messages.push(("Cannot open a tab".into(), err));
            cx.notify();
        }
    }

    /// Opens a tab that plays the recording in `path`.
    fn open_recording(&mut self, path: &Path, cx: &mut Context<Self>) -> Result<(), String> {
        let cast = play::Cast::open(path).map_err(|err| format!("{}:\n{err}", path.display()))?;
        let id = self.next_id;
        self.next_id += 1;
        let name = path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned());

        // The terminal has the recording's size, not the window's.
        let size: SizeLock = Arc::new(parking_lot::Mutex::new(Some((cast.cols, cast.rows))));
        let (output, played) = std::sync::mpsc::channel();
        let screen = TabScreen { output, size: size.clone(), wake: self.wake.clone() };
        let config = terminal_config(&self.settings, Some(size));
        let player = play::Player::start(cast, screen);
        let program = format!("playback of {name}");
        self.add_tab(
            play::Output(played, Vec::new()),
            // Nothing reads what is typed into a recording.
            std::io::sink(),
            config,
            |_, _, _, _| {},
            |terminal, title| Tab {
                id,
                terminal,
                recorder: record::Slot::default(),
                title,
                program,
                kind: Kind::Playback { player, name },
            },
            cx,
        );
        Ok(())
    }

    /// Closes a tab and ends what runs in it. Closing the last tab quits.
    fn close_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        let mut tab = self.tabs.remove(index);
        if let Kind::Shell { killer } = &mut tab.kind {
            // It may have ended by itself already.
            let _ = killer.kill();
        }
        drop(tab);
        if self.tabs.is_empty() {
            cx.quit();
            return;
        }
        let front = if index < self.active { self.active - 1 } else { self.active.min(self.tabs.len() - 1) };
        self.activate(front, cx);
    }

    /// The menus as they are now: some entries say what is switched on.
    fn menus(&self) -> Vec<menu::Menu> {
        menu::menus(menu::State {
            recording: self.front().is_some_and(Tab::recording),
            minimap: self.settings.minimap,
            effects: self.settings.effects,
            agent: self.settings.agent,
            yubikey: self.settings.agent_yubikey,
        })
    }

    /// Does what a menu entry stands for.
    fn run(&mut self, command: Command, cx: &mut Context<Self>) {
        let tabs = self.tabs.len().max(1);
        match command {
            Command::NewTab => self.open_default_shell(cx),
            Command::CloseTab => self.close_tab(self.active, cx),
            Command::NextTab => self.activate((self.active + 1) % tabs, cx),
            Command::PreviousTab => self.activate((self.active + tabs - 1) % tabs, cx),
            Command::OpenRecording => self.choose_recording(cx),
            Command::ToggleRecording => self.toggle_recording(cx),
            Command::OpenRecordings => {
                let _ = std::fs::create_dir_all(&self.recordings_dir);
                cx.open_with_system(&self.recordings_dir);
            }
            Command::OpenSettings => match Settings::ensure_file() {
                Ok(path) => cx.open_with_system(&path),
                Err(err) => self.messages.push(("Cannot open settings.json".into(), err.to_string())),
            },
            Command::Quit => cx.quit(),
            Command::Copy => {
                if let Some(tab) = self.front() {
                    tab.terminal.update(cx, |terminal, cx| terminal.copy_selection(cx));
                }
            }
            Command::Paste => {
                if let Some(tab) = self.front() {
                    tab.terminal.update(cx, |terminal, cx| terminal.paste(cx));
                }
            }
            Command::ToggleMinimap => self.configure(cx, |settings| settings.minimap = !settings.minimap),
            Command::ToggleEffects => self.configure(cx, |settings| settings.effects = !settings.effects),
            Command::ZoomIn => self.configure(cx, |settings| settings.font_size = (settings.font_size + 1.0).min(96.0)),
            Command::ZoomOut => self.configure(cx, |settings| settings.font_size = (settings.font_size - 1.0).max(6.0)),
            Command::ZoomReset => {
                let size = self.font_size;
                self.configure(cx, |settings| settings.font_size = size)
            }
            Command::ToggleAgent => self.set_agent(!self.settings.agent, self.settings.agent_yubikey, cx),
            // The YubiKey is of use only with the agent: asking for it
            // switches the agent on too.
            Command::ToggleYubikey => {
                let yubikey = !(self.settings.agent && self.settings.agent_yubikey);
                self.set_agent(self.settings.agent || yubikey, yubikey, cx)
            }
            Command::UnlockKeys | Command::LockKeys | Command::CopyPublicKeys | Command::RememberPassphrases => {
                // Not `agent_on`: the entries below change other fields.
                match self.agent.as_ref().filter(|_| self.settings.agent) {
                    Some(agent) => match command {
                        Command::UnlockKeys => agent.unlock(),
                        Command::LockKeys => {
                            agent.lock();
                            self.notice = Some("The keys are locked".into());
                        }
                        Command::CopyPublicKeys => agent.copy_public_keys(),
                        _ => agent.remember_passphrases(),
                    },
                    None => self.messages.push(("No agent".into(), AGENT_OFF.into())),
                }
            }
            Command::CreateEnclaveKey | Command::DeleteEnclaveKey | Command::ForgetPassphrases => self.enclave(command, cx),
        }
        // The keyboard belongs to the terminal again.
        self.focus_terminal = true;
        self.menus_changed(cx);
        cx.notify();
    }

    /// The entries of the Keys menu that are about the Secure Enclave.
    #[cfg(target_os = "macos")]
    fn enclave(&mut self, command: Command, cx: &mut Context<Self>) {
        match command {
            Command::CreateEnclaveKey => match enclave::create() {
                Ok(line) => {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(format!("{line}\n")));
                    let mut detail = format!(
                        "Its public half is on the clipboard, for the authorized_keys of a server:\n\n{line}\n\n\
                         The key cannot leave this Mac. Each use asks for Touch ID or your password."
                    );
                    if self.agent_on().is_none() {
                        detail = format!("{detail}\n\n{AGENT_OFF}");
                    }
                    // The guide says what ssh needs to be told of the key.
                    let actions = vec![
                        agent::Action { label: "Copy Public Key".into(), does: agent::Does::Copy(format!("{line}\n")) },
                        agent::guide("ssh-config.md"),
                    ];
                    self.offers.push(("A key was made in the Secure Enclave".into(), detail, actions));
                }
                Err(err) => self.messages.push(("No key was made".into(), err)),
            },
            Command::DeleteEnclaveKey if enclave::exists() => self.confirm_delete = true,
            Command::DeleteEnclaveKey => self.messages.push(("Nothing to delete".into(), "There is no key in the Secure Enclave.".into())),
            _ => {
                let detail = format!("{} stored passphrase(s) removed.", enclave::forget_passphrases());
                self.messages.push(("Passphrases".into(), detail));
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn enclave(&mut self, _command: Command, _cx: &mut Context<Self>) {}

    /// Changes the settings for this session, in every tab. Nothing is
    /// written to `settings.json`.
    fn configure(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Settings)) {
        change(&mut self.settings);
        for tab in &self.tabs {
            let size_lock = tab.terminal.read(cx).config().size_lock.clone();
            let config = terminal_config(&self.settings, size_lock);
            tab.terminal.update(cx, |terminal, cx| terminal.update_config(config, cx));
        }
    }

    /// Starts a recording of the tab in front, or stops the one that runs.
    fn toggle_recording(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.front() else {
            return;
        };
        let stopped = tab.recorder.lock().unwrap().take();
        if stopped.is_some() {
            // Dropping the recorder writes the rest of its file.
            return;
        }
        let path = record::new_file_in(&self.recordings_dir);
        let (cols, rows) = tab.terminal.read(cx).grid_size();
        match record::Recorder::create(&path, cols, rows, &tab.program) {
            Ok(mut recorder) => {
                // The size is known, so the header can be written now; then
                // the screen as it is, so that playback does not begin on an
                // empty one.
                let snapshot = tab.terminal.read(cx).screen_snapshot();
                let _ = recorder.resize(cols, rows);
                let _ = recorder.output(snapshot.as_bytes());
                *tab.recorder.lock().unwrap() = Some(recorder);
            }
            Err(err) => {
                let detail = format!("{}:\n{err}", path.display());
                self.messages.push(("Cannot start a recording".into(), detail));
            }
        }
    }

    /// Asks for a recording and plays it in a new tab.
    fn choose_recording(&mut self, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Play".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            let _ = this.update(cx, |rosh, cx| {
                for path in paths {
                    if let Err(err) = rosh.open_recording(&path, cx) {
                        rosh.messages.push(("Cannot play the recording".into(), err));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Keys that are the window's and not the program's: tabs, and the
    /// controls of a recording that is played.
    fn on_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.prompts.is_empty() {
            self.prompt_key(event, cx);
            cx.stop_propagation();
            return;
        }
        // A line of the agent stays until the next key.
        if self.notice.take().is_some() {
            cx.notify();
        }
        let modifiers = event.keystroke.modifiers;
        let key = event.keystroke.key.to_ascii_lowercase();
        let command = match (modifiers.control, modifiers.shift, key.as_str()) {
            _ if modifiers.alt || modifiers.platform => None,
            (true, true, "t") => Some(Command::NewTab),
            (true, true, "w") => Some(Command::CloseTab),
            (true, true, "o") => Some(Command::OpenRecording),
            (true, false, "tab") => Some(Command::NextTab),
            (true, true, "tab") => Some(Command::PreviousTab),
            _ => None,
        };
        if let Some(command) = command {
            self.run(command, cx);
            cx.stop_propagation();
            return;
        }

        let plain = !modifiers.control && !modifiers.alt && !modifiers.platform;
        if let Some(Tab { kind: Kind::Playback { player, .. }, .. }) = self.front()
            && plain
        {
            let control = match key.as_str() {
                "space" => Some(play::Control::Toggle),
                "+" | "=" => Some(play::Control::Faster),
                "-" => Some(play::Control::Slower),
                "r" => Some(play::Control::Restart),
                _ => None,
            };
            if let Some(control) = control {
                player.control(control);
                cx.stop_propagation();
            } else if key == "q" || key == "escape" {
                self.close_tab(self.active, cx);
                cx.stop_propagation();
            }
        }
    }

    /// macOS shows the menus itself and has to be given them again when an
    /// entry's text changes.
    fn menus_changed(&self, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        cx.set_menus(menu::native(&self.menus()));
        #[cfg(not(target_os = "macos"))]
        let _ = cx;
    }
}

impl Render for Rosh {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // What could not be done where it came up, for want of the window.
        for (message, detail) in std::mem::take(&mut self.messages) {
            // The answer is not needed: there is only OK.
            let detail = wrapped(&detail);
            let _ = window.prompt(PromptLevel::Warning, &message, Some(&detail), &["OK"], cx);
        }
        for (title, detail, actions) in std::mem::take(&mut self.offers) {
            let mut buttons: Vec<&str> = actions.iter().map(|action| action.label.as_str()).collect();
            buttons.push("Close");
            let answer = window.prompt(PromptLevel::Info, &title, Some(&wrapped(&detail)), &buttons, cx);
            cx.spawn(async move |this, cx| {
                let Some(action) = answer.await.ok().and_then(|chosen| actions.get(chosen).cloned()) else {
                    return;
                };
                let _ = this.update(cx, |rosh, cx| {
                    match action.does {
                        agent::Does::Copy(text) => {
                            rosh.notice = Some(format!("Copied: {text}"));
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                        }
                        agent::Does::Open(address) => cx.open_url(&address),
                    }
                    // The message comes back: there may be more than one
                    // thing to take from it. Close ends it.
                    rosh.offers.push((title, detail, actions));
                    cx.notify();
                });
            })
            .detach();
        }
        #[cfg(target_os = "macos")]
        if std::mem::take(&mut self.confirm_delete) {
            let detail = "It cannot be made again: servers that have its public half will not let you in with it any more.";
            let answer = window.prompt(PromptLevel::Critical, "Delete the key in the Secure Enclave?", Some(detail), &["Delete", "Cancel"], cx);
            cx.spawn(async move |this, cx| {
                if answer.await != Ok(0) {
                    return;
                }
                let _ = this.update(cx, |rosh, cx| {
                    if let Err(err) = enclave::delete() {
                        rosh.messages.push(("The key was not deleted".into(), err));
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        let title = self.front().map(Tab::window_title).filter(|title| !title.is_empty());
        let title = title.unwrap_or_else(|| "rosh".to_string());
        if title != self.shown_title {
            window.set_window_title(&title);
            self.shown_title = title;
        }
        if std::mem::take(&mut self.focus_terminal)
            && let Some(tab) = self.front()
        {
            tab.terminal.read(cx).focus_handle().focus(window);
        }

        let draw_menus = !cfg!(target_os = "macos");
        let menus = self.menus();
        let mut bar = div()
            .flex()
            .flex_none()
            .h(px(menu::BAR_HEIGHT))
            .bg(rgb(menu::BAR_COLOR))
            .text_color(rgb(menu::TEXT_COLOR))
            .text_size(px(13.0));
        if draw_menus {
            for (index, entry) in menus.iter().enumerate() {
                let open = self.open_menu == Some(index);
                bar = bar.child(
                    div()
                        .w(px(menu::TITLE_WIDTH))
                        .h_full()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .highlighted(open)
                        .hover(|style| style.bg(rgb(menu::HOVER_COLOR)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.open_menu = if this.open_menu == Some(index) { None } else { Some(index) };
                                cx.notify();
                            }),
                        )
                        .child(entry.title),
                );
            }
            bar = bar.child(div().w(px(1.0)).h_full().flex_none().bg(rgb(menu::BORDER_COLOR)));
        }

        // The tabs, and a button for one more.
        for (index, tab) in self.tabs.iter().enumerate() {
            let id = tab.id;
            let front = index == self.active;
            let close = div()
                .px(px(5.0))
                .rounded(px(3.0))
                .text_color(rgb(menu::DIM_TEXT_COLOR))
                .hover(|style| style.bg(rgb(menu::BORDER_COLOR)).text_color(rgb(menu::TEXT_COLOR)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        if let Some(index) = this.tabs.iter().position(|tab| tab.id == id) {
                            this.close_tab(index, cx);
                        }
                        cx.stop_propagation();
                    }),
                )
                .child("\u{00d7}");
            bar = bar.child(
                div()
                    .h_full()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.0))
                    .pl(px(12.0))
                    .pr(px(6.0))
                    .border_r_1()
                    .border_color(rgb(menu::BORDER_COLOR))
                    .text_color(rgb(if front { menu::TEXT_COLOR } else { menu::DIM_TEXT_COLOR }))
                    .highlighted(front)
                    .hover(|style| style.bg(rgb(menu::HOVER_COLOR)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(index) = this.tabs.iter().position(|tab| tab.id == id) {
                                this.activate(index, cx);
                            }
                        }),
                    )
                    .child(tab.label())
                    .child(close),
            );
        }
        bar = bar.child(
            div()
                .h_full()
                .px(px(12.0))
                .flex()
                .flex_none()
                .items_center()
                .hover(|style| style.bg(rgb(menu::HOVER_COLOR)))
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.run(Command::NewTab, cx)))
                .child("+"),
        );

        let mut terminal = div().flex_1().min_h_0();
        if let Some(tab) = self.front() {
            terminal = terminal.child(tab.terminal.clone());
        }
        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            .capture_key_down(cx.listener(Self::on_key))
            .child(bar)
            .child(terminal);

        if let Some(index) = self.open_menu.filter(|index| draw_menus && *index < menus.len()) {
            let mut list = div()
                .absolute()
                .top(px(menu::BAR_HEIGHT))
                .left(px(menu::TITLE_WIDTH * index as f32))
                .min_w(px(220.0))
                .py(px(4.0))
                .bg(rgb(menu::LIST_COLOR))
                .border_1()
                .border_color(rgb(menu::BORDER_COLOR))
                .rounded(px(4.0))
                .text_color(rgb(menu::TEXT_COLOR))
                .text_size(px(13.0));
            for item in &menus[index].items {
                list = list.child(match item {
                    menu::Item::Separator => div().h(px(1.0)).my(px(4.0)).bg(rgb(menu::BORDER_COLOR)),
                    menu::Item::Entry { label, command } => {
                        let command = *command;
                        div()
                            .px(px(14.0))
                            .py(px(4.0))
                            .hover(|style| style.bg(rgb(menu::HOVER_COLOR)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    this.open_menu = None;
                                    this.run(command, cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child(label.clone())
                    }
                });
            }
            // A layer over the whole window while a menu is open: a click
            // anywhere else closes the menu and goes nowhere.
            root = root.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.open_menu = None;
                            cx.notify();
                        }),
                    )
                    .child(list),
            );
        }

        if let Some(notice) = &self.notice {
            root = root.child(
                div()
                    .absolute()
                    .bottom(px(12.0))
                    .right(px(12.0))
                    .px(px(12.0))
                    .py(px(6.0))
                    .bg(rgb(menu::LIST_COLOR))
                    .border_1()
                    .border_color(rgb(menu::BORDER_COLOR))
                    .rounded(px(4.0))
                    .text_color(rgb(menu::TEXT_COLOR))
                    .text_size(px(13.0))
                    .child(notice.clone()),
            );
        }

        // The agent's question, over everything else. Only the number of
        // characters typed is shown.
        if let Some(prompt) = self.prompts.front() {
            let typed = "\u{2022}".repeat(prompt.typed.chars().count());
            let field = div()
                .h(px(28.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .bg(rgb(menu::BAR_COLOR))
                .border_1()
                .border_color(rgb(menu::BORDER_COLOR))
                .rounded(px(3.0))
                .child(format!("{typed}\u{2502}"));
            let panel = div()
                .w(px(440.0))
                .p(px(16.0))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .bg(rgb(menu::LIST_COLOR))
                .border_1()
                .border_color(rgb(menu::BORDER_COLOR))
                .rounded(px(6.0))
                .text_color(rgb(menu::TEXT_COLOR))
                .text_size(px(13.0))
                .child(prompt.title.clone())
                .child(div().text_color(rgb(menu::DIM_TEXT_COLOR)).child(prompt.detail.clone()))
                .child(field)
                .child(div().text_color(rgb(menu::DIM_TEXT_COLOR)).child("Enter: OK    Esc: Cancel"));
            root = root.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .occlude()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(gpui::rgba(0x00000080))
                    .child(panel),
            );
        }
        root
    }
}

/// A message's details for the dialog. Windows and macOS show them in a
/// dialog of their own, which breaks the lines. Elsewhere GPUI draws a
/// narrow one that cuts a long line off: break the lines here.
fn wrapped(detail: &str) -> String {
    const WIDTH: usize = 38;
    if cfg!(any(windows, target_os = "macos")) {
        return detail.to_string();
    }
    let mut lines = Vec::new();
    for paragraph in detail.lines() {
        let mut line = String::new();
        for word in paragraph.split(' ') {
            if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > WIDTH {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        lines.push(line);
    }
    lines.join("\n")
}

/// Marks the title of the open menu and the tab in front.
trait Highlighted: Styled + Sized {
    fn highlighted(self, on: bool) -> Self {
        if on { self.bg(rgb(menu::HOVER_COLOR)) } else { self }
    }
}
impl Highlighted for gpui::Div {}

/// Finds `name` in the directories of `PATH`.
#[cfg(windows)]
fn on_path(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(name).is_file()))
        .unwrap_or(false)
}

/// The program and arguments to run when neither the command line nor the
/// settings name one.
///
/// * Windows: PowerShell 7 (`pwsh.exe`) if installed, else Windows PowerShell.
/// * macOS: `$SHELL` as a login shell, as Terminal.app does, so that the
///   user's profile sets up `PATH`.
/// * Other Unix: `$SHELL`.
#[cfg(windows)]
fn default_shell() -> Vec<String> {
    let shell = if on_path("pwsh.exe") { "pwsh.exe" } else { "powershell.exe" };
    vec![shell.into(), "-NoLogo".into()]
}

#[cfg(not(windows))]
fn default_shell() -> Vec<String> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    if cfg!(target_os = "macos") {
        vec![shell, "-l".into()]
    } else {
        vec![shell]
    }
}

pub(crate) fn home_dir() -> Option<std::ffi::OsString> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
}

fn default_font() -> &'static str {
    if cfg!(windows) {
        "Consolas"
    } else if cfg!(target_os = "macos") {
        "Menlo"
    } else {
        "DejaVu Sans Mono"
    }
}

struct Shell {
    master: Master,
    reader: Box<dyn std::io::Read + Send>,
    writer: Box<dyn std::io::Write + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

/// Starts `argv` in a new PTY (ConPTY on Windows) of the given size.
/// `agent_socket` is where the program finds rosh's ssh agent, if it runs.
/// `on_exit` is called, in a thread of its own, when the program has ended.
fn spawn_shell(
    argv: &[String],
    cols: u16,
    rows: u16,
    agent_socket: Option<&str>,
    on_exit: impl FnOnce() + Send + 'static,
) -> anyhow::Result<Shell> {
    let pair = native_pty_system().openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })?;

    let mut cmd = CommandBuilder::new(&argv[0]);
    cmd.args(&argv[1..]);
    if let Some(home) = home_dir() {
        cmd.cwd(home);
    }
    if cfg!(not(windows)) {
        cmd.env("TERM", "xterm-256color");
    }
    cmd.env("COLORTERM", "truecolor");
    cmd.env("TERM_PROGRAM", "rosh");
    if let Some(socket) = agent_socket {
        cmd.env("SSH_AUTH_SOCK", socket);
    }

    let mut child = pair.slave.spawn_command(cmd)?;
    let killer = child.clone_killer();
    drop(pair.slave);

    let writer = pair.master.take_writer()?;
    let reader = pair.master.try_clone_reader()?;
    let master: Master = Arc::new(Mutex::new(Some(pair.master)));

    // Wait for the program in a thread. When it has ended, close the PTY
    // (by dropping the master): a ConPTY keeps its output pipe open until
    // then, and the reader would never see the end. Then tell the window.
    let master_for_wait = master.clone();
    std::thread::spawn(move || {
        let _ = child.wait();
        master_for_wait.lock().unwrap().take();
        on_exit();
    });

    Ok(Shell { master, reader, writer, killer })
}

/// What `--record`, `--record=FILE` and `ROSH_RECORD` ask for.
enum RecordTo {
    /// A new file in the recordings directory.
    NewFile,
    File(PathBuf),
}

/// Takes `--record` or `--record=FILE` off the front of the arguments and
/// returns what to record to, if anything. `ROSH_RECORD` (`1` or a file
/// name) asks for a recording too; the argument wins.
fn recording_request(argv: &mut Vec<String>) -> Option<RecordTo> {
    let from_env = match std::env::var("ROSH_RECORD") {
        Ok(value) if value == "1" => Some(RecordTo::NewFile),
        Ok(value) if !value.is_empty() && value != "0" => Some(RecordTo::File(PathBuf::from(value))),
        _ => None,
    };
    match argv.first().map(String::as_str) {
        Some("--record") => {
            argv.remove(0);
            Some(RecordTo::NewFile)
        }
        Some(arg) if arg.starts_with("--record=") => {
            let path = PathBuf::from(&arg["--record=".len()..]);
            argv.remove(0);
            Some(RecordTo::File(path))
        }
        _ => from_env,
    }
}

/// The recording to play, if the arguments ask for one: `--play FILE`, or
/// a single argument that is a `.cast` or `.cast.gz` file (which is what a
/// file manager passes when rosh is chosen to open one).
fn playback_request(argv: &[String]) -> Option<PathBuf> {
    match argv {
        [flag, file] if flag == "--play" => Some(PathBuf::from(file)),
        [file] if file.ends_with(".cast") || file.ends_with(".cast.gz") => Some(PathBuf::from(file)),
        _ => None,
    }
}

fn main() -> anyhow::Result<()> {
    let (mut settings, settings_error) = Settings::load();
    // What went wrong before there was a window to say it in.
    let mut startup_messages: Vec<(String, String)> = Vec::new();
    if let Some(error) = settings_error {
        startup_messages.push(("settings.json was not used".into(), error));
    }
    #[cfg(windows)]
    if let Err(error) = conpty::install() {
        let message = "Using the console host of Windows";
        startup_messages.push((message.into(), format!("The one rosh carries could not be set up.\n{error}")));
    }
    // The environment wins over the file.
    if let Ok(value) = std::env::var("ROSH_FX") {
        settings.effects = value != "0";
    }
    if let Some(lines) = std::env::var("ROSH_SCROLLBACK").ok().and_then(|lines| lines.parse().ok()) {
        settings.scrollback = lines;
    }

    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    let play = playback_request(&argv);
    let record_to = recording_request(&mut argv).or(settings.record.then_some(RecordTo::NewFile));
    if argv.is_empty() {
        argv = settings.shell.clone();
    }
    if argv.is_empty() {
        argv = default_shell();
    }
    let recordings_dir = if settings.recordings_dir.is_empty() {
        record::default_dir()
    } else {
        PathBuf::from(&settings.recordings_dir)
    };
    let record_to = record_to.map(|record_to| match record_to {
        RecordTo::NewFile => record::new_file_in(&recordings_dir),
        RecordTo::File(path) => path,
    });

    // The agent is there before the first tab, which is told of its socket.
    let mut agent = None;
    if settings.agent {
        let options = agent::Options { keys: settings.agent_keys.clone(), yubikey: settings.agent_yubikey };
        match agent::Agent::start(options) {
            Ok((started, requests, problems)) => {
                if !problems.is_empty() {
                    startup_messages.push(("The agent does not have every key".into(), problems.join("\n")));
                }
                agent = Some((started, requests));
            }
            Err(error) => startup_messages.push(("The ssh agent was not started".into(), error)),
        }
    }

    // What the first tab could not do. It stops rosh: a recording that was
    // asked for and is not made would otherwise be missed only afterwards.
    let failure: Arc<Mutex<Option<String>>> = Arc::default();
    let failed = failure.clone();

    gpui::Application::new().run(move |cx| {
        let options = gpui::WindowOptions {
            titlebar: Some(gpui::TitlebarOptions { title: Some("rosh".into()), ..Default::default() }),
            ..Default::default()
        };
        let window = cx
            .open_window(options, |_window, cx| {
                cx.new(|cx| {
                    let mut rosh = Rosh::new(settings, recordings_dir, agent, cx);
                    let first = match &play {
                        Some(path) => rosh.open_recording(path, cx),
                        None => rosh.open_shell(&argv, record_to, cx),
                    };
                    if let Err(err) = first {
                        *failed.lock().unwrap() = Some(err);
                        cx.quit();
                    }
                    rosh.messages.append(&mut startup_messages);
                    rosh
                })
            })
            .expect("cannot open a window");
        menu::install(cx, window);
        cx.activate(true);
    });

    match failure.lock().unwrap().take() {
        Some(err) => Err(anyhow::anyhow!(err)),
        None => Ok(()),
    }
}
