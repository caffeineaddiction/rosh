//! Windows: the console host that rosh's terminals run on.
//!
//! A program in a tab talks to a console host, and the host talks to rosh.
//! Windows has one built in (ConPTY in `kernel32.dll`, with `conhost.exe`),
//! but the one in Windows 10 is years old and has faults that newer
//! versions do not. The one that brought this about: asked where the cursor
//! is and then what kind of terminal this is, it answers the second
//! question first. fish (over ssh) takes the second answer for the end of
//! the answers, types the late cursor report into the command line as
//! `[30;13R`, and draws in the wrong place.
//!
//! So rosh carries Microsoft's current host (see `assets/windows/conpty`)
//! inside its executable. Windows can only run a program and load a library
//! from a file, so [`install`] writes the two files to
//! `%LOCALAPPDATA%\rosh\conpty\VERSION` when they are not there, and loads
//! the library. The PTY library then finds `conpty.dll` already loaded and
//! uses it in place of the one in Windows; `conpty.dll` starts the
//! `OpenConsole.exe` that lies next to it.
//!
//! `ROSH_CONPTY=system` keeps the host that is part of Windows.

use std::path::{Path, PathBuf};

const VERSION: &str = "1.25.261109001";
const FILES: [(&str, &[u8]); 2] = [
    ("conpty.dll", include_bytes!("../assets/windows/conpty/conpty.dll")),
    ("OpenConsole.exe", include_bytes!("../assets/windows/conpty/OpenConsole.exe")),
];

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut std::ffi::c_void;
}

/// Makes the console host that rosh carries the one its terminals use.
/// Call it before the first terminal is started. When it fails, the host of
/// Windows is used, and the reason is returned to be shown.
pub fn install() -> Result<(), String> {
    if std::env::var("ROSH_CONPTY").is_ok_and(|value| value == "system") {
        return Ok(());
    }
    let base = std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is not set")?;
    let dir = PathBuf::from(base).join("rosh").join("conpty").join(VERSION);
    std::fs::create_dir_all(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    for (name, bytes) in FILES {
        put(&dir.join(name), bytes)?;
    }

    use std::os::windows::ffi::OsStrExt;
    let library = dir.join("conpty.dll");
    let wide: Vec<u16> = library.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `wide` is a NUL-terminated path that lives through the call.
    let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
    if handle.is_null() {
        return Err(format!("{}: {}", library.display(), std::io::Error::last_os_error()));
    }
    Ok(())
}

/// Makes sure the file at `path` is exactly `bytes`.
///
/// A file that is there is compared, not trusted: what gets loaded is what
/// rosh was built with, whatever has happened to the folder since.
fn put(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if std::fs::read(path).is_ok_and(|found| found == bytes) {
        return Ok(());
    }
    // Written under another name and renamed, so that a second rosh that
    // starts at the same moment never sees half a file.
    let partial = path.with_extension(format!("{}.partial", std::process::id()));
    let written = std::fs::write(&partial, bytes).and_then(|()| std::fs::rename(&partial, path));
    if let Err(err) = written {
        let _ = std::fs::remove_file(&partial);
        return Err(format!("{}: {err}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_files_are_the_ones_the_readme_lists() {
        // Portable executables start with "MZ"; sizes as in the README.
        for (name, bytes) in FILES {
            assert!(bytes.starts_with(b"MZ"), "{name}");
        }
        let readme = include_str!("../assets/windows/conpty/README.md");
        assert!(readme.contains(VERSION));
        for (name, bytes) in FILES {
            assert!(readme.contains(&format!("| `{name}` | {} |", bytes.len())), "{name}");
        }
    }

    #[test]
    fn put_writes_what_is_missing_and_replaces_what_differs() {
        let dir = std::env::temp_dir().join(format!("rosh-conpty-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.bin");
        put(&file, b"first").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"first");
        std::fs::write(&file, b"tampered").unwrap();
        put(&file, b"first").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"first");
        // Nothing is left behind.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
