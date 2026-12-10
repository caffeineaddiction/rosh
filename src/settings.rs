//! `settings.json`: what the user can switch on and off.
//!
//! The file is in the user's configuration directory, in a folder `rosh`
//! (see [`path`]). It is plain JSON with the fields of [`Settings`]. A field
//! that is left out has its default; a field rosh does not know is an
//! error, so that a misspelt name does not go unnoticed. Without a file,
//! everything has its default.
//!
//! Settings are read when rosh starts. The command line and the `ROSH_*`
//! environment variables win over the file.

use gpui_terminal::ColorPalette;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// The program to start and its arguments, for example
    /// `["pwsh.exe", "-NoLogo"]`. Empty: the platform's default shell.
    pub shell: Vec<String>,

    /// Font family. Empty: Consolas, Menlo or DejaVu Sans Mono, by platform.
    pub font_family: String,
    /// Font size in pixels.
    pub font_size: f64,
    /// Height of a line as a multiple of the font's own.
    pub line_height: f64,

    /// Size of a new window's terminal, in cells.
    pub columns: u16,
    pub rows: u16,
    /// Space around the text, in pixels.
    pub padding: f64,

    /// Lines of history to keep.
    pub scrollback: usize,

    /// Animate characters as they are typed and deleted.
    pub effects: bool,
    /// Show a small picture of the scrollback as the scrollbar.
    pub minimap: bool,
    /// Copy the selection when the mouse button is released.
    pub copy_on_select: bool,
    /// The right mouse button pastes.
    pub right_click_paste: bool,
    /// Ctrl+C copies when text is selected; Ctrl+V pastes.
    pub ctrl_copy_paste: bool,

    /// Record every session from its start.
    pub record: bool,
    /// Where recordings go. Empty: `rosh/recordings` in the user's data
    /// directory.
    pub recordings_dir: String,

    /// Run an ssh agent for the programs in the tabs (see `agent`). It
    /// takes the place of the agent rosh was started with, if any.
    pub agent: bool,
    /// The private key files the agent signs with, for example
    /// `["~/.ssh/id_ed25519"]`. Empty: every private key in `~/.ssh`. A
    /// passphrase is asked for when a key is first needed.
    pub agent_keys: Vec<String>,
    /// The agent signs with the key in a YubiKey as well (PIV, slot 9a).
    pub agent_yubikey: bool,

    pub colors: Colors,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            shell: Vec::new(),
            font_family: String::new(),
            font_size: 14.0,
            line_height: 1.05,
            columns: 100,
            rows: 30,
            padding: 8.0,
            scrollback: 100_000,
            effects: true,
            minimap: true,
            copy_on_select: true,
            right_click_paste: true,
            ctrl_copy_paste: true,
            record: false,
            recordings_dir: String::new(),
            agent: false,
            agent_keys: Vec::new(),
            agent_yubikey: false,
            colors: Colors::default(),
        }
    }
}

/// The terminal's colours, each as `#rrggbb`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Colors {
    pub background: String,
    pub foreground: String,
    pub cursor: String,
    pub black: String,
    pub red: String,
    pub green: String,
    pub yellow: String,
    pub blue: String,
    pub magenta: String,
    pub cyan: String,
    pub white: String,
    pub bright_black: String,
    pub bright_red: String,
    pub bright_green: String,
    pub bright_yellow: String,
    pub bright_blue: String,
    pub bright_magenta: String,
    pub bright_cyan: String,
    pub bright_white: String,
}

impl Default for Colors {
    fn default() -> Self {
        let c = |hex: &str| hex.to_string();
        Self {
            background: c("#161617"),
            foreground: c("#c9c7cd"),
            cursor: c("#c9c7cd"),
            black: c("#101010"),
            red: c("#efa6a2"),
            green: c("#80c990"),
            yellow: c("#a69460"),
            blue: c("#a3b8ef"),
            magenta: c("#e6a3dc"),
            cyan: c("#50cacd"),
            white: c("#808080"),
            bright_black: c("#39414e"),
            bright_red: c("#e0af85"),
            bright_green: c("#5accaf"),
            bright_yellow: c("#c8c874"),
            bright_blue: c("#ccaced"),
            bright_magenta: c("#f2a1c2"),
            bright_cyan: c("#74c3e4"),
            bright_white: c("#c0c0c0"),
        }
    }
}

