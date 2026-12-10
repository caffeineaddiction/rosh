//! The menus: File, Edit, View and Keys. `Rosh::on_key` has the keys for some of
//! the entries.
//!
//! macOS shows an application's menus at the top of the screen, so there
//! they are handed to the system (`native`, `install`). Windows and Linux
//! have no such place, and GPUI draws none, so `Rosh` draws a menu bar
//! itself from the same description.

use gpui::{App, WindowHandle};

/// What a menu entry does. `Rosh::run` carries it out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    NewTab,
    CloseTab,
    NextTab,
    PreviousTab,
    OpenRecording,
    ToggleRecording,
    OpenRecordings,
    OpenSettings,
    Quit,
    Copy,
    Paste,
    ToggleMinimap,
    ToggleEffects,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    ToggleAgent,
    ToggleYubikey,
    UnlockKeys,
    LockKeys,
    CopyPublicKeys,
    // The Secure Enclave: these are in the menu on a Mac only.
    CreateEnclaveKey,
    DeleteEnclaveKey,
    RememberPassphrases,
    ForgetPassphrases,
}

pub struct Menu {
    pub title: &'static str,
    pub items: Vec<Item>,
}

#[derive(Debug, PartialEq)]
pub enum Item {
    Entry { label: String, command: Command },
    Separator,
}

/// What the entries' texts depend on.
#[derive(Clone, Copy, Default)]
pub struct State {
    pub recording: bool,
    pub minimap: bool,
    pub effects: bool,
    /// The ssh agent is on, and it uses the YubiKey.
    pub agent: bool,
    pub yubikey: bool,
}

/// The menus for `state`.
pub fn menus(state: State) -> Vec<Menu> {
    let entry = |label: &str, command| Item::Entry { label: label.to_string(), command };
    // An entry that is switched on has a tick; the others line up with it.
    let check = |on: bool, label: &str, command| {
        let label = format!("{} {label}", if on { '\u{2713}' } else { '\u{2003}' });
        Item::Entry { label, command }
    };
    let record = if state.recording { "Stop Recording" } else { "Start Recording" };
    // The agent's keys (see `agent`).
    let mut keys = vec![check(state.agent, "ssh Agent", Command::ToggleAgent)];
    if cfg!(feature = "yubikey") {
        keys.push(check(state.agent && state.yubikey, "Use YubiKey", Command::ToggleYubikey));
    }
    keys.extend([
        Item::Separator,
        check(false, "Unlock Keys", Command::UnlockKeys),
        check(false, "Lock Keys", Command::LockKeys),
        check(false, "Copy Public Keys", Command::CopyPublicKeys),
    ]);
    if cfg!(target_os = "macos") {
        keys.extend([
            Item::Separator,
            check(false, "Create Secure Enclave Key", Command::CreateEnclaveKey),
            check(false, "Delete Secure Enclave Key...", Command::DeleteEnclaveKey),
            Item::Separator,
            check(false, "Save Passphrases with Touch ID...", Command::RememberPassphrases),
            check(false, "Forget Saved Passphrases", Command::ForgetPassphrases),
        ]);
    }
    vec![
        Menu {
            title: "File",
            items: vec![
                entry("New Tab", Command::NewTab),
                entry("Close Tab", Command::CloseTab),
                Item::Separator,
                entry("Play Recording...", Command::OpenRecording),
                entry(record, Command::ToggleRecording),
                entry("Open Recordings Folder", Command::OpenRecordings),
                Item::Separator,
                entry("Settings (settings.json)", Command::OpenSettings),
                Item::Separator,
                entry("Quit", Command::Quit),
            ],
        },
        Menu {
            title: "Edit",
            items: vec![entry("Copy", Command::Copy), entry("Paste", Command::Paste)],
        },
        Menu {
            title: "View",
            items: vec![
                check(state.minimap, "Minimap", Command::ToggleMinimap),
                check(state.effects, "Text Effects", Command::ToggleEffects),
                Item::Separator,
                // No tick, but in line with the entries that can have one.
                check(false, "Bigger Text", Command::ZoomIn),
                check(false, "Smaller Text", Command::ZoomOut),
                check(false, "Actual Size", Command::ZoomReset),
                Item::Separator,
                check(false, "Next Tab", Command::NextTab),
                check(false, "Previous Tab", Command::PreviousTab),
            ],
        },
        Menu { title: "Keys", items: keys },
    ]
}

