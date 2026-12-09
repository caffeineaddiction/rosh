# rosh

A terminal for Windows, macOS and Linux, written in Rust on
[GPUI](https://gpui.rs). Sibling of [wosh](../wosh) and [wash](../wash).

Status: proof of concept. One window, one local shell.

```sh
cargo run --release              # the default shell
cargo run --release -- nu        # any program and its arguments
rosh --record                    # record the session (asciicast v2)
rosh --record=demo.cast pwsh     # ... to a file of your choice
```

A recording goes to `rosh/recordings` in the user's data directory
(`%LOCALAPPDATA%`, `~/Library/Application Support`, `~/.local/share`) unless
a file is named. `wash watch play FILE.cast` and asciinema play it.
`ROSH_RECORD=1` (or a file name) records without the argument, and
File > Start Recording starts one in the middle of a session: it begins
with the screen as it is.

## Tabs

The bar at the top of the window has a tab for each program, and `+` for
one more. Ctrl+Shift+T opens a tab, Ctrl+Shift+W closes it, Ctrl+Tab and
Ctrl+Shift+Tab go to the next and the previous one (on a Mac also Cmd+T,
Cmd+W, Cmd+Shift+] and Cmd+Shift+[). A tab closes when its program ends,
and rosh quits when the last tab closes. A recording is of one tab.

## Playing a recording

File > Play Recording... (Ctrl+Shift+O), `rosh --play FILE.cast` or just
`rosh FILE.cast` plays an asciicast v2 recording in a tab, gzipped or not,
at the size it was recorded at. Pauses longer than two seconds are cut to
two. Space pauses, `+` and `-` change the speed, R starts again, Q closes
the tab.

## Pictures

rosh shows pictures that programs send with the
[kitty graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/),
the one `kitten icat`, chafa, timg and yazi speak. `tools/icat.py FILE.png`
is a small sender of our own to try it with, and `tools/icat.py --query`
tells whether the terminal answered.

A picture belongs to the cells it covers: it scrolls with the text, stays
in the scrollback and in a recording, and text written over it replaces it
there. PNG, RGB and RGBA data are understood, sent in the escape sequence
or as a file. Animation, Unicode placeholders and pictures under or over
text are not. Programs that only look at `TERM` to decide do not see that
rosh shows pictures; most ask the terminal.

## Menus

File, Edit and View: in the bar at the top of the window on Windows and
Linux, at the top of the screen on macOS. File has the tabs, the
recordings and `settings.json`. View switches the minimap and the text
effects and changes the text size, for the session only.

## Settings

`settings.json` is in `%APPDATA%\rosh` on Windows,
`~/Library/Application Support/rosh` on macOS and `~/.config/rosh` on Linux.
File > Settings writes one with every setting at its default, if there is
none, and opens it. It is read when rosh starts.

```json
{
  "shell": ["pwsh.exe", "-NoLogo"],
  "font_family": "Cascadia Mono",
  "font_size": 15,
  "minimap": false,
  "effects": true,
  "copy_on_select": true,
  "right_click_paste": true,
  "ctrl_copy_paste": true,
  "scrollback": 100000,
  "record": false,
  "colors": { "background": "#101317" }
}
```

A setting that is left out has its default. A name rosh does not know, or
a value that makes no sense, is reported when rosh starts, and the defaults
are used. The command line and the environment win over the file:
`ROSH_FX=0` turns the text effects off, `ROSH_SCROLLBACK=N` sets the lines
of history.

## Building

Needs a Rust toolchain ([rustup](https://rustup.rs)).

* Windows: the MSVC toolchain (Visual Studio Build Tools with the
  "Desktop development with C++" workload).
* macOS: Xcode command line tools (`xcode-select --install`). GPUI compiles
  Metal shaders at build time, which may need the full Xcode.
* Linux: a C++ compiler, `pkg-config` and the development packages listed
  in `.github/workflows/ci.yml`.

## Icon and packaging

`assets/icon.ico` is embedded in `rosh.exe` by `build.rs`. On macOS,
`tools/bundle-macos.sh` wraps the release build in `rosh.app`, which gives
it the icon in the Dock and lets Finder start it. `tools/make_icon.py`
draws the icon and writes every format (`--prompt '$'` for `$_`).

On Windows, `rosh.exe` also carries Microsoft's current console host
(`assets/windows/conpty`, MIT licence), because the one in Windows 10 is
old and faulty. It is unpacked to `%LOCALAPPDATA%\rosh\conpty` at the first
start and used from there. `ROSH_CONPTY=system` uses the one in Windows.

## Releases

`.github/workflows/ci.yml` builds every push on Windows, macOS and Linux
and keeps the packages with the run. A tag makes a release on GitHub with
them. It must be the version in `Cargo.toml`:

```sh
git tag v0.1.0 && git push origin v0.1.0
```

The Mac app is signed and notarized when the repository has the secrets
that the workflow file lists; otherwise it has an ad-hoc signature, and
macOS asks before it opens a downloaded copy.

## Parts

* [gpui](https://crates.io/crates/gpui): window, text and GPU rendering.
* [gpui-terminal](https://crates.io/crates/gpui-terminal): the terminal
  view, on top of `alacritty_terminal` (escape sequence parser and grid).
* [portable-pty](https://crates.io/crates/portable-pty): ConPTY and Unix PTYs.

## Plan

1. A working local terminal on Windows and macOS (this proof of concept).
2. Effects in the style of [aniterm](https://aniterm.devtag.fun/), drawn by rosh itself.
3. wosh sessions as a second kind of backend next to the local PTY.