/// `#rrggbb` as its three numbers.
fn rgb(name: &str, hex: &str) -> Result<(u8, u8, u8), String> {
    let digits = hex.strip_prefix('#').unwrap_or(hex);
    let number = if digits.len() == 6 && digits.is_ascii() { u32::from_str_radix(digits, 16).ok() } else { None };
    let number = number.ok_or_else(|| format!("colors.{name}: \"{hex}\" is not a colour like \"#1a2b3c\""))?;
    Ok(((number >> 16) as u8, (number >> 8) as u8, number as u8))
}

impl Colors {
    pub fn palette(&self) -> Result<ColorPalette, String> {
        let c = |name: &str, hex: &str| rgb(name, hex);
        macro_rules! set {
            ($builder:expr, $($field:ident),*) => {{
                let mut builder = $builder;
                $( let (r, g, b) = c(stringify!($field), &self.$field)?; builder = builder.$field(r, g, b); )*
                builder
            }};
        }
        Ok(set!(
            ColorPalette::builder(),
            background, foreground, cursor, black, red, green, yellow, blue, magenta, cyan, white,
            bright_black, bright_red, bright_green, bright_yellow, bright_blue, bright_magenta,
            bright_cyan, bright_white
        )
        .build())
    }
}

impl Settings {
    /// Reads settings from JSON. Values that make no sense are an error.
    pub fn parse(json: &str) -> Result<Self, String> {
        let settings: Settings = serde_json::from_str(json).map_err(|err| err.to_string())?;
        settings.colors.palette()?;
        let within = |name: &str, value: f64, low: f64, high: f64| {
            if (low..=high).contains(&value) { Ok(()) } else { Err(format!("{name} must be between {low} and {high}")) }
        };
        within("font_size", settings.font_size, 6.0, 96.0)?;
        within("line_height", settings.line_height, 0.8, 3.0)?;
        within("padding", settings.padding, 0.0, 200.0)?;
        within("columns", settings.columns.into(), 20.0, 1000.0)?;
        within("rows", settings.rows.into(), 5.0, 500.0)?;
        Ok(settings)
    }

    /// The settings as the JSON of a new `settings.json`: every field, with
    /// its value.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("settings are plain data") + "\n"
    }

    /// Reads `settings.json`. Without a file the defaults apply. A file
    /// that cannot be used gives the defaults too, and the reason.
    pub fn load() -> (Self, Option<String>) {
        let Some(path) = path() else {
            return (Self::default(), None);
        };
        match std::fs::read_to_string(&path) {
            Ok(json) => match Self::parse(&json) {
                Ok(settings) => (settings, None),
                Err(err) => (Self::default(), Some(format!("{}:\n{err}", path.display()))),
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (Self::default(), None),
            Err(err) => (Self::default(), Some(format!("{}:\n{err}", path.display()))),
        }
    }

    /// Changes `settings.json` and nothing else: the file is read, changed
    /// and written, whatever the settings of this session are. A file that
    /// cannot be read as settings is left alone.
    pub fn change_file(change: impl FnOnce(&mut Settings)) -> Result<(), String> {
        let path = path().ok_or("no configuration directory")?;
        let say = |err: std::io::Error| format!("{}:\n{err}", path.display());
        let mut settings = match std::fs::read_to_string(&path) {
            Ok(json) => Self::parse(&json).map_err(|err| format!("{}:\n{err}", path.display()))?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(err) => return Err(say(err)),
        };
        change(&mut settings);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(say)?;
        }
        std::fs::write(&path, settings.to_json()).map_err(say)
    }

    /// Makes sure `settings.json` exists, writing one with the defaults if
    /// it does not, and returns where it is.
    pub fn ensure_file() -> std::io::Result<PathBuf> {
        let path = path().ok_or_else(|| std::io::Error::other("no configuration directory"))?;
        if !path.exists() {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&path, Settings::default().to_json())?;
        }
        Ok(path)
    }
}