// The menu bar that Rosh draws.
pub const BAR_HEIGHT: f32 = 28.0;
pub const TITLE_WIDTH: f32 = 52.0;
pub const BAR_COLOR: u32 = 0x1e2127;
pub const LIST_COLOR: u32 = 0x23272e;
pub const HOVER_COLOR: u32 = 0x343b48;
pub const BORDER_COLOR: u32 = 0x3a4152;
pub const TEXT_COLOR: u32 = 0xc9c7cd;
pub const DIM_TEXT_COLOR: u32 = 0x8a8d96;

#[cfg(target_os = "macos")]
mod actions {
    gpui::actions!(
        rosh,
        [
            NewTab,
            CloseTab,
            NextTab,
            PreviousTab,
            OpenRecording,
            ToggleRecording,
            OpenRecordings,
            OpenSettings,
            Quit,
            Copy,
            Paste,
            ToggleMinimap,
            ToggleEffects,
            ZoomIn,
            ZoomOut,
            ZoomReset,
            ToggleAgent,
            ToggleYubikey,
            UnlockKeys,
            LockKeys,
            CopyPublicKeys,
            CreateEnclaveKey,
            DeleteEnclaveKey,
            RememberPassphrases,
            ForgetPassphrases
        ]
    );
}

/// The menus in the form macOS takes. The first menu is the application's
/// own, which macOS names after the application.
#[cfg(target_os = "macos")]
pub fn native(menus: &[Menu]) -> Vec<gpui::Menu> {
    use gpui::MenuItem;
    let item = |item: &Item| match item {
        Item::Separator => MenuItem::separator(),
        Item::Entry { label, command } => {
            let label = label.trim_start_matches('\u{2003}').trim_start().to_string();
            match command {
                Command::NewTab => MenuItem::action(label, actions::NewTab),
                Command::CloseTab => MenuItem::action(label, actions::CloseTab),
                Command::NextTab => MenuItem::action(label, actions::NextTab),
                Command::PreviousTab => MenuItem::action(label, actions::PreviousTab),
                Command::OpenRecording => MenuItem::action(label, actions::OpenRecording),
                Command::ToggleRecording => MenuItem::action(label, actions::ToggleRecording),
                Command::OpenRecordings => MenuItem::action(label, actions::OpenRecordings),
                Command::OpenSettings => MenuItem::action(label, actions::OpenSettings),
                Command::Quit => MenuItem::action(label, actions::Quit),
                Command::Copy => MenuItem::action(label, actions::Copy),
                Command::Paste => MenuItem::action(label, actions::Paste),
                Command::ToggleMinimap => MenuItem::action(label, actions::ToggleMinimap),
                Command::ToggleEffects => MenuItem::action(label, actions::ToggleEffects),
                Command::ZoomIn => MenuItem::action(label, actions::ZoomIn),
                Command::ZoomOut => MenuItem::action(label, actions::ZoomOut),
                Command::ZoomReset => MenuItem::action(label, actions::ZoomReset),
                Command::ToggleAgent => MenuItem::action(label, actions::ToggleAgent),
                Command::ToggleYubikey => MenuItem::action(label, actions::ToggleYubikey),
                Command::UnlockKeys => MenuItem::action(label, actions::UnlockKeys),
                Command::LockKeys => MenuItem::action(label, actions::LockKeys),
                Command::CopyPublicKeys => MenuItem::action(label, actions::CopyPublicKeys),
                Command::CreateEnclaveKey => MenuItem::action(label, actions::CreateEnclaveKey),
                Command::DeleteEnclaveKey => MenuItem::action(label, actions::DeleteEnclaveKey),
                Command::RememberPassphrases => MenuItem::action(label, actions::RememberPassphrases),
                Command::ForgetPassphrases => MenuItem::action(label, actions::ForgetPassphrases),
            }
        }
    };
    let mut native = vec![gpui::Menu {
        name: "rosh".into(),
        items: vec![
            MenuItem::action("Settings (settings.json)", actions::OpenSettings),
            MenuItem::separator(),
            MenuItem::action("Quit rosh", actions::Quit),
        ],
    }];
    for menu in menus {
        // Quit and Settings are in the application's menu on a Mac.
        let items = menu.items.iter().filter(|item| {
            !matches!(item, Item::Entry { command: Command::Quit | Command::OpenSettings, .. })
        });
        let mut items: Vec<MenuItem> = items.map(item).collect();
        while matches!(items.last(), Some(MenuItem::Separator)) {
            items.pop();
        }
        native.push(gpui::Menu { name: menu.title.into(), items });
    }
    native
}

