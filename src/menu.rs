//! The menus: File, Edit and View. `Rosh::on_key` has the keys for some of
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
#[derive(Clone, Copy)]
pub struct State {
    pub recording: bool,
    pub minimap: bool,
    pub effects: bool,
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
            ZoomReset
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
                    let _ = window.update(cx, |rosh, _window, cx| rosh.run(Command::$action, cx));
                });
            )*};
        }
        connect!(
            NewTab, CloseTab, NextTab, PreviousTab, OpenRecording, ToggleRecording, OpenRecordings, OpenSettings, Quit, Copy, Paste, ToggleMinimap,
            ToggleEffects, ZoomIn, ZoomOut, ZoomReset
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
    fn there_are_file_edit_and_view() {
        let state = State { recording: false, minimap: true, effects: true };
        let titles: Vec<_> = menus(state).iter().map(|menu| menu.title).collect();
        assert_eq!(titles, ["File", "Edit", "View"]);
    }

    #[test]
    fn the_recording_entry_says_what_it_will_do() {
        let idle = labels(State { recording: false, minimap: true, effects: true });
        let busy = labels(State { recording: true, minimap: true, effects: true });
        assert!(idle.contains(&"Start Recording".to_string()));
        assert!(busy.contains(&"Stop Recording".to_string()));
        assert!(idle.iter().any(|label| label.contains("settings.json")));
    }

    #[test]
    fn switched_on_entries_have_a_tick() {
        let all = labels(State { recording: false, minimap: true, effects: false });
        assert!(all.contains(&"\u{2713} Minimap".to_string()));
        assert!(all.contains(&"\u{2003} Text Effects".to_string()));
    }

    #[test]
    fn no_command_is_in_the_menus_twice() {
        let mut commands = Vec::new();
        for menu in menus(State { recording: false, minimap: true, effects: true }) {
            for item in menu.items {
                if let Item::Entry { command, .. } = item {
                    assert!(!commands.contains(&command), "{command:?} twice");
                    commands.push(command);
                }
            }
        }
        assert_eq!(commands.len(), 16);
    }
}