/// Where `settings.json` is: `%APPDATA%\rosh` on Windows,
/// `~/Library/Application Support/rosh` on macOS, and `$XDG_CONFIG_HOME/rosh`
/// or `~/.config/rosh` elsewhere.
pub fn path() -> Option<PathBuf> {
    let env = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let dir = if cfg!(windows) {
        env("APPDATA")
    } else if cfg!(target_os = "macos") {
        env("HOME").map(|home| home.join("Library/Application Support"))
    } else {
        env("XDG_CONFIG_HOME").or_else(|| env("HOME").map(|home| home.join(".config")))
    };
    Some(dir?.join("rosh").join("settings.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_object_is_the_defaults() {
        assert_eq!(Settings::parse("{}").unwrap(), Settings::default());
    }

    #[test]
    fn the_template_reads_back_as_the_defaults() {
        let json = Settings::default().to_json();
        assert_eq!(Settings::parse(&json).unwrap(), Settings::default());
        // Numbers are written the way a person would write them.
        assert!(json.contains("\"line_height\": 1.05,"), "{json}");
        assert!(json.contains("\"minimap\": true,"));
        assert!(json.contains("\"background\": \"#161617\""));
    }

    #[test]
    fn fields_that_are_given_change_and_the_rest_stay() {
        let settings = Settings::parse(
            r##"{"effects": false, "minimap": false, "font_size": 18, "shell": ["nu", "-l"],
                "colors": {"background": "#000000"}}"##,
        )
        .unwrap();
        assert!(!settings.effects && !settings.minimap);
        assert_eq!(settings.font_size, 18.0);
        assert_eq!(settings.shell, ["nu", "-l"]);
        assert_eq!(settings.colors.background, "#000000");
        assert_eq!(settings.colors.foreground, Colors::default().foreground);
        assert!(settings.copy_on_select);
    }

    #[test]
    fn the_agent_is_off_until_it_is_asked_for() {
        assert!(!Settings::default().agent);
        let settings = Settings::parse(r#"{"agent": true, "agent_keys": ["~/.ssh/id_ed25519"], "agent_yubikey": true}"#).unwrap();
        assert!(settings.agent && settings.agent_yubikey);
        assert_eq!(settings.agent_keys, ["~/.ssh/id_ed25519"]);
    }

    #[test]
    fn a_misspelt_field_is_named() {
        let err = Settings::parse(r#"{"efects": false}"#).unwrap_err();
        assert!(err.contains("efects"), "{err}");
        let err = Settings::parse(r##"{"colors": {"backgroud": "#000000"}}"##).unwrap_err();
        assert!(err.contains("backgroud"), "{err}");
    }

    #[test]
    fn bad_values_are_refused_with_a_reason() {
        assert!(Settings::parse(r#"{"font_size": 2}"#).unwrap_err().contains("font_size"));
        assert!(Settings::parse(r#"{"rows": 1}"#).unwrap_err().contains("rows"));
        assert!(Settings::parse(r#"{"effects": "yes"}"#).is_err());
        let err = Settings::parse(r#"{"colors": {"red": "tomato"}}"#).unwrap_err();
        assert!(err.contains("colors.red") && err.contains("tomato"), "{err}");
        assert!(Settings::parse("{").is_err());
    }

    #[test]
    fn colours_parse_with_and_without_the_hash() {
        assert_eq!(rgb("x", "#0a141e"), Ok((10, 20, 30)));
        assert_eq!(rgb("x", "FFffFF"), Ok((255, 255, 255)));
        assert!(rgb("x", "#12345").is_err());
        assert!(rgb("x", "#12345é").is_err());
    }
}