/// Hands the menus to the system and connects their entries to the window.
/// Only macOS has anything to do here.
pub fn install(cx: &mut App, window: WindowHandle<crate::Rosh>) {
    #[cfg(target_os = "macos")]
    {
        macro_rules! connect {
            ($($action:ident),*) => {$(
                cx.on_action(move |_: &actions::$action, cx| {
                    // GPUI calls this while it has the front window taken
                    // out for an update of its own, and an update inside
                    // that one fails ("window not found"): the entry would
                    // do nothing. So wait until GPUI has put it back.
                    cx.defer(move |cx| {
                        let _ = window.update(cx, |rosh, _window, cx| rosh.run(Command::$action, cx));
                    });
                });
            )*};
        }
        connect!(
            NewTab, CloseTab, NextTab, PreviousTab, OpenRecording, ToggleRecording, OpenRecordings, OpenSettings, Quit, Copy, Paste, ToggleMinimap,
            ToggleEffects, ZoomIn, ZoomOut, ZoomReset, ToggleAgent, ToggleYubikey, UnlockKeys, LockKeys, CopyPublicKeys, CreateEnclaveKey, DeleteEnclaveKey, RememberPassphrases, ForgetPassphrases
        );
        cx.bind_keys([
            gpui::KeyBinding::new("cmd-q", actions::Quit, None),
            gpui::KeyBinding::new("cmd-t", actions::NewTab, None),
            gpui::KeyBinding::new("cmd-w", actions::CloseTab, None),
            gpui::KeyBinding::new("cmd-o", actions::OpenRecording, None),
            gpui::KeyBinding::new("cmd-shift-]", actions::NextTab, None),
            gpui::KeyBinding::new("cmd-shift-[", actions::PreviousTab, None),
            gpui::KeyBinding::new("cmd-,", actions::OpenSettings, None),
            gpui::KeyBinding::new("cmd-=", actions::ZoomIn, None),
            gpui::KeyBinding::new("cmd--", actions::ZoomOut, None),
            gpui::KeyBinding::new("cmd-0", actions::ZoomReset, None),
        ]);
        let menus = window.update(cx, |rosh, _, _| native(&rosh.menus()));
        if let Ok(menus) = menus {
            cx.set_menus(menus);
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (cx, window);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(state: State) -> Vec<String> {
        menus(state)
            .into_iter()
            .flat_map(|menu| menu.items)
            .filter_map(|item| match item {
                Item::Entry { label, .. } => Some(label),
                Item::Separator => None,
            })
            .collect()
    }

    #[test]
    fn there_are_file_edit_view_and_keys() {
        let state = State { recording: false, minimap: true, effects: true, ..State::default() };
        let titles: Vec<_> = menus(state).iter().map(|menu| menu.title).collect();
        assert_eq!(titles, ["File", "Edit", "View", "Keys"]);
    }

    #[test]
    fn the_recording_entry_says_what_it_will_do() {
        let idle = labels(State { recording: false, minimap: true, effects: true, ..State::default() });
        let busy = labels(State { recording: true, minimap: true, effects: true, ..State::default() });
        assert!(idle.contains(&"Start Recording".to_string()));
        assert!(busy.contains(&"Stop Recording".to_string()));
        assert!(idle.iter().any(|label| label.contains("settings.json")));
    }

    #[test]
    fn switched_on_entries_have_a_tick() {
        let all = labels(State { recording: false, minimap: true, effects: false, ..State::default() });
        assert!(all.contains(&"\u{2713} Minimap".to_string()));
        assert!(all.contains(&"\u{2003} Text Effects".to_string()));
    }

    #[test]
    fn no_command_is_in_the_menus_twice() {
        let mut commands = Vec::new();
        for menu in menus(State { recording: false, minimap: true, effects: true, ..State::default() }) {
            for item in menu.items {
                if let Item::Entry { command, .. } = item {
                    assert!(!commands.contains(&command), "{command:?} twice");
                    commands.push(command);
                }
            }
        }
        // The entries for the Secure Enclave are there on a Mac only.
        let yubikey = usize::from(cfg!(feature = "yubikey"));
        assert_eq!(commands.len(), yubikey + if cfg!(target_os = "macos") { 24 } else { 20 });
    }

    #[test]
    fn the_keys_menu_locks_and_unlocks() {
        let all = labels(State { recording: false, minimap: true, effects: true, ..State::default() });
        assert!(all.contains(&"\u{2003} Unlock Keys".to_string()) && all.contains(&"\u{2003} Lock Keys".to_string()));
        assert!(all.contains(&"\u{2003} ssh Agent".to_string()));
        let on = labels(State { agent: true, ..State::default() });
        assert!(on.contains(&"\u{2713} ssh Agent".to_string()));
        assert_eq!(all.iter().any(|label| label.contains("Secure Enclave")), cfg!(target_os = "macos"));
    }
}
